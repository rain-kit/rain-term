//! 远程桌面会话：每个标签一条 RDP 连接；设置了跳板机时经连接池里的 SSH 连接转发。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Serialize;
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use super::conn::ConnService;
use super::hostkey::HostKeyService;
use super::pool::{Client, ClientPool};
use crate::core::rdp::input::InputEvent;
use crate::core::rdp::transfer::{RemoteFiles, TransferStatus, Upload};
use crate::core::rdp::{
    self, BoxStream, Command, Event, Frames, RdpError, RdpTarget, Reply, drive,
};
use crate::error::{self, ApiError, ApiResult};
use crate::i18n::Msg;
use crate::model::{ConnParams, Connection, RdpParams, RdpResolution};
use crate::util::new_id;

/// 会话推给前端的通知；指针走二进制消息，画面由前端调用 [`RdpService::frame`] 取。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum RdpNotice {
    /// 远程复制的文本，由前端写入本机剪贴板。
    Clipboard { text: String },
    /// 共享文件夹的情况，连接后发一次；没有设置共享文件夹时不发。
    Share {
        /// 远程显示的驱动器名，共享失败时为空。
        #[serde(skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<Msg>,
    },
    /// 远程剪贴板里可以下载的文件，items 为 0 表示没有。
    RemoteFiles(RemoteFiles),
    /// 复制粘贴传文件的进度。
    Transfer(TransferStatus),
    /// 会话结束，一定是最后一条；用户主动关闭时不发。
    Closed {
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<Msg>,
    },
}

#[derive(Debug)]
pub enum RdpEvent {
    /// 鼠标指针，格式见 core::rdp::session。
    Data(Vec<u8>),
    Notice(RdpNotice),
}

/// 会话数据的去处，commands 层把它接到 tauri::ipc::Channel。
pub type RdpSink = Box<dyn Fn(RdpEvent) + Send + Sync>;

/// 开始上传的结果。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UploadStarted {
    pub transfer: TransferStatus,
    /// 名字远程不支持、路径太长等原因没有上传的项数。
    pub skipped: u32,
}

const CLIPBOARD_WAIT: Duration = Duration::from_secs(1);

fn transfer_failed(m: Msg) -> ApiError {
    error::RDP_TRANSFER_FAILED.msg(m)
}

struct Session {
    commands: mpsc::UnboundedSender<Command>,
    frames: Arc<Frames>,
    cancel: CancellationToken,
    /// 会话结束（包括被关闭）时取消，让等画面的请求返回。
    done: CancellationToken,
}

pub struct RdpService {
    conns: Arc<ConnService>,
    pool: Arc<ClientPool>,
    host_keys: Arc<HostKeyService>,
    sessions: Mutex<HashMap<String, Session>>,
    /// 正在连接、还没有放进 sessions 的会话，关闭全部会话时一起取消。
    connecting: Mutex<HashMap<String, CancellationToken>>,
}

/// 连接结束时（无论成败）从 connecting 里移除。
struct Connecting<'a> {
    svc: &'a RdpService,
    id: &'a str,
}

impl Drop for Connecting<'_> {
    fn drop(&mut self) {
        self.svc.connecting.lock().unwrap().remove(self.id);
    }
}

/// 远程桌面的参数，其他类型的连接返回错误。
fn rdp_params(conn: &Connection) -> ApiResult<&RdpParams> {
    match &conn.params {
        ConnParams::Rdp(p) => Ok(p),
        _ => Err(error::CONN_INVALID.msg(msg!("err.conn.notRdp", "这不是远程桌面连接"))),
    }
}

impl RdpService {
    pub fn new(
        conns: Arc<ConnService>,
        pool: Arc<ClientPool>,
        host_keys: Arc<HostKeyService>,
    ) -> Arc<Self> {
        Arc::new(RdpService {
            conns,
            pool,
            host_keys,
            sessions: Mutex::default(),
            connecting: Mutex::default(),
        })
    }

