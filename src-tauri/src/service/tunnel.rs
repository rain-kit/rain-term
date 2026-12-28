//! SSH 隧道：增删改、启停、活动连接。隧道经由连接列表里的 SSH 连接建立，
//! 每次拨号都重新读取连接，连接的密码、密钥、跳板机改了之后下次重连就会用上。

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use chrono::Local;
use tokio::net::TcpListener;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tracing::{error, info, warn};

use super::conn::{ConnService, DialSpec};
use super::traffic::TrafficService;
use crate::core::ssh::jump::{self, Hop};
use crate::core::ssh::{SshClient, SshError, speed};
use crate::core::tunnel::{self, Runner, SshDialer};
use crate::error::{self, ApiError, ApiResult};
use crate::events::{self, EventSink};
use crate::i18n::{Msg, pick};
use crate::model::tunnel::{
    ActiveConnView, SaveTunnelReq, SpeedEvent, Tunnel, TunnelState, TunnelStatus, TunnelType,
    TunnelView,
};
use crate::model::{ConnKind, Connection};
use crate::secrets::PROXY_PASS;
use crate::store::{StoreError, TunnelStore};
use crate::util::new_id;

/// 可调参数，测试中用来缩短超时和重连间隔。
#[derive(Clone)]
pub struct Tuning {
    pub wait_connected: Duration,
    /// 非空时代替隧道按秒设置的保活间隔。
    pub keepalive_interval: Option<Duration>,
    pub min_backoff: Duration,
    pub max_backoff: Duration,
    pub denied_backoff: Duration,
    pub speed: speed::Limits,
}

impl Default for Tuning {
    fn default() -> Self {
        Tuning {
            wait_connected: Duration::from_secs(10),
            keepalive_interval: None,
            min_backoff: Duration::from_secs(1),
            max_backoff: Duration::from_secs(60),
            denied_backoff: Duration::from_secs(15),
            speed: speed::Limits::default(),
        }
    }
}

type ChangeFn = Arc<dyn Fn() + Send + Sync>;

/// 测速过程中两次推送速度的间隔。
const SPEED_INTERVAL: Duration = Duration::from_millis(200);

/// 测速进度的去处，commands 层把它接到 tauri::ipc::Channel。
pub type SpeedSink = Box<dyn Fn(SpeedEvent) + Send + Sync>;

pub struct TunnelService {
    store: TunnelStore,
    conns: Arc<ConnService>,
    events: Arc<dyn EventSink>,
    tuning: Tuning,
    traffic: Option<Arc<TrafficService>>,
    /// 已启动（含连接失败）的隧道；停止后移除。
    running: Mutex<HashMap<String, Arc<Runner>>>,
    /// 正在进行的测速，键为测速 ID。
    speeds: Mutex<HashMap<String, CancellationToken>>,
    on_change: Mutex<Vec<ChangeFn>>,
    /// 串行化启动、停止，避免同一条隧道被并发启动两次。
    op: tokio::sync::Mutex<()>,
    me: Weak<TunnelService>,
}

fn store_err(e: StoreError) -> ApiError {
    match e {
        StoreError::NotFound => error::TUNNEL_NOT_FOUND.err(),
        StoreError::Json(e) => error::TUNNEL_FILE_INVALID.cause(e),
        StoreError::Io(e) => error::TUNNEL_FILE_IO.cause(e),
    }
}

impl From<StoreError> for TunnelStoreError {
    fn from(e: StoreError) -> Self {
        TunnelStoreError(store_err(e))
    }
}

/// [`TunnelStore::modify`] 里用的错误，读写失败时换成隧道的错误码。
struct TunnelStoreError(ApiError);

impl TunnelService {
    pub fn new(
        store: TunnelStore,
        conns: Arc<ConnService>,
        events: Arc<dyn EventSink>,
        tuning: Tuning,
    ) -> Arc<Self> {
        Self::with_traffic(store, conns, events, tuning, None)
    }

    pub fn with_traffic(
        store: TunnelStore,
        conns: Arc<ConnService>,
        events: Arc<dyn EventSink>,
        tuning: Tuning,
        traffic: Option<Arc<TrafficService>>,
    ) -> Arc<Self> {
        Arc::new_cyclic(|me| TunnelService {
            store,
            conns,
            events,
            tuning,
            traffic,
            running: Mutex::new(HashMap::new()),
            speeds: Mutex::default(),
            on_change: Mutex::new(Vec::new()),
            op: tokio::sync::Mutex::new(()),
            me: me.clone(),
        })
    }

