use tauri::{AppHandle, State};

use crate::app::AppState;
use crate::error::{self, ApiResult};
use crate::service::workspace::{Workspace, WorkspaceTab};
use crate::{tray, window};

type S<'a> = State<'a, AppState>;

#[tauri::command]
pub async fn workspace_get(s: S<'_>) -> ApiResult<Workspace> {
    s.workspace.get()
}

#[tauri::command]
pub fn workspace_take_open_requests(s: S<'_>) -> Vec<String> {
    s.workspace.take_opens()
}

#[tauri::command]
pub fn workspace_close_ready() {
    window::close_ready();
}

#[tauri::command]
pub fn workspace_show(app: AppHandle) {
    window::show_main(&app);
}

#[tauri::command]
pub async fn workspace_finish_close(app: AppHandle, action: window::CloseAction) -> ApiResult<()> {
    window::finish_close(&app, action).map_err(|e| error::SERVICE_ERROR.cause(e))
}

#[tauri::command]
pub async fn workspace_save_tabs(
    s: S<'_>,
    tabs: Vec<WorkspaceTab>,
    active: Option<usize>,
) -> ApiResult<()> {
    s.workspace.save_tabs(tabs, active)
}

#[tauri::command]
pub async fn workspace_touch(app: AppHandle, s: S<'_>, conn_id: String) -> ApiResult<()> {
    s.workspace.touch(&conn_id)?;
    tray::refresh(&app);
    Ok(())
}