    /// 打开远程桌面，返回会话 ID。width、height 是窗口大小（物理像素），分辨率跟随窗口时使用；
    /// scale 是系统缩放比例（百分比）。
    pub async fn open(
        self: &Arc<Self>,
        conn_id: &str,
        width: u32,
        height: u32,
        scale: u32,
        sink: RdpSink,
    ) -> ApiResult<String> {
        let conn = self.conns.resolve(conn_id)?;
        let p = rdp_params(&conn)?;
        let (w, h) = match p.resolution {
            RdpResolution::Fit => (width, height),
            RdpResolution::Fixed => (p.width as u32, p.height as u32),
        };
        let target = RdpTarget::from_params(p, w, h, scale);
        let opts = self.host_keys.rdp_options(&conn.id, &conn.name);
        let cancel = CancellationToken::new();
        let id = new_id();
        self.connecting
            .lock()
            .unwrap()
            .insert(id.clone(), cancel.clone());
        let connecting = Connecting { svc: self, id: &id };

        let (stream, jump) = self.stream(&conn, p, &cancel).await?;
        let begin = Instant::now();
        let connected = match rdp::connect(stream, &target, &opts, &cancel, begin).await {
            Ok(c) => c,
            Err(e) => {
                if let Some(j) = &jump {
                    self.pool.release(j);
                }
                warn!(conn = %conn.name, err = %e, "连接远程桌面失败");
                return Err(e.into());
            }
        };

        let (tx, rx) = mpsc::unbounded_channel();
        let frames = Arc::new(Frames::default());
        let done = cancel.child_token();
        {
            // 刚连上就被 close_all 取消时不再放进去；它先取消再清空 sessions，在锁里检查不会漏掉。
            let mut sessions = self.sessions.lock().unwrap();
            if cancel.is_cancelled() {
                drop(sessions);
                if let Some(j) = &jump {
                    self.pool.release(j);
                }
                return Err(RdpError::Cancelled.into());
            }
            sessions.insert(
                id.clone(),
                Session {
                    commands: tx,
                    frames: frames.clone(),
                    cancel: cancel.clone(),
                    done: done.clone(),
                },
            );
        }
        drop(connecting);
        info!(conn = %conn.name, session = %id, elapsed_ms = connected.elapsed.as_millis() as u64, "远程桌面已连接");
        if target.share_dir.is_some() {
            let share = connected.share.clone();
            if let Some(e) = &share.error {
                warn!(conn = %conn.name, err = %e.text(), "共享文件夹失败");
            }
            sink(RdpEvent::Notice(RdpNotice::Share {
                name: share.name,
                error: share.error,
            }));
        }

        let svc = self.clone();
        let (sid, name) = (id.clone(), conn.name.clone());
        let jump_name = conn
            .jump_ref()
            .and_then(|j| self.conns.get(j).ok())
            .map(|v| v.conn.name)
            .unwrap_or_default();
        tokio::spawn(async move {
            let emit = |ev: Event| {
                sink(match ev {
                    Event::Pointer(b) => RdpEvent::Data(b),
                    Event::Clipboard(text) => RdpEvent::Notice(RdpNotice::Clipboard { text }),
                    Event::RemoteFiles(f) => RdpEvent::Notice(RdpNotice::RemoteFiles(f)),
                    Event::Transfer(t) => RdpEvent::Notice(RdpNotice::Transfer(t)),
                })
            };
            let mut end = rdp::run(connected, rx, emit, frames, cancel.clone()).await;
            done.cancel();
            if let Some(j) = &jump
                && !j.alive()
            {
                let reason = j
                    .reason()
                    .unwrap_or_else(|| msg!("err.ssh.connectionLost", "连接断开"));
                end = Some(msg!(
                    "err.rdp.jumpLost",
                    "跳板机 {name} 断开：{reason}",
                    name = jump_name,
                    reason
                ));
            }
            svc.sessions.lock().unwrap().remove(&sid);
            if let Some(j) = &jump {
                svc.pool.release(j);
            }
            if cancel.is_cancelled() {
                info!(conn = %name, session = %sid, "远程桌面已关闭");
                return;
            }
            match &end {
                Some(e) => warn!(conn = %name, session = %sid, err = %e.text(), "远程桌面断开"),
                None => info!(conn = %name, session = %sid, "远程桌面会话已结束"),
            }
            sink(RdpEvent::Notice(RdpNotice::Closed { error: end }));
        });
        Ok(id)
    }

