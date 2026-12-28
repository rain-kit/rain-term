use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tauri::{App, AppHandle, Emitter, Manager, RunEvent};
use tracing::{error, info, warn};

use crate::config::{AppConfig, ConfigFile};
use crate::core::rdp::cert::CertStore;
use crate::core::ssh::known_hosts::HostKeyStore;
use crate::events::{self, EventSink};
use crate::logging;
use crate::secrets::{FileBackend, Secrets};
use crate::service::accounts::AccountService;
use crate::service::conn::ConnService;
use crate::service::docker::DockerService;
use crate::service::hostkey::HostKeyService;
use crate::service::keys::KeyService;
use crate::service::monitor::MonitorService;
use crate::service::pool::ClientPool;
use crate::service::rdp::RdpService;
use crate::service::session::SessionService;
use crate::service::sftp::SftpService;
use crate::service::traffic::{TrafficService, UsageStore};
use crate::service::tunnel::{Tuning, TunnelService};
use crate::service::workspace::WorkspaceService;
use crate::store::{ConnStore, TunnelStore};
use crate::update::{self, Updater};
use crate::{tray, window};

/// 每日流量写盘间隔（秒），退出时也会写一次。
const USAGE_SAVE_SECS: u64 = 60;

pub struct AppState {
    pub data_dir: PathBuf,
    /// 运行时生效的配置，含环境变量的覆盖。
    pub config: Mutex<AppConfig>,
    pub config_file: Mutex<ConfigFile>,
    pub conns: Arc<ConnService>,
    pub keys: Arc<KeyService>,
    pub accounts: Arc<AccountService>,
    pub host_keys: Arc<HostKeyService>,
    pub pool: Arc<ClientPool>,
    pub sessions: Arc<SessionService>,
    pub sftp: Arc<SftpService>,
    pub rdp: Arc<RdpService>,
    pub monitor: Arc<MonitorService>,
    pub docker: Arc<DockerService>,
    pub tunnels: Arc<TunnelService>,
    pub traffic: Arc<TrafficService>,
    pub workspace: WorkspaceService,
    pub updater: Updater,
}

impl AppState {
    pub fn log_dir(&self) -> PathBuf {
        self.data_dir.join("logs")
    }

    /// 关闭全部终端会话、SFTP 面板、远程桌面、服务器监控、容器日志和 SSH 连接。
    /// 隧道不受影响，留在托盘时照常转发，退出程序时才停止。
    pub fn close_all(&self) {
        self.sessions.close_all();
        self.sftp.close_all();
        self.rdp.close_all();
        self.monitor.close_all();
        self.docker.close_all();
        self.pool.close_all();
    }
}

struct TauriSink(AppHandle);

impl EventSink for TauriSink {
    fn emit(&self, event: &str, payload: serde_json::Value) {
        let _ = self.0.emit(event, payload);
        // 托盘菜单里列出的最近连接要跟着改名、删除更新。
        if event == events::CONN_CHANGED {
            tray::refresh(&self.0);
        }
    }

    fn show_main_window(&self) {
        let app = self.0.clone();
        let _ = self.0.run_on_main_thread(move || window::show_main(&app));
    }
}

