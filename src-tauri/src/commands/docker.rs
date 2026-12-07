use tauri::State;
use tauri::ipc::Channel;

use crate::app::AppState;
use crate::error::ApiResult;
use crate::service::docker::{Container, DockerStatus, LogEvent, LogSink};

type S<'a> = State<'a, AppState>;

/// 在连接已建立的 SSH 连接上检测能不能用 Docker。
#[tauri::command]
pub async fn docker_detect(s: S<'_>, conn_id: String) -> ApiResult<DockerStatus> {
    s.docker.detect(&conn_id).await
}

/// 列出全部容器；stats 为 true 时带上 CPU 和内存占用。sudo 取检测结果。
#[tauri::command]
pub async fn docker_list(
    s: S<'_>,
    conn_id: String,
    sudo: bool,
    stats: bool,
) -> ApiResult<Vec<Container>> {
    s.docker.list(&conn_id, sudo, stats).await
}

/// 显示容器最近 tail 行日志并跟随新输出，返回日志会话 ID；日志推到 on_event。
#[tauri::command]
pub async fn docker_logs_open(
    s: S<'_>,
    conn_id: String,
    container: String,
    tail: u32,
    sudo: bool,
    on_event: Channel<LogEvent>,
) -> ApiResult<String> {
    let sink: LogSink = Box::new(move |ev| {
        let _ = on_event.send(ev);
    });
    s.docker.logs_open(&conn_id, &container, tail, sudo, sink)
}

#[tauri::command]
pub async fn docker_logs_close(s: S<'_>, id: String) -> ApiResult<()> {
    s.docker.logs_close(&id);
    Ok(())
}
