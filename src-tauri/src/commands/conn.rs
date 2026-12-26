use std::path::{Path, PathBuf};

use serde::Serialize;
use tauri::{AppHandle, State, Wry};
use tauri_plugin_dialog::{DialogExt, FileDialogBuilder};

use crate::app::AppState;
use crate::error::{self, ApiResult};
use crate::i18n::pick;
use crate::model::{ConnView, SaveConnReq, TestResult};
use crate::service::conn::{ConnService, Counts};

type S<'a> = State<'a, AppState>;

#[tauri::command]
pub async fn conn_list(s: S<'_>) -> ApiResult<Vec<ConnView>> {
    s.conns.list()
}

#[tauri::command]
pub async fn conn_get(s: S<'_>, id: String) -> ApiResult<ConnView> {
    s.conns.get(&id)
}

/// 保存连接；地址、用户、密码、私钥、跳板机等改了时，重启经过它的运行中隧道。
#[tauri::command]
pub async fn conn_save(s: S<'_>, req: SaveConnReq) -> ApiResult<ConnView> {
    let id = req.conn.id.clone();
    let before = (!id.is_empty()).then(|| s.conns.dial_params(&id)).flatten();
    let v = s.conns.save(req)?;
    if before.is_some() && before != s.conns.dial_params(&id) {
        s.tunnels.restart_by_conn(&id).await;
    }
    Ok(v)
}

/// 改为直接连接（不再经代理），经过它的运行中隧道随之重启。
#[tauri::command]
pub async fn conn_use_direct(s: S<'_>, id: String) -> ApiResult<()> {
    s.conns.use_direct(&id)?;
    s.tunnels.restart_by_conn(&id).await;
    Ok(())
}

#[tauri::command]
pub async fn conn_duplicate(s: S<'_>, id: String) -> ApiResult<ConnView> {
    s.conns.duplicate(&id)
}

#[tauri::command]
pub async fn conn_delete(s: S<'_>, id: String) -> ApiResult<()> {
    s.conns.delete(&id)?;
    for tid in s.tunnels.delete_by_conn(&id).await {
        s.traffic.remove(&tid);
    }
    Ok(())
}

#[tauri::command]
pub async fn conn_reorder(s: S<'_>, ids: Vec<String>) -> ApiResult<()> {
    s.conns.reorder(&ids)
}

/// 把连接移到另一个分组（空字符串表示未分组），同时按 ids 调整顺序。
#[tauri::command]
pub async fn conn_move(s: S<'_>, id: String, group: String, ids: Vec<String>) -> ApiResult<()> {
    s.conns.move_to_group(&id, &group, &ids)
}

