/// 推送给前端的事件名，前端在 src/lib/api.ts 中订阅。
/// 连接列表变化（新增、修改、删除、排序、导入），前端收到后重新拉取列表。
pub const CONN_CHANGED: &str = "conn:changed";
/// 密钥管理的列表变化（导入、生成、改名、删除），前端收到后重新拉取密钥列表。
pub const KEYS_CHANGED: &str = "keys:changed";
/// 登录用户的列表变化（新建、修改、删除），前端收到后重新拉取用户列表。
pub const ACCOUNTS_CHANGED: &str = "accounts:changed";
/// 设置在设置页以外被修改（导入连接时带入了工具配置），前端收到后重新读取设置。
pub const SETTINGS_CHANGED: &str = "settings:changed";
/// 需要用户确认主机指纹，载荷为 HostKeyPrompt。
pub const HOST_KEY: &str = "hostkey:prompt";
/// 指纹确认请求已结束（已回答、超时或连接取消），载荷为 requestId，前端据此关闭弹窗。
pub const HOST_KEY_DONE: &str = "hostkey:done";
/// 点击了托盘菜单里的最近连接，载荷为连接 ID，前端打开终端标签。
pub const TRAY_OPEN: &str = "tray:open";
/// 点击了 macOS 菜单栏里的「密钥/用户」或「隧道」，载荷为菜单项 id。
pub const MENU_OPEN: &str = "menu:open";
/// 检查更新的结果，载荷为 UpdateInfo。
pub const UPDATE: &str = "update:status";
/// 下载更新的进度，载荷为 { downloaded, total }。
pub const UPDATE_PROGRESS: &str = "update:progress";
/// 点击了托盘菜单里的“发现新版本”，前端打开更新窗口。
pub const UPDATE_OPEN: &str = "update:open";
/// 隧道列表变化（新增、修改、删除、排序、导入），前端收到后重新拉取列表。
pub const TUNNEL_CHANGED: &str = "tunnel:changed";
/// 单条隧道的状态变化，载荷为 TunnelStatus。
pub const TUNNEL_STATUS: &str = "tunnel:status";
/// 每秒一次的隧道流量，载荷为 Traffic。
pub const TUNNEL_TRAFFIC: &str = "tunnel:traffic";
/// 新的一条程序日志，载荷为 LogEntry。
pub const LOG: &str = "log";

/// 业务层通过它通知界面，测试中可以替换成记录或空实现。
pub trait EventSink: Send + Sync {
    fn emit(&self, event: &str, payload: serde_json::Value);
    /// 显示主窗口（窗口已销毁时重新创建）。
    fn show_main_window(&self);
}

pub struct NoopSink;

impl EventSink for NoopSink {
    fn emit(&self, _event: &str, _payload: serde_json::Value) {}
    fn show_main_window(&self) {}
}
