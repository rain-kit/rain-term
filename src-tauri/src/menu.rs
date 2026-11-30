//! macOS 屏幕顶部的菜单栏。
//!
//! 系统要求保留菜单栏，而且这一层只能放子菜单，不能放直接点击的按钮。
//! 从左到右是应用、文件、编辑、显示、窗口。密钥/用户和隧道在窗口标题栏右侧。
//! 文案跟随界面语言；切换语言后和托盘菜单一起重建。

#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use tauri::menu::{AboutMetadata, Menu, PredefinedMenuItem, Submenu, WINDOW_SUBMENU_ID};
use tauri::{AppHandle, Wry};
#[cfg(target_os = "macos")]
use tracing::error;

use crate::config::APP_NAME;
use crate::i18n::pick;

/// 只在 macOS 上替换默认菜单。其他平台本来就没有这条菜单栏。
pub fn attach(builder: tauri::Builder<Wry>) -> tauri::Builder<Wry> {
    #[cfg(target_os = "macos")]
    {
        builder.menu(macos)
    }
    #[cfg(not(target_os = "macos"))]
    {
        builder
    }
}

/// 语言变化后重建。托盘菜单刷新时一并调用。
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

fn macos(app: &AppHandle) -> tauri::Result<Menu<Wry>> {
    let pkg = app.package_info();
    let config = app.config();
    let about = AboutMetadata {
        name: Some(APP_NAME.to_string()),
        version: Some(pkg.version.to_string()),
        copyright: config.bundle.copyright.clone(),
        authors: config.bundle.publisher.clone().map(|p| vec![p]),
        ..Default::default()
    };
    // 关于、隐藏、退出带上应用名，引号用法和 macOS 系统菜单一致。
    let about_label = tr!("关于“{APP_NAME}”", "關於「{APP_NAME}」", "About {APP_NAME}");
    let hide_label = tr!("隐藏“{APP_NAME}”", "隱藏「{APP_NAME}」", "Hide {APP_NAME}");
    let quit_label = tr!("退出“{APP_NAME}”", "結束「{APP_NAME}」", "Quit {APP_NAME}");

    let app_menu = Submenu::with_items(
        app,
        APP_NAME,
        true,
        &[
            &PredefinedMenuItem::about(app, Some(&about_label), Some(about))?,
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::services(app, Some(pick(["服务", "服務", "Services"])))?,
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::hide(app, Some(&hide_label))?,
            &PredefinedMenuItem::hide_others(
                app,
                Some(pick(["隐藏其他", "隱藏其他", "Hide Others"])),
            )?,
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::quit(app, Some(&quit_label))?,
        ],
    )?;
    let edit = Submenu::with_items(
        app,
        pick(["编辑", "編輯", "Edit"]),
        true,
        &[
            &PredefinedMenuItem::undo(app, Some(pick(["撤销", "還原", "Undo"])))?,
            &PredefinedMenuItem::redo(app, Some(pick(["重做", "重做", "Redo"])))?,
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::cut(app, Some(pick(["剪切", "剪下", "Cut"])))?,
            &PredefinedMenuItem::copy(app, Some(pick(["拷贝", "拷貝", "Copy"])))?,
            &PredefinedMenuItem::paste(app, Some(pick(["粘贴", "貼上", "Paste"])))?,
            &PredefinedMenuItem::select_all(app, Some(pick(["全选", "全選", "Select All"])))?,
        ],
    )?;
    // 文件菜单在 macOS 上只有关闭窗口，和系统默认菜单一致。
    let file = Submenu::with_items(
        app,
        pick(["文件", "檔案", "File"]),
        true,
        &[&PredefinedMenuItem::close_window(
            app,
            Some(pick(["关闭窗口", "關閉視窗", "Close Window"])),
        )?],
    )?;
    let view = Submenu::with_items(
        app,
        pick(["显示", "檢視", "View"]),
        true,
        &[&PredefinedMenuItem::fullscreen(
            app,
            Some(pick(["进入全屏", "進入全螢幕", "Enter Full Screen"])),
        )?],
    )?;
    // 这个 id 会让系统把它当成 Window 菜单，自动补上窗口列表。
    let window = Submenu::with_id_and_items(
        app,
        WINDOW_SUBMENU_ID,
        pick(["窗口", "視窗", "Window"]),
        true,
        &[
            &PredefinedMenuItem::minimize(app, Some(pick(["最小化", "最小化", "Minimize"])))?,
            // macOS 上这项是 Zoom，对应系统菜单里的「缩放」。
            &PredefinedMenuItem::maximize(app, Some(pick(["缩放", "縮放", "Zoom"])))?,
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::close_window(
                app,
                Some(pick(["关闭窗口", "關閉視窗", "Close Window"])),
            )?,
        ],
    )?;

    Menu::with_items(app, &[&app_menu, &file, &edit, &view, &window])
}