    /// 连到远程桌面端口的字节流：直连、经代理，或经跳板机转发。经跳板机时同时返回占用的连接池连接。
    async fn stream(
        &self,
        conn: &Connection,
        p: &RdpParams,
        cancel: &CancellationToken,
    ) -> ApiResult<(BoxStream, Option<Arc<Client>>)> {
        let port = p.port as u16;
        let Some(jump_id) = conn.jump_ref() else {
            let proxy = self.conns.proxy_for(conn)?;
            let s = rdp::dial_tcp(
                &p.host,
                port,
                proxy.as_deref(),
                rdp::DEFAULT_TIMEOUT,
                cancel,
            )
            .await?;
            return Ok((s, None));
        };
        let jump = self.conns.resolve(jump_id)?;
        let jp = jump.ssh_params().map_err(|m| error::CONN_INVALID.msg(m))?;
        // 复用的连接可能刚断开、还没被发现，这时重新连接再试一次。
        let mut retry = true;
        loop {
            let (client, reused) = self.pool.acquire(&jump, jp).await?;
            if cancel.is_cancelled() {
                self.pool.release(&client);
                return Err(RdpError::Cancelled.into());
            }
            match client
                .ssh
                .open_tunnel(&jump.name, &p.host, port, rdp::DEFAULT_TIMEOUT, cancel)
                .await
            {
                Ok(s) => return Ok((Box::new(s), Some(client))),
                Err(e) => {
                    self.pool.release(&client);
                    if reused && retry && !client.alive() {
                        retry = false;
                        continue;
                    }
                    warn!(conn = %conn.name, err = %e, "经跳板机连接远程桌面失败");
                    return Err(error::RDP_CONNECT_FAILED.msg(e.msg()));
                }
            }
        }
    }

    fn send(&self, id: &str, cmd: Command) -> ApiResult<()> {
        let sessions = self.sessions.lock().unwrap();
        let s = sessions.get(id).ok_or_else(|| error::RDP_NOT_FOUND.err())?;
        s.commands.send(cmd).map_err(|_| error::RDP_NOT_FOUND.err())
    }

    pub fn input(&self, id: &str, events: Vec<InputEvent>) -> ApiResult<()> {
        self.send(id, Command::Input(events))
    }

    pub fn ctrl_alt_del(&self, id: &str) -> ApiResult<()> {
        self.send(id, Command::CtrlAltDel)
    }

    pub fn release_all(&self, id: &str) -> ApiResult<()> {
        self.send(id, Command::ReleaseAll)
    }

    pub fn resize(&self, id: &str, width: u32, height: u32, scale: u32) -> ApiResult<()> {
        self.send(
            id,
            Command::Resize {
                width,
                height,
                scale,
            },
        )
    }

    /// 把本机剪贴板的文本交给远程，远程接受后才返回，前端等它返回再发粘贴的按键。
    /// 服务器迟迟不回复时也只等 [`CLIPBOARD_WAIT`]，粘贴按键不能一直卡住。
    pub async fn clipboard(&self, id: &str, text: String) -> ApiResult<()> {
        let (tx, rx) = oneshot::channel();
        self.send(id, Command::Clipboard(text, tx))?;
        let _ = tokio::time::timeout(CLIPBOARD_WAIT, rx).await;
        Ok(())
    }

    async fn request(
        &self,
        id: &str,
        cmd: impl FnOnce(Reply) -> Command,
    ) -> ApiResult<TransferStatus> {
        let (tx, rx) = oneshot::channel();
        self.send(id, cmd(tx))?;
        rx.await
            .map_err(|_| error::RDP_NOT_FOUND.err())?
            .map_err(transfer_failed)
    }

    /// 把本机文件和文件夹放到远程剪贴板，在远程粘贴时才开始传。
    pub async fn upload(&self, id: &str, paths: Vec<PathBuf>) -> ApiResult<UploadStarted> {
        if !self.sessions.lock().unwrap().contains_key(id) {
            return Err(error::RDP_NOT_FOUND.err());
        }
        let up = tokio::task::spawn_blocking(move || Upload::scan(&paths))
            .await
            .map_err(|e| error::RDP_TRANSFER_FAILED.cause(e))?
            .map_err(transfer_failed)?;
        let skipped = up.skipped;
        let transfer = self.request(id, |r| Command::Upload(up, r)).await?;
        info!(session = %id, transfer = transfer.id, items = transfer.items, bytes = transfer.total, skipped, "文件已放到远程剪贴板");
        Ok(UploadStarted { transfer, skipped })
    }

