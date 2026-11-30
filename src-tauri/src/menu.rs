//! macOS 屏幕顶部的菜单栏。
//!
//! 系统要求保留菜单栏，而且这一层只能放子菜单，不能放直接点击的按钮。
//! 密钥/用户和隧道各放一个菜单，里面一项打开对应窗口。设置留在窗口标题栏右侧，方便看到更新提醒。
//! 有隧道在运行时，菜单名带上已连接数，例如「隧道 1/3」。

#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use tauri::menu::{AboutMetadata, Menu, MenuItem, PredefinedMenuItem, Submenu, WINDOW_SUBMENU_ID};
use tauri::{AppHandle, Emitter, Manager, Wry};
#[cfg(target_os = "macos")]
use tracing::error;

use crate::app::AppState;
use crate::events;
use crate::i18n::pick;
use crate::model::tunnel::TunnelState;
use crate::window;

const OPEN_KEYS: &str = "menu-keys";
const OPEN_TUNNELS: &str = "menu-tunnels";

/// 只在 macOS 上替换默认菜单。其他平台本来就没有这条菜单栏。
pub fn attach(builder: tauri::Builder<Wry>) -> tauri::Builder<Wry> {
    #[cfg(target_os = "macos")]
    {
        builder
            .menu(macos)
            .on_menu_event(|app, ev| on_menu(app, ev.id().as_ref()))
    }
    #[cfg(not(target_os = "macos"))]
    {
        builder
    }
}

/// 语言或隧道状态变化后重建。托盘菜单刷新时一并调用。
pub fn refresh(app: &AppHandle) {
    #[cfg(target_os = "macos")]
    {
        let menu = match macos(app) {
            Ok(menu) => menu,
            Err(e) => {
                error!(err = %e, "刷新菜单栏失败");
                return;
            }
        };
        if let Err(e) = app.set_menu(menu) {
            error!(err = %e, "刷新菜单栏失败");
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = app;
}

fn on_menu(app: &AppHandle, id: &str) {
    if id != OPEN_KEYS && id != OPEN_TUNNELS {
        return;
    }
    window::show_main(app);
    let _ = app.emit(events::MENU_OPEN, id);
}

fn macos(app: &AppHandle) -> tauri::Result<Menu<Wry>> {
    let pkg = app.package_info();
    let config = app.config();
    let about = AboutMetadata {
        name: Some(pkg.name.clone()),
        version: Some(pkg.version.to_string()),
        copyright: config.bundle.copyright.clone(),
        authors: config.bundle.publisher.clone().map(|p| vec![p]),
        ..Default::default()
    };

    let app_menu = Submenu::with_items(
        app,
        pkg.name.clone(),
        true,
        &[
            &PredefinedMenuItem::about(app, None, Some(about))?,
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::services(app, None)?,
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::hide(app, None)?,
            &PredefinedMenuItem::hide_others(app, None)?,
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::quit(app, None)?,
        ],
    )?;
    let edit = Submenu::with_items(
        app,
        "Edit",
        true,
        &[
            &PredefinedMenuItem::undo(app, None)?,
            &PredefinedMenuItem::redo(app, None)?,
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::cut(app, None)?,
            &PredefinedMenuItem::copy(app, None)?,
            &PredefinedMenuItem::paste(app, None)?,
            &PredefinedMenuItem::select_all(app, None)?,
        ],
    )?;
    // 英文里的 & 是助记符，要写成 && 才会显示成 &。
    let keys = open_menu(
        app,
        OPEN_KEYS,
        pick(["密钥/用户", "金鑰/使用者", "Keys && Users"]),
        pick(["打开密钥/用户…", "打開金鑰/使用者…", "Open Keys && Users…"]),
    )?;
    let tunnels = open_menu(
        app,
        OPEN_TUNNELS,
        &tunnels_title(app),
        pick(["打开隧道…", "打開隧道…", "Open Tunnels…"]),
    )?;
    // 这个 id 会让系统把它当成 Window 菜单，自动补上窗口列表。
    let window = Submenu::with_id_and_items(
        app,
        WINDOW_SUBMENU_ID,
        "Window",
        true,
        &[
            &PredefinedMenuItem::minimize(app, None)?,
            &PredefinedMenuItem::maximize(app, None)?,
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::close_window(app, None)?,
        ],
    )?;

    Menu::with_items(app, &[&app_menu, &edit, &keys, &tunnels, &window])
}

fn open_menu(app: &AppHandle, id: &str, title: &str, label: &str) -> tauri::Result<Submenu<Wry>> {
    let item = MenuItem::with_id(app, id, label, true, None::<&str>)?;
    Submenu::with_items(app, title, true, &[&item])
}

/// 没有在运行的隧道时只显示名称。
fn tunnels_title(app: &AppHandle) -> String {
    let name = pick(["隧道", "隧道", "Tunnels"]);
    let Some(state) = app.try_state::<AppState>() else {
        return name.to_string();
    };
    let list = state.tunnels.list_status();
    let running = list
        .iter()
        .filter(|(_, st)| st.state != TunnelState::Stopped)
        .count();
    if running == 0 {
        return name.to_string();
    }
    let connected = list
        .iter()
        .filter(|(_, st)| st.state == TunnelState::Connected)
        .count();
    format!("{name} {connected}/{}", list.len())
}