    /// 注册隧道状态或列表变化的回调（用于刷新托盘菜单）。
    pub fn on_change(&self, f: impl Fn() + Send + Sync + 'static) {
        self.on_change.lock().unwrap().push(Arc::new(f));
    }

    fn notify_change(&self) {
        let fns = self.on_change.lock().unwrap().clone();
        for f in fns {
            f();
        }
    }

    fn changed(&self) {
        self.events
            .emit(events::TUNNEL_CHANGED, serde_json::Value::Null);
        self.notify_change();
    }

    fn get_running(&self, id: &str) -> Option<Arc<Runner>> {
        self.running.lock().unwrap().get(id).cloned()
    }

    pub fn snapshot_running(&self) -> HashMap<String, Arc<Runner>> {
        self.running.lock().unwrap().clone()
    }

    pub fn list(&self) -> ApiResult<Vec<TunnelView>> {
        let list = self
            .store
            .list()
            .inspect_err(|e| error!(err = %e, "读取隧道列表失败"))
            .map_err(store_err)?;
        Ok(list.into_iter().map(|t| self.view(t)).collect())
    }

    /// 隧道和状态，不读密码，供托盘菜单频繁刷新使用。
    pub fn list_status(&self) -> Vec<(Tunnel, TunnelStatus)> {
        let list = self.store.list().unwrap_or_default();
        list.into_iter()
            .map(|t| {
                let st = self
                    .get_running(&t.id)
                    .map(|r| r.status())
                    .unwrap_or_else(|| TunnelStatus::stopped(&t));
                (t, st)
            })
            .collect()
    }

    pub fn get(&self, id: &str) -> ApiResult<TunnelView> {
        self.store.get(id).map(|t| self.view(t)).map_err(store_err)
    }

    fn view(&self, mut t: Tunnel) -> TunnelView {
        let has_proxy_pass = self.conns.secrets().has(&t.id, PROXY_PASS);
        t.clear_secrets();
        let (status, totals) = match self.get_running(&t.id) {
            Some(r) => (r.status(), r.stats().totals()),
            None => (TunnelStatus::stopped(&t), Default::default()),
        };
        TunnelView {
            tunnel: t,
            has_proxy_pass,
            status,
            bytes_up: totals.up,
            bytes_down: totals.down,
            active_conns: totals.active,
        }
    }

    /// 填入已保存的代理密码。
    fn fill_secrets(&self, t: &mut Tunnel) -> ApiResult<()> {
        if t.kind == TunnelType::Dynamic && t.proxy_pass.is_empty() {
            t.proxy_pass = self
                .conns
                .secrets()
                .get(&t.id, PROXY_PASS)
                .map_err(|e| error::SECRET_READ_FAILED.cause(e))?;
        }
        Ok(())
    }

    /// 隧道使用的连接：必须存在并且是 SSH 连接。
    fn check_conn(&self, conn_id: &str) -> Result<Connection, Msg> {
        if conn_id.is_empty() {
            return Err(msg!("err.tunnel.connRequired", "请选择 SSH 连接"));
        }
        let c = match self.conns.get(conn_id) {
            Ok(v) => v.conn,
            Err(e) if e.code == error::CONN_NOT_FOUND.0 => {
                return Err(msg!(
                    "err.tunnel.connNotFound",
                    "隧道使用的 SSH 连接不存在，可能已被删除"
                ));
            }
            Err(e) => return Err(e.msg),
        };
        if c.kind() != ConnKind::Ssh {
            return Err(msg!("err.tunnel.connNotSsh", "隧道只能使用 SSH 连接"));
        }
        Ok(c)
    }

