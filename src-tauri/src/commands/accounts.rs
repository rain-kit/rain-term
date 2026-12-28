use tauri::State;

use crate::app::AppState;
use crate::error::ApiResult;
use crate::model::{AccountView, ConnKind, SaveAccountReq};
use crate::service::conn::ConnService;
use crate::service::tunnel::TunnelService;

type S<'a> = State<'a, AppState>;

#[tauri::command]
pub async fn account_list(s: S<'_>) -> ApiResult<Vec<AccountView>> {
    s.accounts.views()
}

/// 正在使用它的连接用不了修改后的用户时拒绝保存。
#[tauri::command]
pub async fn account_save(s: S<'_>, req: SaveAccountReq) -> ApiResult<AccountView> {
    save_and_restart(&s.conns, &s.tunnels, req).await
}

pub(crate) async fn save_and_restart(
    conns: &ConnService,
    tunnels: &TunnelService,
    req: SaveAccountReq,
) -> ApiResult<AccountView> {
    if req.account.id.is_empty() {
        return conns.save_account(req);
    }
    let before: Vec<_> = conns
        .list()?
        .into_iter()
        .map(|v| v.conn)
        .filter(|c| c.kind() == ConnKind::Ssh && c.account_ref() == Some(req.account.id.as_str()))
        .map(|c| (conns.dial_params(&c.id), c.id))
        .collect();
    let saved = conns.save_account(req)?;
    let changed = before
        .into_iter()
        .filter_map(|(params, id)| (params != conns.dial_params(&id)).then_some(id))
        .collect();
    tunnels.restart_by_conns(&changed).await;
    Ok(saved)
}

/// 还有连接在用时拒绝删除。
#[tauri::command]
pub async fn account_delete(s: S<'_>, id: String) -> ApiResult<()> {
    s.conns.delete_account(&id)
}