    /// 把远程复制的文件下载到本机文件夹。
    pub async fn download(&self, id: &str, dir: PathBuf) -> ApiResult<TransferStatus> {
        if !dir.is_dir() {
            let dir = dir.display().to_string();
            return Err(transfer_failed(msg!(
                "err.rdp.dirMissing",
                "文件夹 {dir} 不存在",
                dir
            )));
        }
        let t = self.request(id, |r| Command::Download(dir, r)).await?;
        info!(session = %id, transfer = t.id, items = t.items, "开始下载远程复制的文件");
        Ok(t)
    }

    pub fn cancel_transfer(&self, id: &str, transfer: u32) -> ApiResult<()> {
        self.send(id, Command::Cancel(transfer))
    }

    /// 设置连接的共享文件夹，空字符串表示不共享；重新连接后生效。
    pub fn set_share_dir(&self, conn_id: &str, dir: &str) -> ApiResult<()> {
        let dir = dir.trim();
        if !dir.is_empty() {
            drive::check(Path::new(dir)).map_err(|m| error::RDP_SHARE_FAILED.msg(m))?;
        }
        self.conns.set_rdp_share_dir(conn_id, dir)
    }

    /// 等下一条画面，格式见 core::rdp::session；会话结束时返回 None。
    /// 前端画完一条再取下一条，取画面本身就是流量控制。
    pub async fn frame(&self, id: &str) -> ApiResult<Option<Vec<u8>>> {
        let (frames, done) = {
            let sessions = self.sessions.lock().unwrap();
            let s = sessions.get(id).ok_or_else(|| error::RDP_NOT_FOUND.err())?;
            (s.frames.clone(), s.done.clone())
        };
        tokio::select! {
            f = frames.next() => Ok(Some(f)),
            _ = done.cancelled() => Ok(None),
        }
    }

    /// 关闭会话；不再推送任何消息。
    pub fn close(&self, id: &str) {
        if let Some(s) = self.sessions.lock().unwrap().remove(id) {
            s.cancel.cancel();
        }
    }

    /// 关闭全部会话，包括还在连接的：程序退出、前端页面重新加载时调用，之后应再关闭连接池。
    pub fn close_all(&self) {
        for c in self.connecting.lock().unwrap().values() {
            c.cancel();
        }
        let sessions = std::mem::take(&mut *self.sessions.lock().unwrap());
        for s in sessions.values() {
            s.cancel.cancel();
        }
        if !sessions.is_empty() {
            info!(count = sessions.len(), "已关闭全部远程桌面");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::rdp::cert::CertStore;
    use crate::core::ssh::known_hosts::HostKeyStore;
    use crate::events::{EventSink, NoopSink};
    use crate::model::SaveConnReq;
    use crate::secrets::{MemoryBackend, Secrets};
    use crate::store::ConnStore;

    #[tokio::test]
    async fn close_all_cancels_connecting() {
        let dir = std::env::temp_dir().join(format!("rd-rdp-{}", new_id()));
        let events: Arc<dyn EventSink> = Arc::new(NoopSink);
        let host_keys = HostKeyService::new(
            HostKeyStore::new(dir.join("known_hosts"), vec![]),
            CertStore::new(dir.join("rdp_known_hosts")),
            events.clone(),
        );
        let conns = Arc::new(ConnService::new(
            ConnStore::new(dir.join("connections.json")),
            Secrets::new(Box::new(MemoryBackend::default())),
            host_keys.clone(),
            events,
        ));
        // 接受连接但一直不回复，open 停在协议协商。
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut conn = crate::model::tests::rdp("win", "");
        conn.id.clear();
        if let ConnParams::Rdp(p) = &mut conn.params {
            p.host = "127.0.0.1".into();
            p.port = server.local_addr().unwrap().port().into();
        }
        let req = SaveConnReq {
            conn,
            ..Default::default()
        };
        let conn_id = conns.save(req).unwrap().conn.id;
        let svc = RdpService::new(conns.clone(), ClientPool::new(conns), host_keys);

        let open = tokio::spawn({
            let svc = svc.clone();
            async move { svc.open(&conn_id, 800, 600, 100, Box::new(|_| {})).await }
        });
        let _peer = server.accept().await.unwrap();
        assert_eq!(svc.connecting.lock().unwrap().len(), 1);
        svc.close_all();
        let r = tokio::time::timeout(Duration::from_secs(5), open).await;
        let err = r.expect("取消后马上返回").unwrap().unwrap_err();
        assert_eq!(err.msg.i18n, "err.ssh.cancelled");
        assert!(svc.connecting.lock().unwrap().is_empty());
        assert!(svc.sessions.lock().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