    /// 新建（ID 为空）或修改隧道。运行中的隧道修改后会自动重启以应用新配置。
    pub async fn save(&self, req: SaveTunnelReq) -> ApiResult<TunnelView> {
        let _op = self.op.lock().await;
        let mut t = req.tunnel;
        let now = Local::now();
        let is_new = t.id.is_empty();
        if is_new {
            t.id = new_id();
            t.created_at = Some(now);
        } else {
            let old = self.store.get(&t.id).map_err(store_err)?;
            t.created_at = old.created_at;
        }
        t.updated_at = Some(now);
        t.normalize();
        let conn = self
            .check_conn(&t.conn_id)
            .map_err(|e| error::TUNNEL_INVALID.msg(e))?;
        if t.name.is_empty() {
            t.name = format!("{}:{}", conn.name, t.listen_port);
        }

        // 校验时需要代理密码：留空表示沿用已保存的值，不设代理用户名时不要密码。
        let clear = req.clear_proxy_pass || t.proxy_user.is_empty();
        let mut check = t.clone();
        if clear {
            check.proxy_pass.clear();
        } else if !is_new {
            self.fill_secrets(&mut check)?;
        }
        check.validate().map_err(|e| error::TUNNEL_INVALID.msg(e))?;

        let old = self.get_running(&t.id);
        // 换端口时先保留新监听，绑定失败不影响旧隧道。复用原端口才需要先停止。
        let release_first = old.as_ref().is_some_and(|r| {
            t.kind != TunnelType::Remote
                && r.def().kind != TunnelType::Remote
                && t.listen_port != 0
                && r.listen_addr()
                    .parse::<std::net::SocketAddr>()
                    .is_ok_and(|addr| i32::from(addr.port()) == t.listen_port)
        });
        if release_first {
            self.stop_locked(&t.id).await;
        }
        let saved = async {
            let listener = if old.is_some() && t.kind != TunnelType::Remote {
                Some(
                    Runner::bind_local(&check)
                        .await
                        .map_err(|e| error::TUNNEL_START_FAILED.msg(e))?,
                )
            } else {
                None
            };
            self.persist(&t, is_new, clear)?;
            Ok::<_, ApiError>(listener)
        }
        .await;
        let listener = match saved {
            Ok(ln) => ln,
            Err(e) => {
                if release_first {
                    if let Err(restore) = self.start_locked(&t.id).await {
                        warn!(tunnel = %t.name, err = %restore, "恢复原隧道失败");
                    }
                    self.changed();
                }
                return Err(e);
            }
        };
        if old.is_some() {
            if !release_first {
                self.stop_locked(&t.id).await;
            }
            self.launch(check, conn.name, listener).await?;
        }
        self.changed();
        Ok(self.view(t))
    }

    fn persist(&self, t: &Tunnel, is_new: bool, clear: bool) -> ApiResult<()> {
        let secret = if clear {
            Some("")
        } else if !t.proxy_pass.is_empty() {
            Some(t.proxy_pass.as_str())
        } else {
            None
        };
        let secret = secret.filter(|v| !(is_new && v.is_empty()));
        let mut previous = String::new();
        if let Some(value) = secret {
            if !is_new {
                previous = self
                    .conns
                    .secrets()
                    .get(&t.id, PROXY_PASS)
                    .map_err(|e| error::SECRET_READ_FAILED.cause(e))?;
            }
            self.conns
                .secrets()
                .set(&t.id, PROXY_PASS, value)
                .map_err(|e| {
                    error!(tunnel = %t.name, err = %e, "保存代理密码失败");
                    error::SECRET_STORE_FAILED.cause(e)
                })?;
        }
        if let Err(e) = self.store.save_one(t.clone()) {
            if secret.is_some() {
                if let Err(restore) = self.conns.secrets().set(&t.id, PROXY_PASS, &previous) {
                    warn!(tunnel = %t.name, err = %restore, "恢复代理密码失败");
                }
            }
            return Err(store_err(e));
        }
        info!(tunnel = %t.name, new = is_new, "隧道已保存");
        Ok(())
    }

    /// 复制一条隧道（含代理密码），名称加“副本”，不自动启动。
    pub async fn duplicate(&self, id: &str) -> ApiResult<TunnelView> {
        let mut t = self.store.get(id).map_err(store_err)?;
        self.fill_secrets(&mut t)?;
        t.id.clear();
        t.name.push_str(pick([" 副本", " 副本", " Copy"]));
        t.auto_start = false;
        self.save(SaveTunnelReq {
            tunnel: t,
            ..Default::default()
        })
        .await
    }

    pub async fn delete(&self, id: &str) -> ApiResult<()> {
        let _op = self.op.lock().await;
        self.stop_locked(id).await;
        let t = self.store.get(id).map_err(store_err)?;
        self.store.delete(id).map_err(store_err)?;
        self.forget(&t);
        info!(tunnel = %t.name, "隧道已删除");
        self.changed();
        Ok(())
    }

    fn forget(&self, t: &Tunnel) {
        if let Some(traffic) = &self.traffic {
            traffic.remove(&t.id);
        }
        if let Err(e) = self.conns.secrets().set(&t.id, PROXY_PASS, "") {
            warn!(tunnel = %t.name, err = %e, "删除代理密码失败");
        }
    }

