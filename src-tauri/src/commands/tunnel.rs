use std::collections::HashMap;

use tauri::ipc::Channel;
use tauri::{AppHandle, State};
use tauri_plugin_opener::OpenerExt;

use crate::app::AppState;
use crate::error::{self, ApiResult};
use crate::i18n::Msg;
use crate::logging::{self, LogEntry};
use crate::model::tunnel::{ActiveConnView, SaveTunnelReq, SpeedEvent, Traffic, TunnelView};
use crate::service::traffic::{TrafficPoint, UsageView};
use crate::service::tunnel::SpeedSink;

type S<'a> = State<'a, AppState>;

#[tauri::command]
pub async fn tunnel_list(s: S<'_>) -> ApiResult<Vec<TunnelView>> {
    s.tunnels.list()
}

#[tauri::command]
pub async fn tunnel_get(s: S<'_>, id: String) -> ApiResult<TunnelView> {
    s.tunnels.get(&id)
}

#[tauri::command]
pub async fn tunnel_save(s: S<'_>, req: SaveTunnelReq) -> ApiResult<TunnelView> {
    s.tunnels.save(req).await
}

#[tauri::command]
pub async fn tunnel_duplicate(s: S<'_>, id: String) -> ApiResult<TunnelView> {
    s.tunnels.duplicate(&id).await
}

#[tauri::command]
pub async fn tunnel_delete(s: S<'_>, id: String) -> ApiResult<()> {
    s.tunnels.delete(&id).await?;
    s.traffic.remove(&id);
    Ok(())
}

#[tauri::command]
pub async fn tunnel_reorder(s: S<'_>, ids: Vec<String>) -> ApiResult<()> {
    s.tunnels.reorder(&ids)
}

#[tauri::command]
pub async fn tunnel_start(s: S<'_>, id: String) -> ApiResult<()> {
    s.tunnels.start(&id).await
}

#[tauri::command]
pub async fn tunnel_stop(s: S<'_>, id: String) -> ApiResult<()> {
    s.tunnels.stop(&id).await;
    Ok(())
}

/// 返回启动失败的隧道名和原因。
#[tauri::command]
pub async fn tunnel_start_all(s: S<'_>) -> ApiResult<HashMap<String, Msg>> {
    Ok(s.tunnels.start_all().await)
}

#[tauri::command]
pub async fn tunnel_stop_all(s: S<'_>) -> ApiResult<()> {
    s.tunnels.stop_all().await;
    Ok(())
}

#[tauri::command]
pub async fn tunnel_conn_list(s: S<'_>) -> ApiResult<Vec<ActiveConnView>> {
    Ok(s.tunnels.connections())
}

#[tauri::command]
pub async fn tunnel_conn_close(s: S<'_>, tunnel_id: String, conn_id: u64) -> ApiResult<()> {
    s.tunnels.close_connection(&tunnel_id, conn_id)
}

#[tauri::command]
pub async fn tunnel_conn_close_all(s: S<'_>) -> ApiResult<usize> {
    Ok(s.tunnels.close_all_connections())
}

/// 测量本机经隧道的 SSH 连接到服务器的延迟和速度，返回测速 ID；进度和结果推到 on_event。
#[tauri::command]
pub async fn tunnel_speed_start(
    s: S<'_>,
    id: String,
    on_event: Channel<SpeedEvent>,
) -> ApiResult<String> {
    let sink: SpeedSink = Box::new(move |ev| {
        let _ = on_event.send(ev);
    });
    s.tunnels.speed_start(&id, sink)
}

#[tauri::command]
pub async fn tunnel_speed_cancel(s: S<'_>, test_id: String) -> ApiResult<()> {
    s.tunnels.speed_cancel(&test_id);
    Ok(())
}

#[tauri::command]
pub async fn tunnel_traffic_current(s: S<'_>) -> ApiResult<Traffic> {
    Ok(s.traffic.current())
}

#[tauri::command]
pub async fn tunnel_traffic_history(s: S<'_>) -> ApiResult<Vec<TrafficPoint>> {
    Ok(s.traffic.history())
}

/// 各隧道的累计流量和最近 days 天（含今天）的每日流量。
#[tauri::command]
pub async fn tunnel_traffic_usage(s: S<'_>, days: u32) -> ApiResult<UsageView> {
    Ok(s.traffic.usage(days.clamp(1, 366) as u64))
}

#[tauri::command]
pub async fn log_list() -> ApiResult<Vec<LogEntry>> {
    Ok(logging::ring().list())
}

#[tauri::command]
pub async fn log_clear() -> ApiResult<()> {
    logging::ring().clear();
    Ok(())
}

#[tauri::command]
pub async fn open_log_dir(app: AppHandle, s: S<'_>) -> ApiResult<()> {
    let dir = s.log_dir();
    let _ = std::fs::create_dir_all(&dir);
    app.opener()
        .open_path(dir.display().to_string(), None::<&str>)
        .map_err(|e| error::OPEN_DIR_FAILED.cause(e))
}
