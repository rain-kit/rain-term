use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tauri::image::Image;
use tauri::menu::{CheckMenuItem, IsMenuItem, Menu, MenuItem, PredefinedMenuItem, Submenu};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, Wry};
use tracing::{error, warn};

use crate::app::AppState;
use crate::config::APP_NAME;
use crate::events;
use crate::i18n::pick;
use crate::model::tunnel::TunnelState;
use crate::window;

const TRAY_ID: &str = "main";
/// 托盘菜单最多列出的最近连接数。
const TRAY_RECENT: usize = 8;
const OPEN_PREFIX: &str = "open:";
const TUNNEL_PREFIX: &str = "tunnel:";

static REFRESH_PENDING: AtomicBool = AtomicBool::new(false);

fn icon() -> Image<'static> {
    #[cfg(target_os = "macos")]
    let bytes = include_bytes!("../icons/tray-template.png");
    #[cfg(not(target_os = "macos"))]
    let bytes = include_bytes!("../icons/tray.png");
    Image::from_bytes(bytes).expect("托盘图标无效")
}

pub fn create(app: &AppHandle) -> tauri::Result<()> {
    let (menu, tooltip) = build_menu(app)?;
    TrayIconBuilder::with_id(TRAY_ID)
        .icon_templated(icon())
        .tooltip(tooltip)
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, ev| on_menu(app, ev.id().as_ref()))
        .on_tray_icon_event(|tray, ev| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = ev
            {
                window::show_main(tray.app_handle());
            }
        })
        .build(app)?;
    Ok(())
}

/// 重建托盘菜单，并在 macOS 上同时重建屏幕顶部菜单栏。
/// 切换界面语言、连接列表变化、打开连接、检查更新、隧道状态变化后调用。
pub fn refresh(app: &AppHandle) {
    crate::menu::refresh(app);
    let Some(tray) = app.tray_by_id(TRAY_ID) else {
        return;
    };
    match build_menu(app) {
        Ok((menu, tooltip)) => {
            let _ = tray.set_menu(Some(menu));
            let _ = tray.set_tooltip(Some(tooltip));
        }
        Err(e) => error!(err = %e, "刷新托盘菜单失败"),
    }
}

/// 隧道状态频繁变化时合并刷新，300ms 内最多重建一次菜单。
pub fn refresh_soon(app: &AppHandle) {
    if REFRESH_PENDING.swap(true, Ordering::SeqCst) {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        REFRESH_PENDING.store(false, Ordering::SeqCst);
        refresh(&app);
    });
}

/// 最近打开且仍然存在的连接（ID、名称），最近的在前。
fn recent_conns(s: &AppState) -> Vec<(String, String)> {
    let Ok(conns) = s.conns.list() else {
        return Vec::new();
    };
    s.workspace
        .get()
        .unwrap_or_default()
        .recent
        .into_iter()
        .filter_map(|id| {
            conns
                .iter()
                .find(|c| c.conn.id == id)
                .map(|c| (id, c.conn.name.clone()))
        })
        .take(TRAY_RECENT)
        .collect()
}

/// Windows 菜单把 & 当作快捷键标记。
fn menu_text(s: &str) -> String {
    s.replace('&', "&&")
}

/// “隧道”子菜单：每条隧道一个复选项，然后是全部启动、全部停止。
fn tunnel_menu(app: &AppHandle, s: &AppState) -> tauri::Result<Submenu<Wry>> {
    let list = s.tunnels.list_status();
    let (running, _) = s.tunnels.running_count();
    let mut items: Vec<Box<dyn IsMenuItem<Wry>>> = Vec::new();
    if list.is_empty() {
        let text = pick(["暂无隧道", "尚無隧道", "No tunnels"]);
        items.push(Box::new(MenuItem::with_id(
            app,
            "tunnel_none",
            text,
            false,
            None::<&str>,
        )?));
    }
    for (t, st) in &list {
        let (name, label) = (menu_text(&t.name), st.state.label());
        let text = tr!("{name}（{label}）", "{name}（{label}）", "{name} ({label})");
        items.push(Box::new(CheckMenuItem::with_id(
            app,
            format!("{TUNNEL_PREFIX}{}", t.id),
            text,
            true,
            st.state != TunnelState::Stopped,
            None::<&str>,
        )?));
    }
    items.push(Box::new(PredefinedMenuItem::separator(app)?));
    items.push(Box::new(MenuItem::with_id(
        app,
        "tunnel_start_all",
        pick(["全部启动", "全部啟動", "Start All"]),
        !list.is_empty(),
        None::<&str>,
    )?));
    items.push(Box::new(MenuItem::with_id(
        app,
        "tunnel_stop_all",
        pick(["全部停止", "全部停止", "Stop All"]),
        running > 0,
        None::<&str>,
    )?));
    let refs: Vec<&dyn IsMenuItem<Wry>> = items.iter().map(|b| b.as_ref()).collect();
    Submenu::with_items(app, pick(["隧道", "隧道", "Tunnels"]), true, &refs)
}