    /// 停止并删除使用这个连接的隧道，返回删掉的隧道 ID。连接被删除后调用。
    pub async fn delete_by_conn(&self, conn_id: &str) -> Vec<String> {
        let _op = self.op.lock().await;
        let list = self.store.list().unwrap_or_default();
        let gone: Vec<Tunnel> = list.into_iter().filter(|t| t.conn_id == conn_id).collect();
        if gone.is_empty() {
            return Vec::new();
        }
        for t in &gone {
            self.stop_locked(&t.id).await;
        }
        let ids: HashSet<&str> = gone.iter().map(|t| t.id.as_str()).collect();
        let r = self.store.modify(|list| {
            list.retain(|t| !ids.contains(t.id.as_str()));
            Ok::<_, StoreError>(())
        });
        if let Err(e) = r {
            error!(err = %e, "删除连接的隧道失败");
            return Vec::new();
        }
        for t in &gone {
            self.forget(t);
            info!(tunnel = %t.name, "连接已删除，隧道一起删除");
        }
        self.changed();
        gone.into_iter().map(|t| t.id).collect()
    }

    /// 连接被修改后，重启正在运行并且经过它（直接使用或作为跳板机）的隧道。
    pub async fn restart_by_conn(&self, conn_id: &str) {
        self.restart_by_conns(&HashSet::from([conn_id.to_owned()]))
            .await;
    }

    /// 同一条跳板链可能有多个连接引用同一个登录用户，只重启一次。
    pub async fn restart_by_conns(&self, ids: &HashSet<String>) {
        if ids.is_empty() {
            return;
        }
        let _op = self.op.lock().await;
        let Ok(conns) = self.conns.list() else { return };
        let jumps: HashMap<&str, &str> = conns
            .iter()
            .filter_map(|v| v.conn.jump_ref().map(|j| (v.conn.id.as_str(), j)))
            .collect();
        let uses = |start: &str| {
            let mut cur = Some(start);
            for _ in 0..=jumps.len() {
                match cur {
                    Some(id) if ids.contains(id) => return true,
                    Some(id) => cur = jumps.get(id).copied(),
                    None => return false,
                }
            }
            false
        };
        let affected: Vec<(String, String)> = self
            .snapshot_running()
            .into_iter()
            .filter(|(_, r)| uses(&r.def().conn_id))
            .map(|(id, r)| (id, r.def().name.clone()))
            .collect();
        for (id, name) in affected {
            info!(tunnel = %name, "连接已修改，重启隧道");
            self.stop_locked(&id).await;
            if let Err(e) = self.start_locked(&id).await {
                warn!(tunnel = %name, err = %e.msg.text(), "连接修改后重启隧道失败");
            }
        }
    }

    pub fn reorder(&self, ids: &[String]) -> ApiResult<()> {
        self.store.reorder(ids).map_err(store_err)?;
        self.changed();
        Ok(())
    }

    pub async fn start(&self, id: &str) -> ApiResult<()> {
        let _op = self.op.lock().await;
        self.start_locked(id).await
    }

    async fn start_locked(&self, id: &str) -> ApiResult<()> {
        let mut t = self.store.get(id).map_err(store_err)?;
        self.fill_secrets(&mut t)?;
        let conn = self
            .check_conn(&t.conn_id)
            .map_err(|e| error::TUNNEL_START_FAILED.msg(e))?;

        if let Some(r) = self.get_running(id) {
            // 失败的隧道允许直接再次启动。
            if r.status().state != TunnelState::Failed {
                return Ok(());
            }
            self.stop_locked(id).await;
        }
        self.launch(t, conn.name, None).await
    }

    async fn launch(
        &self,
        t: Tunnel,
        server: String,
        listener: Option<TcpListener>,
    ) -> ApiResult<()> {
        let mut opts = tunnel::Options::new(self.dialer(&t));
        opts.server = server;
        let me = self.me.clone();
        opts.on_status = Some(Arc::new(move |st| {
            if let Some(svc) = me.upgrade() {
                svc.events.emit(
                    events::TUNNEL_STATUS,
                    serde_json::to_value(&st).unwrap_or_default(),
                );
                svc.notify_change();
            }
        }));
        opts.wait_connected = self.tuning.wait_connected;
        opts.min_backoff = self.tuning.min_backoff;
        opts.max_backoff = self.tuning.max_backoff;
        opts.denied_backoff = self.tuning.denied_backoff;

        let name = t.name.clone();
        let id = t.id.clone();
        let runner = Runner::new(t, opts);
        if let Err(e) = runner.start_with_listener(listener).await {
            warn!(tunnel = %name, err = e.text(), "隧道启动失败");
            return Err(error::TUNNEL_START_FAILED.msg(e));
        }
        if let Some(traffic) = &self.traffic {
            traffic.started(&id, runner.stats());
        }
        self.running.lock().unwrap().insert(id, runner);
        self.notify_change();
        Ok(())
    }

