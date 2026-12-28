use tauri::ipc::Channel;
use tauri::{AppHandle, State};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogResult};

use crate::app::AppState;
use crate::core::ssh::archive::{Format, Tools};
use crate::error::ApiResult;
use crate::i18n::pick;
use crate::service::sftp::{
    AutoSizeEnd, DirSize, Listing, OpenOptions, Opened, Preview, SaveRetry, Saved, SftpEvent,
    SftpSink, SizedDir, Transfer,
};
use crate::service::sftp_log::{FileLogEvent, FileLogSink};

type S<'a> = State<'a, AppState>;

/// 打开 SFTP 面板。传输进度和断开通知推到 on_event。
#[tauri::command]
pub async fn sftp_open(
    s: S<'_>,
    conn_id: String,
    opts: Option<OpenOptions>,
    on_event: Channel<SftpEvent>,
) -> ApiResult<Opened> {
    let sink: SftpSink = Box::new(move |ev| {
        let _ = on_event.send(ev);
    });
    let global_sudo = s.config.lock().unwrap().tools.sftp.sudo;
    s.sftp
        .open(&conn_id, opts.unwrap_or_default(), global_sudo, sink)
        .await
}

#[tauri::command]
pub async fn sftp_list(s: S<'_>, id: String, path: String) -> ApiResult<Listing> {
    s.sftp.list(&id, &path).await
}

#[tauri::command]
pub async fn sftp_mkdir(s: S<'_>, id: String, path: String) -> ApiResult<()> {
    s.sftp.mkdir(&id, &path).await
}

#[tauri::command]
pub async fn sftp_rename(s: S<'_>, id: String, from: String, to: String) -> ApiResult<()> {
    s.sftp.rename(&id, &from, &to).await
}

#[tauri::command]
pub async fn sftp_remove(s: S<'_>, id: String, paths: Vec<String>) -> ApiResult<()> {
    s.sftp.remove(&id, &paths).await
}

#[tauri::command]
pub async fn sftp_preview(s: S<'_>, id: String, path: String) -> ApiResult<Preview> {
    s.sftp.preview(&id, &path).await
}

/// 把编辑后的文本写回文件；size、mtime 是打开时预览给出的值，文件之后被改过时拒绝。
/// retry 总是带原文；上次保存中断时还带上尝试过的内容。
#[tauri::command]
pub async fn sftp_save(
    s: S<'_>,
    id: String,
    path: String,
    text: String,
    size: u64,
    mtime: Option<u32>,
    retry: SaveRetry,
) -> ApiResult<Saved> {
    s.sftp.save(&id, &path, &text, size, mtime, &retry).await
}

/// 计算目录大小；被取消时返回 null。
#[tauri::command]
pub async fn sftp_dir_size(s: S<'_>, id: String, path: String) -> ApiResult<Option<DirSize>> {
    s.sftp.dir_size(&id, &path).await
}

/// 取消面板上正在进行的目录大小计算，包括自动统计。
#[tauri::command]
pub async fn sftp_cancel_dir_size(s: S<'_>, id: String) -> ApiResult<()> {
    s.sftp.cancel_dir_size(&id)
}

/// 服务器能否用 du 自动统计子目录大小。
#[tauri::command]
pub async fn sftp_du_supported(s: S<'_>, id: String) -> ApiResult<bool> {
    s.sftp.du_supported(&id).await
}

/// 用 du 统计目录下各子目录的大小，每统计完一个推到 on_size。
#[tauri::command]
pub async fn sftp_auto_sizes(
    s: S<'_>,
    id: String,
    path: String,
    on_size: Channel<SizedDir>,
) -> ApiResult<AutoSizeEnd> {
    s.sftp
        .auto_sizes(&id, &path, |d| {
            let _ = on_size.send(d);
        })
        .await
}

#[tauri::command]
pub async fn sftp_upload(
    s: S<'_>,
    id: String,
    local_paths: Vec<String>,
    remote_dir: String,
    overwrite: Option<Vec<usize>>,
) -> ApiResult<Vec<Transfer>> {
    s.sftp.upload_confirmed(
        &id,
        &local_paths,
        &remote_dir,
        overwrite.as_deref().unwrap_or_default(),
    )
}

