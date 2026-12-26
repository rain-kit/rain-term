use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, State};
use tauri_plugin_autostart::ManagerExt as _;
use tauri_plugin_opener::OpenerExt;
use tracing::info;

use crate::app::AppState;
use crate::config::{AppConfig, ProxyConfig, TerminalConfig, ToolsConfig, TunnelConfig};
use crate::error::{self, ApiResult};
use crate::events;
use crate::i18n;
use crate::service::conn::Settings;
use crate::service::fonts::{self, FontFamily};
use crate::service::proxy;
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
    proxy: ProxyView,
}

/// 设置里的代理，不含密码。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyView {
    #[serde(flatten)]
    config: ProxyConfig,
    has_password: bool,
}

/// 保存或测试代理：密码留空表示使用已保存的，clear_password 为 true 时删除已保存的密码。
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyInput {
    #[serde(flatten)]
    config: ProxyConfig,
    #[serde(default)]
    password: String,
    #[serde(default)]
    clear_password: bool,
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
        proxy: ProxyView {
            config: cfg.proxy,
            has_password: s.conns.proxy().has_password(),
        },
    }
}

/// 写入 config.yaml，内存里的配置由调用方随后更新。
fn save_config(s: &AppState, cfg: &AppConfig) -> ApiResult<()> {
    let old = s.config.lock().unwrap().clone();
    s.config_file
        .lock()
        .unwrap()
        .save(&old, cfg)
        .map_err(|e| error::SETTING_SAVE_FAILED.cause(e))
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
    save_config(&s, &cfg)?;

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

/// 保存设置里的代理。已经建立的连接不受影响，之后新建的连接使用新设置。
#[tauri::command]
pub async fn proxy_save(app: AppHandle, s: S<'_>, input: ProxyInput) -> ApiResult<SettingsView> {
    let mut cfg: AppConfig = s.config.lock().unwrap().clone();
    let mut p = input.config;
    p.host = p.host.trim().to_string();
    p.validate().map_err(|e| error::PARAM_INVALID.msg(e))?;
    proxy::check_password(&input.password)?;
    cfg.proxy = p;
    let svc = s.conns.proxy();
    svc.store_password(&input.password, input.clear_password)?;
    save_config(&s, &cfg)?;
    svc.set_config(cfg.proxy.clone());
    info!(kind = %cfg.proxy.kind, host = %cfg.proxy.host, port = cfg.proxy.port, "代理设置已保存");
    *s.config.lock().unwrap() = cfg;
    Ok(settings_view(&app, &s))
}

/// 用表单里的内容（密码留空时用已保存的）经代理连接 github.com:443，返回耗时（毫秒）。
#[tauri::command]
pub async fn proxy_test(s: S<'_>, input: ProxyInput) -> ApiResult<u64> {
    let mut cfg = input.config;
    cfg.host = cfg.host.trim().to_string();
    cfg.validate().map_err(|e| error::PARAM_INVALID.msg(e))?;
    let svc = s.conns.proxy();
    let pass = if input.password.is_empty() && !input.clear_password {
        svc.password()?
    } else {
        input.password
    };
    let p = proxy::build(&cfg, pass).ok_or_else(|| {
        error::PARAM_INVALID.msg(msg!("err.config.proxyDisabled", "请先选择代理类型"))
    })?;
    proxy::test(&p).await
}

/// 本机安装的字体，按族名排序。
#[tauri::command]
pub async fn font_list() -> ApiResult<Vec<FontFamily>> {
    tokio::task::spawn_blocking(fonts::installed)
        .await
        .map_err(|e| error::SERVICE_ERROR.cause(e))
}

/// 保存导入文件里带的工具配置和系统设置（没有的保持不变），并通知前端重新读取设置。
/// proxy_pass 是文件里的代理密码，文件带有代理设置时才有。
pub(super) fn import_config(
    app: &AppHandle,
    s: &AppState,
    tools: Option<ToolsConfig>,
    settings: Option<Settings>,
    proxy_pass: Option<String>,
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
        if let Some(p) = settings.proxy {
            cfg.proxy = p;
        }
    }
    if let Some(pass) = &proxy_pass {
        s.conns.proxy().store_password(pass, true)?;
    }
    if cfg == old {
        if proxy_pass.is_some() {
            let _ = app.emit(events::SETTINGS_CHANGED, ());
        }
        return Ok(());
    }
    cfg.validate().map_err(|e| error::PARAM_INVALID.msg(e))?;
    save_config(s, &cfg)?;
    s.conns.proxy().set_config(cfg.proxy.clone());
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