    /// 每次拨号都按 connId 重新读取连接和跳板链；连接没了或配置无效时不再重试。
    fn dialer(&self, t: &Tunnel) -> SshDialer {
        let me = self.me.clone();
        let conn_id = t.conn_id.clone();
        let spec = DialSpec {
            keepalive: true,
            last_keepalive: self
                .tuning
                .keepalive_interval
                .or_else(|| tunnel::seconds(t.keepalive_seconds)),
            forwarded: t.kind == TunnelType::Remote,
        };
        Arc::new(move |cancel| {
            let (me, conn_id, spec) = (me.clone(), conn_id.clone(), spec.clone());
            Box::pin(async move {
                let hops = match me.upgrade() {
                    Some(svc) => svc.hops(&conn_id, &spec)?,
                    None => return Err(SshError::Cancelled),
                };
                jump::connect_chain(&hops, &cancel).await
            })
        })
    }

    fn hops(&self, conn_id: &str, spec: &DialSpec) -> Result<Vec<Hop>, SshError> {
        let conn = self.check_conn(conn_id).map_err(SshError::Permanent)?;
        let hops = self.conns.resolve(&conn.id).and_then(|c| {
            let p = c.ssh_params().map_err(|m| error::CONN_INVALID.msg(m))?;
            self.conns.ssh_hops(&c, p, spec)
        });
        hops.map_err(|e| {
            // 读文件失败可能只是暂时的，其他（连接无效、密钥被删）重试也不会好。
            let transient = [error::CONN_FILE_IO.0, error::SECRET_READ_FAILED.0].contains(&e.code);
            if transient {
                SshError::Other(e.msg)
            } else {
                SshError::Permanent(e.msg)
            }
        })
    }

    pub async fn stop(&self, id: &str) {
        let _op = self.op.lock().await;
        self.stop_locked(id).await;
    }

    async fn stop_locked(&self, id: &str) {
        let runner = self.running.lock().unwrap().remove(id);
        if let Some(r) = runner {
            Self::stop_runner(r, self.traffic.clone()).await;
            self.notify_change();
        }
    }

    async fn stop_runner(r: Arc<Runner>, traffic: Option<Arc<TrafficService>>) {
        r.stop().await;
        if let Some(traffic) = traffic {
            traffic.stopped(&r.def().id, r.stats());
        }
    }

    /// 启动全部隧道，返回启动失败的隧道名和原因。
    pub async fn start_all(&self) -> HashMap<String, Msg> {
        self.start_where(|_| true).await
    }

    /// 启动所有勾选了“随程序启动”的隧道。
    pub async fn start_auto(&self) -> HashMap<String, Msg> {
        self.start_where(|t| t.auto_start).await
    }

    async fn start_where(&self, pred: impl Fn(&Tunnel) -> bool) -> HashMap<String, Msg> {
        let list = match self.store.list() {
            Ok(l) => l,
            Err(e) => return HashMap::from([("*".to_string(), store_err(e).msg)]),
        };
        let mut failed = HashMap::new();
        for t in list.iter().filter(|t| pred(t)) {
            if let Err(e) = self.start(&t.id).await {
                failed.insert(t.name.clone(), e.msg);
            }
        }
        failed
    }

    pub async fn stop_all(&self) {
        let _op = self.op.lock().await;
        let all: Vec<_> = self
            .running
            .lock()
            .unwrap()
            .drain()
            .map(|(_, r)| r)
            .collect();
        if all.is_empty() {
            return;
        }
        let tasks: Vec<_> = all
            .into_iter()
            .map(|r| tokio::spawn(Self::stop_runner(r, self.traffic.clone())))
            .collect();
        for t in tasks {
            let _ = t.await;
        }
        self.notify_change();
    }

    /// 运行中（含失败）和已连接的隧道数。
    pub fn running_count(&self) -> (usize, usize) {
        let running = self.running.lock().unwrap();
        let connected = running
            .values()
            .filter(|r| r.status().state == TunnelState::Connected)
            .count();
        (running.len(), connected)
    }