#[tauri::command]
pub async fn conn_test(s: S<'_>, req: SaveConnReq) -> ApiResult<TestResult> {
    s.conns.test(req).await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportResult {
    path: String,
    #[serde(flatten)]
    counts: Counts,
}

/// 选择保存位置，把连接、密钥、用户、工具配置和系统设置导出到一个文件，ids 为空时导出全部（含隧道）。
/// 私钥和密码用 password 加密。取消时返回 None。
#[tauri::command]
pub async fn conn_export(
    app: AppHandle,
    s: S<'_>,
    ids: Vec<String>,
    password: String,
) -> ApiResult<Option<ExportResult>> {
    if password.is_empty() {
        return Err(error::PARAM_INVALID.err());
    }
    let name = format!("rain-term-{}.json", chrono::Local::now().format("%Y%m%d"));
    let dlg = app
        .dialog()
        .file()
        .set_title(pick(["导出", "匯出", "Export"]))
        .add_filter("JSON", &["json"])
        .set_file_name(name);
    let Some(path) = choose(dlg, true).await else {
        return Ok(None);
    };
    let cfg = s.config.lock().unwrap().clone();
    let tunnels = if ids.is_empty() {
        s.tunnels.export()?
    } else {
        Vec::new()
    };
    let conns = s.conns.clone();
    let (text, counts) =
        tokio::task::spawn_blocking(move || conns.export(&ids, &cfg, &password, tunnels))
            .await
            .map_err(|e| error::SERVICE_ERROR.cause(e))??;
    crate::util::write_file_atomic(&path, text.as_bytes())
        .map_err(|e| error::EXPORT_FAILED.cause(e))?;
    Ok(Some(ExportResult {
        path: path.display().to_string(),
        counts,
    }))
}

/// 选择本应用导出的文件并检查格式，返回文件路径，之后再询问导出密码；取消时返回 None。
#[tauri::command]
pub async fn conn_import_pick(app: AppHandle) -> ApiResult<Option<String>> {
    let dlg = app
        .dialog()
        .file()
        .set_title(pick(["导入", "匯入", "Import"]))
        .add_filter("JSON", &["json"]);
    let Some(path) = choose(dlg, false).await else {
        return Ok(None);
    };
    ConnService::read_import_file(&path)?;
    Ok(Some(path.display().to_string()))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportResult {
    #[serde(flatten)]
    counts: Counts,
    /// 文件里带有工具配置或系统设置，已经替换。
    settings: bool,
}

/// 用导出密码导入 conn_import_pick 选好的文件；文件里带有工具配置和系统设置时一并替换。
#[tauri::command]
pub async fn conn_import(
    app: AppHandle,
    s: S<'_>,
    path: String,
    password: String,
) -> ApiResult<ImportResult> {
    let text = ConnService::read_import_file(Path::new(&path))?;
    let conns = s.conns.clone();
    let r = tokio::task::spawn_blocking(move || conns.import(&text, &password))
        .await
        .map_err(|e| error::SERVICE_ERROR.cause(e))??;
    let mut counts = r.counts;
    counts.tunnels = s.tunnels.import(r.tunnels)?;
    let settings = r.tools.is_some() || r.settings.is_some();
    super::settings::import_config(&app, &s, r.tools, r.settings, r.proxy_pass)?;
    Ok(ImportResult { counts, settings })
}

/// 选择 FinalShell 的数据目录（或其中的 conn 目录）并导入。取消时返回 None。
#[tauri::command]
pub async fn conn_import_dir(app: AppHandle, s: S<'_>) -> ApiResult<Option<usize>> {
    let dlg = app.dialog().file().set_title(pick([
        "选择 FinalShell 数据目录",
        "選擇 FinalShell 資料目錄",
        "Choose the FinalShell data folder",
    ]));
    let Some(path) = choose_folder(dlg).await else {
        return Ok(None);
    };
    s.conns.import_finalshell(&path).map(Some)
}

/// 选择 MobaXterm 会话文件并导入。取消时返回 None。
#[tauri::command]
pub async fn conn_import_moba(app: AppHandle, s: S<'_>) -> ApiResult<Option<usize>> {
    let dlg = app
        .dialog()
        .file()
        .set_title(pick([
            "导入 MobaXterm",
            "匯入 MobaXterm",
            "Import MobaXterm",
        ]))
        .add_filter("MobaXterm", &["mxtsessions", "moba", "mobaconf", "ini"]);
    let Some(path) = choose(dlg, false).await else {
        return Ok(None);
    };
    s.conns.import_mobaxterm(&path).map(Some)
}

/// 选择 OpenSSH 配置文件（通常是 ~/.ssh/config）并导入。取消时返回 None。
#[tauri::command]
pub async fn conn_import_ssh_config(app: AppHandle, s: S<'_>) -> ApiResult<Option<usize>> {
    let mut dlg = app.dialog().file().set_title(pick([
        "选择 OpenSSH 配置文件（通常是 ~/.ssh/config）",
        "選擇 OpenSSH 設定檔（通常是 ~/.ssh/config）",
        "Choose an OpenSSH config file (usually ~/.ssh/config)",
    ]));
    if let Some(dir) = dirs::home_dir()
        .map(|h| h.join(".ssh"))
        .filter(|d| d.is_dir())
    {
        dlg = dlg.set_directory(dir);
    }
    let Some(path) = choose(dlg, false).await else {
        return Ok(None);
    };
    s.conns.import_ssh_config(&path).map(Some)
}

/// 选择 Xshell 的会话目录并导入。取消时返回 None。
#[tauri::command]
pub async fn conn_import_xshell(app: AppHandle, s: S<'_>) -> ApiResult<Option<usize>> {
    let mut dlg = app.dialog().file().set_title(pick([
        "选择 Xshell 会话目录",
        "選擇 Xshell 工作階段目錄",
        "Choose the Xshell sessions folder",
    ]));
    if let Some(dir) = dirs::document_dir()
        .map(|d| d.join("NetSarang Computer"))
        .filter(|d| d.is_dir())
    {
        dlg = dlg.set_directory(dir);
    }
    let Some(path) = choose_folder(dlg).await else {
        return Ok(None);
    };
    s.conns.import_xshell(&path).map(Some)
}

/// 选择 SecureCRT 的 Sessions 目录并导入。取消时返回 None。
#[tauri::command]
pub async fn conn_import_securecrt(app: AppHandle, s: S<'_>) -> ApiResult<Option<usize>> {
    let mut dlg = app.dialog().file().set_title(pick([
        "选择 SecureCRT 的 Sessions 目录",
        "選擇 SecureCRT 的 Sessions 目錄",
        "Choose the SecureCRT Sessions folder",
    ]));
    if let Some(dir) = dirs::config_dir()
        .map(|d| d.join("VanDyke").join("Config").join("Sessions"))
        .filter(|d| d.is_dir())
    {
        dlg = dlg.set_directory(dir);
    }
    let Some(path) = choose_folder(dlg).await else {
        return Ok(None);
    };
    s.conns.import_securecrt(&path).map(Some)
}

/// 导入 PuTTY / KiTTY 的会话：file 为 false 时读本机注册表，否则选择注册表导出的 .reg 文件。取消时返回 None。
#[tauri::command]
pub async fn conn_import_putty(app: AppHandle, s: S<'_>, file: bool) -> ApiResult<Option<usize>> {
    if !file {
        let conns = s.conns.clone();
        return blocking(move || conns.import_putty(None)).await.map(Some);
    }
    let dlg = app
        .dialog()
        .file()
        .set_title(pick([
            "导入 PuTTY / KiTTY",
            "匯入 PuTTY / KiTTY",
            "Import PuTTY / KiTTY",
        ]))
        .add_filter(pick(["注册表文件", "登錄檔", "Registry file"]), &["reg"]);
    let Some(path) = choose(dlg, false).await else {
        return Ok(None);
    };
    s.conns.import_putty(Some(&path)).map(Some)
}

/// 导入 WinSCP 的站点：file 为 false 时读本机保存的站点，否则选择 WinSCP.ini 或 .reg 文件。取消时返回 None。
#[tauri::command]
pub async fn conn_import_winscp(app: AppHandle, s: S<'_>, file: bool) -> ApiResult<Option<usize>> {
    if !file {
        let conns = s.conns.clone();
        return blocking(move || conns.import_winscp(None)).await.map(Some);
    }
    let mut dlg = app
        .dialog()
        .file()
        .set_title(pick(["导入 WinSCP", "匯入 WinSCP", "Import WinSCP"]))
        .add_filter("WinSCP", &["ini", "reg"]);
    if let Some(dir) = dirs::config_dir().filter(|d| d.join("WinSCP.ini").is_file()) {
        dlg = dlg.set_directory(dir);
    }
    let Some(path) = choose(dlg, false).await else {
        return Ok(None);
    };
    s.conns.import_winscp(Some(&path)).map(Some)
}

/// 选择 mRemoteNG 的 confCons.xml 并导入。取消时返回 None。
#[tauri::command]
pub async fn conn_import_mremoteng(app: AppHandle, s: S<'_>) -> ApiResult<Option<usize>> {
    let mut dlg = app
        .dialog()
        .file()
        .set_title(pick([
            "导入 mRemoteNG",
            "匯入 mRemoteNG",
            "Import mRemoteNG",
        ]))
        .add_filter("mRemoteNG", &["xml"]);
    if let Some(dir) = dirs::config_dir()
        .map(|d| d.join("mRemoteNG"))
        .filter(|d| d.is_dir())
    {
        dlg = dlg.set_directory(dir);
    }
    let Some(path) = choose(dlg, false).await else {
        return Ok(None);
    };
    s.conns.import_mremoteng(&path).map(Some)
}

/// 选择 Tabby 的 config.yaml 并导入。取消时返回 None。
#[tauri::command]
pub async fn conn_import_tabby(app: AppHandle, s: S<'_>) -> ApiResult<Option<usize>> {
    let mut dlg = app
        .dialog()
        .file()
        .set_title(pick(["导入 Tabby", "匯入 Tabby", "Import Tabby"]))
        .add_filter("YAML", &["yaml", "yml"]);
    if let Some(dir) = dirs::config_dir()
        .map(|d| d.join("tabby"))
        .filter(|d| d.is_dir())
    {
        dlg = dlg.set_directory(dir);
    }
    let Some(path) = choose(dlg, false).await else {
        return Ok(None);
    };
    s.conns.import_tabby(&path).map(Some)
}

/// 选择 WindTerm 的 user.sessions 并导入。取消时返回 None。
#[tauri::command]
pub async fn conn_import_windterm(app: AppHandle, s: S<'_>) -> ApiResult<Option<usize>> {
    let mut dlg = app
        .dialog()
        .file()
        .set_title(pick(["导入 WindTerm", "匯入 WindTerm", "Import WindTerm"]))
        .add_filter("WindTerm", &["sessions", "json"]);
    let default = dirs::home_dir().map(|h| {
        h.join(".wind")
            .join("profiles")
            .join("default.v10")
            .join("terminal")
    });
    if let Some(dir) = default.filter(|d| d.is_dir()) {
        dlg = dlg.set_directory(dir);
    }
    let Some(path) = choose(dlg, false).await else {
        return Ok(None);
    };
    s.conns.import_windterm(&path).map(Some)
}

/// 选择 electerm 导出的书签文件并导入。取消时返回 None。
#[tauri::command]
pub async fn conn_import_electerm(app: AppHandle, s: S<'_>) -> ApiResult<Option<usize>> {
    let dlg = app
        .dialog()
        .file()
        .set_title(pick(["导入 electerm", "匯入 electerm", "Import electerm"]))
        .add_filter("electerm", &["json", "nedb"]);
    let Some(path) = choose(dlg, false).await else {
        return Ok(None);
    };
    s.conns.import_electerm(&path).map(Some)
}

/// 读注册表要启动 reg 命令，放到阻塞线程里。
async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> ApiResult<T> + Send + 'static,
) -> ApiResult<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| error::SERVICE_ERROR.cause(e))?
}

async fn choose_folder(dlg: FileDialogBuilder<Wry>) -> Option<PathBuf> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    dlg.pick_folder(move |p| {
        let _ = tx.send(p);
    });
    rx.await.ok().flatten().and_then(|p| p.into_path().ok())
}

pub(super) async fn choose(dlg: FileDialogBuilder<Wry>, save: bool) -> Option<PathBuf> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let done = move |p| {
        let _ = tx.send(p);
    };
    if save {
        dlg.save_file(done);
    } else {
        dlg.pick_file(done);
    }
    rx.await.ok().flatten().and_then(|p| p.into_path().ok())
}