#[tauri::command]
pub async fn sftp_download(
    app: AppHandle,
    s: S<'_>,
    id: String,
    remote_paths: Vec<String>,
    local_dir: String,
) -> ApiResult<Vec<Transfer>> {
    if let [src] = remote_paths.as_slice()
        && let Some(conflict) = s.sftp.download_conflict(&id, src, &local_dir).await?
    {
        let path = conflict.path().display();
        let keep = pick(["保留两份", "保留兩份", "Keep both"]);
        let replace = pick(["覆盖", "覆寫", "Replace"]);
        let (tx, rx) = tokio::sync::oneshot::channel();
        app.dialog()
            .message(crate::tr!(
                "本地文件已存在：\n{path}\n\n是否保留两份？如果选择覆盖，将在下载完成后替换原文件。",
                "本機檔案已存在：\n{path}\n\n是否保留兩份？如果選擇覆寫，會在下載完成後取代原檔案。",
                "A local file already exists:\n{path}\n\nKeep both files? If you choose Replace, the original will be replaced only after the download finishes."
            ))
            .buttons(MessageDialogButtons::YesNoCancelCustom(
                keep.into(),
                replace.into(),
                pick(["取消", "取消", "Cancel"]).into(),
            ))
            .show_with_result(move |answer| {
                let _ = tx.send(answer);
            });
        match rx.await.unwrap_or_default() {
            MessageDialogResult::Custom(label) if label == replace => {
                return Ok(vec![s.sftp.download_replacing(conflict)?]);
            }
            MessageDialogResult::Custom(label) if label == keep => {}
            MessageDialogResult::Yes => {}
            _ => return Ok(vec![]),
        }
    }
    s.sftp.download(&id, &remote_paths, &local_dir)
}

/// 服务器上能用哪些格式压缩和解压；refresh 为 true 时重新检查，不用上次的结果。
#[tauri::command]
pub async fn sftp_archive_tools(s: S<'_>, id: String, refresh: Option<bool>) -> ApiResult<Tools> {
    s.sftp.archive_tools(&id, refresh.unwrap_or(false)).await
}

/// 在服务器上把同一目录下的 paths 压缩成 dest 目录下的 name（自动加上扩展名），结果推到打开面板时的 on_event。
#[tauri::command]
pub async fn sftp_compress(
    s: S<'_>,
    id: String,
    paths: Vec<String>,
    dest: String,
    name: String,
    format: Format,
) -> ApiResult<Transfer> {
    s.sftp.compress(&id, &paths, &dest, &name, format).await
}

/// 在服务器上把压缩包解压到 dest，结果推到打开面板时的 on_event。
#[tauri::command]
pub async fn sftp_extract(s: S<'_>, id: String, path: String, dest: String) -> ApiResult<Transfer> {
    s.sftp.extract(&id, &path, &dest).await
}

#[tauri::command]
pub async fn sftp_cancel(s: S<'_>, id: String, task_id: String) -> ApiResult<()> {
    s.sftp.cancel(&id, &task_id)
}

/// 用面板 id 的会话显示文件最近 tail 行并跟随新增的内容，返回日志 ID；日志推到 on_event。
#[tauri::command]
pub async fn sftp_log_open(
    s: S<'_>,
    id: String,
    path: String,
    tail: u32,
    on_event: Channel<FileLogEvent>,
) -> ApiResult<String> {
    let sink: FileLogSink = Box::new(move |ev| {
        let _ = on_event.send(ev);
    });
    s.sftp.log_open(&id, &path, tail, sink).await
}

#[tauri::command]
pub async fn sftp_log_close(s: S<'_>, log_id: String) -> ApiResult<()> {
    s.sftp.log_close(&log_id);
    Ok(())
}

#[tauri::command]
pub async fn sftp_close(s: S<'_>, id: String) -> ApiResult<()> {
    s.sftp.close(&id);
    Ok(())
}

/// 选择要上传的文件（可多选），取消时返回空数组。
#[tauri::command]
pub async fn pick_upload_files(app: AppHandle) -> ApiResult<Vec<String>> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog()
        .file()
        .set_title(pick([
            "选择要上传的文件",
            "選擇要上傳的檔案",
            "Choose files to upload",
        ]))
        .pick_files(move |p| {
            let _ = tx.send(p);
        });
    let paths = rx.await.ok().flatten().unwrap_or_default();
    Ok(paths
        .into_iter()
        .filter_map(|p| p.into_path().ok())
        .map(|p| p.display().to_string())
        .collect())
}

/// 选择下载到的目录，默认是系统的下载目录；取消时返回空字符串。
#[tauri::command]
pub async fn pick_download_dir(app: AppHandle, default_dir: Option<String>) -> ApiResult<String> {
    let mut dlg = app.dialog().file().set_title(pick([
        "选择下载到的文件夹",
        "選擇下載到的資料夾",
        "Choose download folder",
    ]));
    if let Some(dir) = default_dir
        .filter(|d| !d.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(dirs::download_dir)
    {
        dlg = dlg.set_directory(dir);
    }
    let (tx, rx) = tokio::sync::oneshot::channel();
    dlg.pick_folder(move |p| {
        let _ = tx.send(p);
    });
    Ok(rx
        .await
        .ok()
        .flatten()
        .and_then(|p| p.into_path().ok())
        .map(|p| p.display().to_string())
        .unwrap_or_default())
}