    /// 所有运行中隧道的活动连接，按开始时间倒序。
    pub fn connections(&self) -> Vec<ActiveConnView> {
        let mut out = Vec::new();
        for (id, r) in self.snapshot_running() {
            for c in r.stats().active() {
                out.push(ActiveConnView {
                    id: format!("{id}:{}", c.id),
                    tunnel_id: id.clone(),
                    tunnel_name: r.def().name.clone(),
                    conn_id: c.id,
                    proto: c.proto,
                    client: c.client,
                    target: c.target,
                    start: c.start,
                    bytes_up: c.bytes_up,
                    bytes_down: c.bytes_down,
                });
            }
        }
        out.sort_by_key(|c| std::cmp::Reverse(c.start));
        out
    }

    pub fn close_connection(&self, tunnel_id: &str, conn_id: u64) -> ApiResult<()> {
        match self.get_running(tunnel_id) {
            Some(r) if r.stats().kill(conn_id) => Ok(()),
            _ => Err(error::TUNNEL_CONN_NOT_FOUND.err()),
        }
    }

    pub fn close_all_connections(&self) -> usize {
        self.snapshot_running()
            .values()
            .map(|r| r.stats().kill_all())
            .sum()
    }

    /// 在隧道当前的 SSH 连接上测速，返回测速 ID；进度和结果推到 sink。隧道没有连上时报错。
    pub fn speed_start(&self, id: &str, sink: SpeedSink) -> ApiResult<String> {
        let runner = self.get_running(id);
        let (runner, client) = runner
            .and_then(|r| r.client().map(|c| (r, c)))
            .ok_or_else(|| error::TUNNEL_NOT_CONNECTED.err())?;
        let test_id = new_id();
        let cancel = CancellationToken::new();
        self.speeds
            .lock()
            .unwrap()
            .insert(test_id.clone(), cancel.clone());

        let (me, key) = (self.me.clone(), test_id.clone());
        let (name, limits) = (runner.def().name.clone(), self.tuning.speed.clone());
        tokio::spawn(async move {
            match run_speed(&client, &limits, &cancel, &sink).await {
                Ok((latency, up, down)) => {
                    info!(tunnel = %name, latency_ms = latency.as_millis() as u64, up, down, "测速完成")
                }
                Err(SshError::Cancelled) => {}
                Err(e) => {
                    warn!(tunnel = %name, err = %e, "测速失败");
                    sink(SpeedEvent::Failed { error: e.msg() });
                }
            }
            if let Some(svc) = me.upgrade() {
                svc.speeds.lock().unwrap().remove(&key);
            }
        });
        Ok(test_id)
    }

    /// 取消测速，已经结束时没有影响。
    pub fn speed_cancel(&self, test_id: &str) {
        if let Some(c) = self.speeds.lock().unwrap().remove(test_id) {
            c.cancel();
        }
    }

    /// 全部隧道，带代理密码，用于导出。
    pub fn export(&self) -> ApiResult<Vec<Tunnel>> {
        let mut list = self.store.list().map_err(store_err)?;
        for t in &mut list {
            self.fill_secrets(t)?;
        }
        Ok(list)
    }

    /// 追加导入的隧道（已经校验过，connId 已换成本机的连接），重新生成 ID，不立即启动。
    pub fn import(&self, list: Vec<Tunnel>) -> ApiResult<usize> {
        if list.is_empty() {
            return Ok(0);
        }
        let now = Local::now();
        let mut list = list;
        for t in &mut list {
            t.id = new_id();
            t.created_at = Some(now);
            t.updated_at = Some(now);
            t.normalize();
        }
        let count = list.len();
        self.store
            .modify(|all| {
                for t in &list {
                    if !t.proxy_pass.is_empty() {
                        self.conns
                            .secrets()
                            .set(&t.id, PROXY_PASS, &t.proxy_pass)
                            .map_err(|e| TunnelStoreError(error::SECRET_STORE_FAILED.cause(e)))?;
                    }
                }
                all.extend(list.iter().cloned());
                Ok::<_, TunnelStoreError>(())
            })
            .map_err(|e| e.0)?;
        info!(count, "隧道已导入");
        self.changed();
        Ok(count)
    }
}