fn build_menu(app: &AppHandle) -> tauri::Result<(Menu<Wry>, String)> {
    let state = app.try_state::<AppState>();
    let recent = state
        .as_ref()
        .map(|s| recent_conns(s))
        .unwrap_or_default()
        .into_iter()
        .map(|(id, name)| {
            MenuItem::with_id(
                app,
                format!("{OPEN_PREFIX}{id}"),
                menu_text(&name),
                true,
                None::<&str>,
            )
        })
        .collect::<tauri::Result<Vec<_>>>()?;
    let header = MenuItem::with_id(
        app,
        "recent",
        pick(["最近连接", "最近連線", "Recent Connections"]),
        false,
        None::<&str>,
    )?;
    let show = MenuItem::with_id(
        app,
        "show",
        pick(["显示主界面", "顯示主視窗", "Show Window"]),
        true,
        None::<&str>,
    )?;
    let tunnels = state.as_ref().map(|s| tunnel_menu(app, s)).transpose()?;
    let quit = MenuItem::with_id(
        app,
        "quit",
        pick(["退出", "結束", "Quit"]),
        true,
        None::<&str>,
    )?;
    let update = match state.as_ref().map(|s| s.updater.info()) {
        Some(crate::update::UpdateInfo {
            has_update: true,
            latest: Some(v),
            ..
        }) => {
            let text = tr!(
                "发现新版本 v{v}",
                "發現新版本 v{v}",
                "Update available: v{v}"
            );
            Some(MenuItem::with_id(app, "update", text, true, None::<&str>)?)
        }
        _ => None,
    };
    let sep1 = PredefinedMenuItem::separator(app)?;
    let sep2 = PredefinedMenuItem::separator(app)?;

    let mut items: Vec<&dyn IsMenuItem<Wry>> = Vec::new();
    if !recent.is_empty() {
        items.push(&header);
        items.extend(recent.iter().map(|m| m as &dyn IsMenuItem<Wry>));
        items.push(&sep1);
    }
    items.push(&show);
    if let Some(t) = &tunnels {
        items.push(t);
    }
    if let Some(u) = &update {
        items.push(u);
    }
    items.extend([&sep2 as &dyn IsMenuItem<Wry>, &quit]);
    let menu = Menu::with_items(app, &items)?;

    let (running, connected) = state
        .as_ref()
        .map(|s| s.tunnels.running_count())
        .unwrap_or_default();
    let tooltip = if running == 0 {
        APP_NAME.to_string()
    } else {
        tr!(
            "{APP_NAME}\n隧道运行 {running} 条，已连接 {connected} 条",
            "{APP_NAME}\n隧道執行 {running} 條，已連線 {connected} 條",
            "{APP_NAME}\nTunnels: {running} running, {connected} connected"
        )
    };
    Ok((menu, tooltip))
}

fn on_menu(app: &AppHandle, id: &str) {
    if let Some(conn_id) = id.strip_prefix(OPEN_PREFIX) {
        app.state::<AppState>().workspace.request_open(conn_id);
        window::show_main(app);
        let _ = app.emit(events::TRAY_OPEN, ());
        return;
    }
    let Some(svc) = app.try_state::<AppState>().map(|s| s.tunnels.clone()) else {
        return;
    };
    match id {
        "show" => window::show_main(app),
        "update" => crate::update::request_open(app),
        "quit" => {
            if !window::request_close(app, window::CloseAction::Quit) {
                app.exit(0);
            }
        }
        "tunnel_start_all" => {
            tauri::async_runtime::spawn(async move {
                for (name, err) in svc.start_all().await {
                    warn!(tunnel = %name, err = err.text(), "托盘启动隧道失败");
                }
            });
        }
        "tunnel_stop_all" => {
            tauri::async_runtime::spawn(async move { svc.stop_all().await });
        }
        _ => {
            let Some(tid) = id.strip_prefix(TUNNEL_PREFIX).map(str::to_string) else {
                return;
            };
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                let running = svc
                    .list_status()
                    .into_iter()
                    .any(|(t, st)| t.id == tid && st.state != TunnelState::Stopped);
                if running {
                    svc.stop(&tid).await;
                } else if let Err(e) = svc.start(&tid).await {
                    warn!(id = %tid, err = e.msg.text(), "托盘启动隧道失败");
                }
                // 启动失败时状态没变，也要刷新以恢复复选框。
                refresh_soon(&app);
            });
        }
    }
}
