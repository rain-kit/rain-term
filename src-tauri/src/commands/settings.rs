use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, State};
use tauri_plugin_autostart::ManagerExt as _;
use tauri_plugin_opener::OpenerExt;
use tracing::info;

use crate::app::AppState;
use crate::config::{self, AppConfig, TerminalConfig, ToolsConfig, TunnelConfig};
use crate::error::{self, ApiResult};
use crate::events;
use crate::i18n;
use crate::service::conn::Settings;
use crate::service::fonts::{self, FontFamily};
use crate::{tray, window};

type S<'a> = State<'a, AppState>;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsView {
    theme: String,
    language: String,
    system_language: &'static str,
    terminal: TerminalConfig,
    tools: ToolsConfig,
    tunnel: TunnelConfig,
    close_to_tray: bool,
    minimize_action: String,
    silent_start: bool,
    auto_launch: bool,
    version: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsInput {
    theme: String,
    language: String,
    /// 不传时保持不变。
    #[serde(default)]
    terminal: Option<TerminalConfig>,
    /// 不传时保持不变。
    #[serde(default)]
    tools: Option<ToolsConfig>,
    /// 不传时保持不变。
    #[serde(default)]
    tunnel: Option<TunnelConfig>,
    close_to_tray: bool,
    minimize_action: String,
    silent_start: bool,
}

fn settings_view(app: &AppHandle, s: &AppState) -> SettingsView {
    let cfg = s.config.lock().unwrap().clone();
    SettingsView {
        theme: cfg.ui.theme,
        language: cfg.ui.language,
        system_language: i18n::system().tag(),
        terminal: cfg.terminal,
        tools: cfg.tools,
        tunnel: cfg.tunnel,
        close_to_tray: cfg.app.close_to_tray,
        minimize_action: cfg.app.minimize_action,
        silent_start: cfg.app.silent_start,
        auto_launch: app.autolaunch().is_enabled().unwrap_or(false),
        version: app.package_info().version.to_string(),
    }
}

#[tauri::command]
pub async fn settings_get(app: AppHandle, s: S<'_>) -> ApiResult<SettingsView> {
    Ok(settings_view(&app, &s))
}

#[tauri::command]
pub async fn settings_save(
    app: AppHandle,
    s: S<'_>,
    input: SettingsInput,
) -> ApiResult<SettingsView> {
    let mut cfg: AppConfig = s.config.lock().unwrap().clone();
    cfg.ui.theme = input.theme;
    cfg.ui.language = input.language;
    if let Some(t) = input.terminal {
        cfg.terminal = t;
    }
    if let Some(t) = input.tools {
        cfg.tools = t;
    }
    if let Some(t) = input.tunnel {
        cfg.tunnel = t;
    }
    cfg.app.close_to_tray = input.close_to_tray;
    cfg.app.minimize_action = input.minimize_action;
    cfg.app.silent_start = input.silent_start;
    cfg.validate().map_err(|e| error::PARAM_INVALID.msg(e))?;
    config::save(&s.data_dir, &cfg).map_err(|e| error::SETTING_SAVE_FAILED.cause(e))?;

    window::apply_theme(&app, &cfg.ui.theme);
    i18n::set(&cfg.ui.language);
    tray::refresh(&app);
    info!(
        theme = %cfg.ui.theme,
        language = %cfg.ui.language,
        close_to_tray = cfg.app.close_to_tray,
        minimize_action = %cfg.app.minimize_action,
        silent_start = cfg.app.silent_start,
        "设置已保存"
    );
    *s.config.lock().unwrap() = cfg;
    Ok(settings_view(&app, &s))
}

#[tauri::command]
pub async fn settings_set_autolaunch(
    app: AppHandle,
    s: S<'_>,
    enable: bool,
) -> ApiResult<SettingsView> {
    let al = app.autolaunch();
    let r = if enable { al.enable() } else { al.disable() };
    r.map_err(|e| error::AUTOSTART_FAILED.cause(e))?;
    info!(enable, "开机自启已更新");
    Ok(settings_view(&app, &s))
}

/// 本机安装的字体，按族名排序。
#[tauri::command]
pub async fn font_list() -> ApiResult<Vec<FontFamily>> {
    tokio::task::spawn_blocking(fonts::installed)
        .await
        .map_err(|e| error::SERVICE_ERROR.cause(e))
}

/// 保存导入文件里带的工具配置和系统设置（没有的保持不变），并通知前端重新读取设置。
pub(super) fn import_config(
    app: &AppHandle,
    s: &AppState,
    tools: Option<ToolsConfig>,
    settings: Option<Settings>,
) -> ApiResult<()> {
    let old: AppConfig = s.config.lock().unwrap().clone();
    let mut cfg = old.clone();
    if let Some(tools) = tools {
        cfg.tools = tools;
    }
    if let Some(settings) = settings {
        cfg.ui = settings.ui;
        cfg.terminal = settings.terminal;
        if let Some(t) = settings.tunnel {
            cfg.tunnel = t;
        }
    }
    if cfg == old {
        return Ok(());
    }
    cfg.validate().map_err(|e| error::PARAM_INVALID.msg(e))?;
    config::save(&s.data_dir, &cfg).map_err(|e| error::SETTING_SAVE_FAILED.cause(e))?;
    window::apply_theme(app, &cfg.ui.theme);
    i18n::set(&cfg.ui.language);
    tray::refresh(app);
    *s.config.lock().unwrap() = cfg;
    info!("已导入工具配置和系统设置");
    let _ = app.emit(events::SETTINGS_CHANGED, ());
    Ok(())
}

/// 用系统浏览器打开链接（终端里点击的网址），只接受 http / https。
#[tauri::command]
pub async fn open_url(app: AppHandle, url: String) -> ApiResult<()> {
    let lower = url.to_ascii_lowercase();
    if !lower.starts_with("http://") && !lower.starts_with("https://") {
        return Err(error::PARAM_INVALID.err());
    }
    app.opener()
        .open_url(url, None::<&str>)
        .map_err(|e| error::OPEN_URL_FAILED.cause(e))
}