/// 依次测延迟、上传、下载。下载放在最后：结束时还在路上的数据不会影响其他结果。
async fn run_speed(
    client: &SshClient,
    limits: &speed::Limits,
    cancel: &CancellationToken,
    sink: &SpeedSink,
) -> Result<(Duration, u64, u64), SshError> {
    let latency = speed::latency(client, cancel).await?;
    sink(SpeedEvent::Latency {
        ms: latency.as_secs_f64() * 1000.0,
    });

    let on_rate = throttle(|rate| sink(SpeedEvent::Upload { rate, done: false }));
    let up = speed::upload(client, limits, cancel, on_rate).await?;
    sink(SpeedEvent::Upload {
        rate: up,
        done: true,
    });

    let on_rate = throttle(|rate| sink(SpeedEvent::Download { rate, done: false }));
    let down = speed::download(client, limits, cancel, on_rate).await?;
    sink(SpeedEvent::Download {
        rate: down,
        done: true,
    });
    Ok((latency, up, down))
}

/// 每隔 SPEED_INTERVAL 最多调用一次 f。
fn throttle(f: impl Fn(u64)) -> impl FnMut(u64) {
    let mut last = Instant::now();
    move |rate| {
        if last.elapsed() >= SPEED_INTERVAL {
            last = Instant::now();
            f(rate);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::rdp::cert::CertStore;
    use crate::core::ssh::known_hosts::HostKeyStore;
    use crate::events::NoopSink;
    use crate::model::SaveConnReq;
    use crate::model::tests::{rdp, ssh};
    use crate::model::tunnel::tests::tunnel;
    use crate::secrets::{MemoryBackend, Secrets};
    use crate::service::hostkey::HostKeyService;
    use crate::store::ConnStore;

    struct Fixture {
        svc: Arc<TunnelService>,
        conns: Arc<ConnService>,
        dir: std::path::PathBuf,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn fixture() -> Fixture {
        let dir = std::env::temp_dir().join(format!("rd-tunnel-{}", new_id()));
        let events: Arc<dyn EventSink> = Arc::new(NoopSink);
        let conns = Arc::new(ConnService::new(
            ConnStore::new(dir.join("connections.json")),
            Secrets::new(Box::new(MemoryBackend::default())),
            HostKeyService::new(
                HostKeyStore::new(dir.join("known_hosts"), vec![]),
                CertStore::new(dir.join("rdp_known_hosts")),
                events.clone(),
            ),
            events.clone(),
        ));
        let svc = TunnelService::new(
            TunnelStore::new(dir.join("tunnels.json")),
            conns.clone(),
            events,
            Tuning::default(),
        );
        Fixture { svc, conns, dir }
    }

    fn add_conn(f: &Fixture, c: Connection) -> String {
        let mut c = c;
        c.id.clear();
        f.conns
            .save(SaveConnReq {
                conn: c,
                ..Default::default()
            })
            .unwrap()
            .conn
            .id
    }

    async fn add_tunnel(f: &Fixture, t: Tunnel) -> TunnelView {
        f.svc
            .save(SaveTunnelReq {
                tunnel: t,
                ..Default::default()
            })
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn save_checks_conn_and_keeps_proxy_pass() {
        let f = fixture();
        let s = add_conn(&f, ssh("srv", ""));
        let r = add_conn(&f, rdp("win", ""));
        let save = |t: Tunnel| {
            f.svc.save(SaveTunnelReq {
                tunnel: t,
                ..Default::default()
            })
        };
        let err = save(tunnel(TunnelType::Local, "missing"))
            .await
            .unwrap_err();
        assert_eq!(
            (err.code, err.msg.i18n),
            (error::TUNNEL_INVALID.0, "err.tunnel.connNotFound")
        );
        let err = save(tunnel(TunnelType::Local, &r)).await.unwrap_err();
        assert_eq!(err.msg.i18n, "err.tunnel.connNotSsh");

        let mut t = tunnel(TunnelType::Dynamic, &s);
        t.name.clear();
        t.proxy_user = "u".into();
        t.proxy_pass = "pp".into();
        let v = save(t).await.unwrap();
        assert_eq!(v.tunnel.name, "srv:1080", "名称为空时用连接名和端口");
        assert!(v.has_proxy_pass);
        assert!(v.tunnel.proxy_pass.is_empty(), "返回给前端时不带密码");

        // 代理密码留空表示不修改；去掉代理用户名时一起删除密码。
        let mut t = v.tunnel.clone();
        t.name = "renamed".into();
        assert!(save(t.clone()).await.unwrap().has_proxy_pass);
        t.proxy_user.clear();
        assert!(!save(t).await.unwrap().has_proxy_pass);

        let copy = f.svc.duplicate(&v.tunnel.id).await.unwrap();
        assert_ne!(copy.tunnel.id, v.tunnel.id);
        assert!(copy.tunnel.name.starts_with("renamed "));
        assert!(!copy.tunnel.auto_start);
    }

    #[tokio::test]
    async fn delete_by_conn_removes_tunnels_and_secrets() {
        let f = fixture();
        let a = add_conn(&f, ssh("a", ""));
        let b = add_conn(&f, ssh("b", ""));
        let mut t = tunnel(TunnelType::Dynamic, &a);
        t.proxy_user = "u".into();
        t.proxy_pass = "pp".into();
        let ta = add_tunnel(&f, t).await.tunnel.id;
        let tb = add_tunnel(&f, tunnel(TunnelType::Local, &b))
            .await
            .tunnel
            .id;

        assert_eq!(f.svc.delete_by_conn(&a).await, vec![ta.clone()]);
        let left: Vec<_> = f
            .svc
            .list()
            .unwrap()
            .into_iter()
            .map(|v| v.tunnel.id)
            .collect();
        assert_eq!(left, [tb]);
        assert!(!f.conns.secrets().has(&ta, PROXY_PASS), "代理密码一起删除");
        assert!(f.svc.delete_by_conn(&a).await.is_empty());
    }

    #[tokio::test]
    async fn account_dial_changes_restart_direct_and_jump_tunnels_only() {
        use crate::commands::accounts::save_and_restart;
        use crate::model::{Account, SaveAccountReq, tests::ssh_of_mut};

        let f = fixture();
        let mut req = SaveAccountReq {
            account: Account {
                user: "alice".into(),
                password: "first".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        req.account = save_and_restart(&f.conns, &f.svc, req.clone())
            .await
            .unwrap()
            .account;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut host = ssh("jump", "");
        let params = ssh_of_mut(&mut host);
        params.host = "127.0.0.1".into();
        params.port = listener.local_addr().unwrap().port().into();
        let other = add_conn(&f, host.clone());
        *host.account_ref_mut() = req.account.id.clone();
        let jump = add_conn(&f, host);
        let target = add_conn(&f, ssh("target", &jump));
        for id in [&jump, &target, &other] {
            let mut t = tunnel(TunnelType::Dynamic, id);
            t.listen_port = 0;
            let id = add_tunnel(&f, t).await.tunnel.id;
            f.svc.start(&id).await.unwrap();
        }
        let before = f.svc.snapshot_running();
        req.account.name = "renamed".into();
        save_and_restart(&f.conns, &f.svc, req.clone())
            .await
            .unwrap();
        for (id, r) in &before {
            assert!(
                Arc::ptr_eq(r, &f.svc.get_running(id).unwrap()),
                "只改名称不重启"
            );
        }
        req.account.user = "bob".into();
        save_and_restart(&f.conns, &f.svc, req).await.unwrap();
        for (id, r) in &before {
            assert_eq!(
                Arc::ptr_eq(r, &f.svc.get_running(id).unwrap()),
                r.def().conn_id == other
            );
        }
        assert_eq!(f.conns.dial_params(&jump).unwrap().user, "bob");
        f.svc.stop_all().await;
    }

    #[tokio::test]
    async fn start_requires_existing_ssh_conn() {
        let f = fixture();
        let a = add_conn(&f, ssh("a", ""));
        let id = add_tunnel(&f, tunnel(TunnelType::Dynamic, &a))
            .await
            .tunnel
            .id;
        f.conns.delete(&a).unwrap();
        let err = f.svc.start(&id).await.unwrap_err();
        assert_eq!(
            (err.code, err.msg.i18n),
            (error::TUNNEL_START_FAILED.0, "err.tunnel.connNotFound")
        );
        assert_eq!(f.svc.running_count(), (0, 0));
    }

    #[tokio::test]
    async fn import_assigns_new_ids() {
        let f = fixture();
        let a = add_conn(&f, ssh("a", ""));
        let mut t = tunnel(TunnelType::Dynamic, &a);
        t.id = "old".into();
        t.proxy_user = "u".into();
        t.proxy_pass = "pp".into();
        assert_eq!(f.svc.import(vec![t]).unwrap(), 1);
        let list = f.svc.export().unwrap();
        assert_eq!(list.len(), 1);
        assert_ne!(list[0].id, "old");
        assert_eq!(list[0].proxy_pass, "pp");
    }
}
