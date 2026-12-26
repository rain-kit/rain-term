//! SSH 连接池：同一连接的终端标签、SFTP 面板共用一条 SSH 连接，最后一个使用者释放时断开。
//! 连接的地址、用户、跳板机等改了之后，新的使用者另建一条，已有的使用者留在原来那条上直到释放。

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use super::conn::{ConnService, DialSpec};
use crate::core::proxy::Proxy;
use crate::core::ssh::jump::{self, Hop};
use crate::core::ssh::{SshClient, SshTarget};
use crate::error::{ApiError, ApiResult};
use crate::i18n::Msg;
use crate::model::{Connection, SshParams};

pub struct Client {
    conn_id: String,
    pub ssh: Arc<SshClient>,
    /// SSH 连接断开（服务器关闭、保活超时、被关闭）后取消，原因见 [`Client::reason`]。
    pub dead: CancellationToken,
    reason: Mutex<Option<Msg>>,
    /// 由连接池主动关闭，断开时不记警告日志。
    closing: AtomicBool,
}

impl Client {
    pub fn alive(&self) -> bool {
        !self.dead.is_cancelled() && !self.ssh.is_closed()
    }

    /// 断开原因；dead 取消后才有值，服务器没说明原因时为 None。
    pub fn reason(&self) -> Option<Msg> {
        self.reason.lock().unwrap().clone()
    }

    fn shutdown(&self) {
        self.closing.store(true, Ordering::SeqCst);
        self.ssh.close();
    }
}

/// 建立 SSH 连接时一台主机实际用到的参数。
#[derive(PartialEq)]
struct Endpoint {
    target: SshTarget,
    keepalive: Option<Duration>,
    proxy: Option<Arc<Proxy>>,
}

/// 依次经过的主机，含各级跳板机；有任何不同就不能复用。
fn route(hops: &[Hop]) -> Vec<Endpoint> {
    hops.iter()
        .map(|h| Endpoint {
            target: h.target.clone(),
            keepalive: h.opts.keepalive,
            proxy: h.opts.proxy.clone(),
        })
        .collect()
}

struct Shared {
    client: Arc<Client>,
    route: Vec<Endpoint>,
    /// 使用者数，含正在打开的。
    refs: usize,
}

pub struct ClientPool {
    conns: Arc<ConnService>,
    /// 改过参数的连接可能同时有几条，最近使用的在后面。
    clients: Mutex<Vec<Shared>>,
    /// 每个连接一把锁：同时打开多个标签时只建一条 SSH 连接。
    dialing: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl ClientPool {
    pub fn new(conns: Arc<ConnService>) -> Arc<Self> {
        Arc::new(ClientPool {
            conns,
            clients: Mutex::default(),
            dialing: Mutex::default(),
        })
    }

    /// 取得连接的 SSH 客户端，没有可用的就新建；返回值的第二项表示是否复用了已有连接。
    /// 用完后必须调用 [`ClientPool::release`]。
    pub async fn acquire(
        &self,
        conn: &Connection,
        p: &SshParams,
    ) -> ApiResult<(Arc<Client>, bool)> {
        let gate = self
            .dialing
            .lock()
            .unwrap()
            .entry(conn.id.clone())
            .or_default()
            .clone();
        let _gate = gate.lock().await;
        let failed =
            |e: &ApiError| warn!(conn = %conn.name, err = %e.msg.text(), "SSH 连接失败");
        let spec = DialSpec {
            keepalive: true,
            ..Default::default()
        };
        let hops = self.conns.ssh_hops(conn, p, &spec).inspect_err(failed)?;
        let route = route(&hops);
        if let Some(c) = self.reuse(&conn.id, Some(&route)) {
            return Ok((c, true));
        }

        let connected = jump::connect_chain(&hops, &CancellationToken::new())
            .await
            .map_err(ApiError::from)
            .inspect_err(failed)?;
        info!(conn = %conn.name, elapsed_ms = connected.elapsed.as_millis() as u64, "SSH 已连接");
        let client = Arc::new(Client {
            conn_id: conn.id.clone(),
            ssh: connected.client,
            dead: CancellationToken::new(),
            reason: Mutex::new(None),
            closing: AtomicBool::new(false),
        });

        let (c, name, disconnected) = (client.clone(), conn.name.clone(), connected.disconnected);
        tokio::spawn(async move {
            let reason = disconnected.await.ok();
            if !c.closing.load(Ordering::SeqCst) {
                let err = reason
                    .as_ref()
                    .map(|m| m.text().to_string())
                    .unwrap_or_default();
                warn!(conn = %name, err = %err, "SSH 连接已断开");
            }
            *c.reason.lock().unwrap() = reason;
            c.dead.cancel();
        });

        self.clients.lock().unwrap().push(Shared {
            client: client.clone(),
            route,
            refs: 1,
        });
        Ok((client, false))
    }

    /// 取得连接已建立的 SSH 客户端，没有可用的时返回 None，不新建连接。
    /// 连接改过、新的还没建立时，返回仍在使用的旧连接。
    /// 取到后同样必须调用 [`ClientPool::release`]。
    pub fn existing(&self, conn_id: &str) -> Option<Arc<Client>> {
        self.reuse(conn_id, None)
    }

    /// route 不为空时只复用按同样参数建立的连接，为空时取最近使用的一条。
    fn reuse(&self, conn_id: &str, route: Option<&[Endpoint]>) -> Option<Arc<Client>> {
        let mut clients = self.clients.lock().unwrap();
        // 已断开的连接上剩下的使用者很快会自己结束，这里先让出位置。
        clients.retain(|s| {
            let keep = s.client.conn_id != conn_id || s.client.alive();
            if !keep {
                s.client.shutdown();
            }
            keep
        });
        let i = clients.iter().rposition(|s| {
            s.client.conn_id == conn_id && route.is_none_or(|r| s.route == r)
        })?;
        let mut shared = clients.remove(i);
        shared.refs += 1;
        let client = shared.client.clone();
        clients.push(shared);
        Some(client)
    }

    /// 不再使用 client；最后一个使用者释放时断开 SSH 连接。
    pub fn release(&self, client: &Arc<Client>) {
        let mut clients = self.clients.lock().unwrap();
        let Some(i) = clients.iter().position(|s| Arc::ptr_eq(&s.client, client)) else {
            return;
        };
        clients[i].refs -= 1;
        if clients[i].refs == 0 {
            clients.remove(i);
            drop(clients);
            client.shutdown();
        }
    }

    /// 断开全部 SSH 连接：程序退出、前端页面重新加载时调用。
    pub fn close_all(&self) {
        let clients = std::mem::take(&mut *self.clients.lock().unwrap());
        for c in &clients {
            c.client.shutdown();
        }
    }

    /// 当前保持着的 SSH 连接数。
    pub fn count(&self) -> usize {
        self.clients.lock().unwrap().len()
    }
}
