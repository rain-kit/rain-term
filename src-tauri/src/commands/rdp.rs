use std::path::PathBuf;

use tauri::ipc::{Channel, InvokeResponseBody, Response};
use tauri::{AppHandle, State};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_opener::OpenerExt;

use crate::app::AppState;
use crate::core::rdp::input::InputEvent;
use crate::core::rdp::transfer::TransferStatus;
use crate::error::{self, ApiResult};
use crate::i18n::pick;
use crate::service::rdp::{RdpEvent, RdpSink, UploadStarted};

type S<'a> = State<'a, AppState>;

/// 打开远程桌面，返回会话 ID。鼠标指针以二进制消息（前端收到 ArrayBuffer）推到 on_event，
/// 剪贴板和结束通知是 JSON；用户主动关闭时不推结束通知。画面由前端调用 rdp_frame 取。
#[tauri::command]
pub async fn rdp_open(
    s: S<'_>,
    conn_id: String,
    width: u32,
    height: u32,
    scale: u32,
    on_event: Channel<InvokeResponseBody>,
) -> ApiResult<String> {
    let sink: RdpSink = Box::new(move |ev| {
        let body = match ev {
            RdpEvent::Data(data) => InvokeResponseBody::Raw(data),
            RdpEvent::Notice(n) => {
                InvokeResponseBody::Json(serde_json::to_string(&n).unwrap_or_default())
            }
        };
        let _ = on_event.send(body);
    });
    s.rdp.open(&conn_id, width, height, scale, sink).await
}

#[tauri::command]
pub async fn rdp_input(s: S<'_>, id: String, events: Vec<InputEvent>) -> ApiResult<()> {
    s.rdp.input(&id, events)
}

#[tauri::command]
pub async fn rdp_ctrl_alt_del(s: S<'_>, id: String) -> ApiResult<()> {
    s.rdp.ctrl_alt_del(&id)
}

/// 窗口失去焦点时松开所有按键。
#[tauri::command]
pub async fn rdp_release_all(s: S<'_>, id: String) -> ApiResult<()> {
    s.rdp.release_all(&id)
}

#[tauri::command]
pub async fn rdp_resize(
    s: S<'_>,
    id: String,
    width: u32,
    height: u32,
    scale: u32,
) -> ApiResult<()> {
    s.rdp.resize(&id, width, height, scale)
}

/// 本机剪贴板的文本，远程粘贴时使用；远程接受后才返回。
#[tauri::command]
pub async fn rdp_clipboard(s: S<'_>, id: String, text: String) -> ApiResult<()> {
    s.rdp.clipboard(&id, text).await
}

/// 等下一条画面，以二进制返回（前端收到 ArrayBuffer）；会话结束时返回空数据。
/// 大块数据走 Channel 要先 eval 再 fetch，直接作为命令返回值只需一次往返。
#[tauri::command]
pub async fn rdp_frame(s: S<'_>, id: String) -> ApiResult<Response> {
    Ok(Response::new(s.rdp.frame(&id).await?.unwrap_or_default()))
}

#[tauri::command]
pub async fn rdp_close(s: S<'_>, id: String) -> ApiResult<()> {
    s.rdp.close(&id);
    Ok(())
}

/// 把本机文件和文件夹放到远程剪贴板，在远程粘贴时开始传，进度通过 rdp_open 的通知推送。
#[tauri::command]
pub async fn rdp_upload(s: S<'_>, id: String, paths: Vec<String>) -> ApiResult<UploadStarted> {
    let paths = paths.into_iter().map(PathBuf::from).collect();
    s.rdp.upload(&id, paths).await
}

/// 把远程复制的文件下载到本机文件夹，同名文件会被覆盖。
#[tauri::command]
pub async fn rdp_download(s: S<'_>, id: String, dir: String) -> ApiResult<TransferStatus> {
    s.rdp.download(&id, PathBuf::from(dir)).await
}

#[tauri::command]
pub async fn rdp_cancel_transfer(s: S<'_>, id: String, transfer: u32) -> ApiResult<()> {
    s.rdp.cancel_transfer(&id, transfer)
}

/// 设置连接共享给远程的本机文件夹，空字符串表示不共享；重新连接后生效。
#[tauri::command]
pub async fn rdp_set_share_dir(s: S<'_>, conn_id: String, dir: String) -> ApiResult<()> {
    s.rdp.set_share_dir(&conn_id, &dir)
}

async fn pick_folder(app: &AppHandle, title: &str, default_dir: Option<String>) -> String {
    let mut dlg = app.dialog().file().set_title(title);
    if let Some(dir) = default_dir.filter(|d| !d.is_empty()) {
        dlg = dlg.set_directory(dir);
    }
    let (tx, rx) = tokio::sync::oneshot::channel();
    dlg.pick_folder(move |p| {
        let _ = tx.send(p);
    });
    rx.await
        .ok()
        .flatten()
        .and_then(|p| p.into_path().ok())
        .map(|p| p.display().to_string())
        .unwrap_or_default()
}

/// 选择共享给远程桌面的文件夹；取消时返回空字符串。
#[tauri::command]
pub async fn rdp_pick_share_dir(app: AppHandle, default_dir: Option<String>) -> ApiResult<String> {
    let title = pick([
        "选择共享给远程桌面的文件夹",
        "選擇共用給遠端桌面的資料夾",
        "Choose a folder to share with the remote desktop",
    ]);
    Ok(pick_folder(&app, title, default_dir).await)
}

/// 选择要上传的文件夹；取消时返回空字符串。
#[tauri::command]
pub async fn rdp_pick_upload_dir(app: AppHandle) -> ApiResult<String> {
    let title = pick([
        "选择要上传的文件夹",
        "選擇要上傳的資料夾",
        "Choose a folder to upload",
    ]);
    Ok(pick_folder(&app, title, None).await)
}

/// 用系统文件管理器打开本机文件夹（共享文件夹、下载到的文件夹）。
#[tauri::command]
pub async fn rdp_open_dir(app: AppHandle, dir: String) -> ApiResult<()> {
    if !std::path::Path::new(&dir).is_dir() {
        return Err(error::PARAM_INVALID.err());
    }
    app.opener()
        .open_path(dir, None::<&str>)
        .map_err(|e| error::OPEN_DIR_FAILED.cause(e))
}