pub fn setup(
    app: &mut App,
    data_dir: PathBuf,
    cfg: AppConfig,
    config_file: ConfigFile,
) -> Result<(), Box<dyn std::error::Error>> {
    let handle = app.handle().clone();
    let sink: Arc<dyn EventSink> = Arc::new(TauriSink(handle.clone()));
    let host_keys = HostKeyService::new(
        HostKeyStore::new(
            data_dir.join("known_hosts"),
            HostKeyStore::user_known_hosts(),
        ),
        CertStore::new(data_dir.join("rdp_known_hosts")),
        sink.clone(),
    );
    let conns = Arc::new(ConnService::new(
        ConnStore::new(data_dir.join("connections.json")),
        Secrets::new(Box::new(FileBackend::open(&data_dir)?)),
        host_keys.clone(),
        sink.clone(),
    ));
    conns.proxy().set_config(cfg.proxy.clone());
    let traffic = Arc::new(TrafficService::new(UsageStore::open(
        data_dir.join("tunnel_traffic.json"),
    )));
    let tunnels = TunnelService::with_traffic(
        TunnelStore::new(data_dir.join("tunnels.json")),
        conns.clone(),
        sink,
        Tuning::default(),
        Some(traffic.clone()),
    );
    let keys = conns.keys().clone();
    let accounts = conns.accounts().clone();
    let pool = ClientPool::new(conns.clone());
    let sessions = SessionService::new(conns.clone(), pool.clone());
    let sftp = SftpService::new(conns.clone(), pool.clone());
    let rdp = RdpService::new(conns.clone(), pool.clone(), host_keys.clone());
    let monitor = MonitorService::new(conns.clone(), pool.clone());
    let docker = DockerService::new(conns.clone(), pool.clone());
    let workspace = WorkspaceService::new(data_dir.join("workspace.json"));
    let updater = Updater::new(app.package_info().version.to_string());
    let silent = cfg.app.silent_start;
    app.manage(AppState {
        data_dir,
        config: Mutex::new(cfg),
        config_file: Mutex::new(config_file),
        conns,
        keys,
        accounts,
        host_keys,
        pool,
        sessions,
        sftp,
        rdp,
        monitor,
        docker,
        tunnels: tunnels.clone(),
        traffic,
        workspace,
        updater,
    });

    let log_app = handle.clone();
    logging::ring().set_listener(move |e| {
        let _ = log_app.emit(events::LOG, e);
    });

    if let Err(e) = tray::create(&handle) {
        error!(err = %e, "创建托盘图标失败");
    }
    let tray_app = handle.clone();
    tunnels.on_change(move || tray::refresh_soon(&tray_app));
    update::spawn(handle.clone());

    if silent {
        window::set_dock_visible(&handle, false);
    } else {
        window::show_main(&handle);
    }

    spawn_traffic(handle.clone());
    tauri::async_runtime::spawn(async move {
        for (name, err) in tunnels.start_auto().await {
            warn!(tunnel = %name, err = err.text(), "自动启动隧道失败");
        }
    });
    Ok(())
}

/// 每秒采样一次，最后一条停止后继续推送一个完整的图表窗口，再停止空闲推送。
fn spawn_traffic(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        for n in 1u64.. {
            tick.tick().await;
            let st = app.state::<AppState>();
            if let Some(tr) = st.traffic.sample() {
                let _ = app.emit(events::TUNNEL_TRAFFIC, tr);
            }
            if n % USAGE_SAVE_SECS == 0 {
                st.traffic.save_usage();
            }
        }
    });
}

pub fn on_run_event(app: &AppHandle, ev: RunEvent) {
    match ev {
        // 最后一个窗口关闭时：开启“关闭到托盘”或是最小化时关闭的，保留后台运行。
        // 界面已经销毁，终端和远程桌面没有地方显示，断开连接；再次打开时按上次的标签恢复。
        RunEvent::ExitRequested {
            code: None, api, ..
        } => {
            if window::request_close(app, window::CloseAction::Quit) {
                api.prevent_exit();
                return;
            }
            let to_tray = window::take_closed_by_minimize()
                || app
                    .state::<AppState>()
                    .config
                    .lock()
                    .unwrap()
                    .app
                    .close_to_tray;
            if to_tray {
                api.prevent_exit();
                window::set_dock_visible(app, false);
                if let Some(s) = app.try_state::<AppState>() {
                    s.close_all();
                }
            } else {
                app.exit(0);
            }
        }
        RunEvent::Exit => {
            if let Some(s) = app.try_state::<AppState>() {
                s.close_all();
                let tunnels = s.tunnels.clone();
                tauri::async_runtime::block_on(async move {
                    let stop = tokio::time::timeout(Duration::from_secs(10), tunnels.stop_all());
                    if stop.await.is_err() {
                        warn!("停止隧道超时，直接退出");
                    }
                });
                s.traffic.flush();
            }
            info!("程序退出");
        }
        #[cfg(target_os = "macos")]
        RunEvent::Reopen { .. } => window::show_main(app),
        _ => {}
    }
}
