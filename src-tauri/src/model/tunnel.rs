//! SSH 隧道：本地（-L）、远程（-R）、动态（-D）端口转发。隧道不自带服务器信息，经由一个 SSH 连接建立。

use std::collections::HashMap;

use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};

use crate::i18n::Msg;
use crate::util::{is_loopback, join_host_port};

pub const DEFAULT_LISTEN_HOST: &str = "127.0.0.1";
pub const DEFAULT_KEEPALIVE: i32 = 15;
pub const DEFAULT_IDLE_TIMEOUT: i32 = 300;
pub const DEFAULT_MAX_CONNS: i32 = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum TunnelType {
    /// 本地端口转发（ssh -L）：本机监听端口，经 SSH 服务器连接目标。
    Local,
    /// 远程端口转发（ssh -R）：SSH 服务器监听端口，经本机连接目标。
    Remote,
    /// 动态端口转发（ssh -D）：本机开 SOCKS5/HTTP 代理，经 SSH 服务器访问任意目标。
    #[default]
    Dynamic,
}

impl TunnelType {
    pub fn as_str(self) -> &'static str {
        match self {
            TunnelType::Local => "local",
            TunnelType::Remote => "remote",
            TunnelType::Dynamic => "dynamic",
        }
    }
}

fn is_zero(v: &i32) -> bool {
    *v == 0
}

fn is_false(v: &bool) -> bool {
    !*v
}

/// 一条隧道的持久化定义，保存在 tunnels.json；代理密码由 secrets 加密存进 secrets.json。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct Tunnel {
    pub id: String,
    pub name: String,
    #[serde(rename = "type")]
    pub kind: TunnelType,
    /// 经由的 SSH 连接，登录用户、密钥、密码和跳板机都用这个连接的设置。
    pub conn_id: String,

    /// 本地、动态转发时是本机监听地址；远程转发时是 SSH 服务器上的监听地址。
    pub listen_host: String,
    pub listen_port: i32,
    /// 本地转发时由 SSH 服务器去连接；远程转发时由本机去连接；动态转发不用。
    #[serde(skip_serializing_if = "String::is_empty")]
    pub target_host: String,
    #[serde(skip_serializing_if = "is_zero")]
    pub target_port: i32,

    // 以下仅动态转发使用。
    #[serde(skip_serializing_if = "is_false")]
    pub enable_http: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub proxy_user: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub proxy_pass: String,

    pub auto_start: bool,
    pub auto_reconnect: bool,
    /// 只作用于最后一跳：断线重连要靠它及时发现掉线，跳板机按各自连接的设置。
    #[serde(skip_serializing_if = "is_zero")]
    pub keepalive_seconds: i32,
    #[serde(skip_serializing_if = "is_zero")]
    pub idle_timeout_seconds: i32,
    #[serde(skip_serializing_if = "is_zero")]
    pub max_conns: i32,

    pub created_at: Option<DateTime<Local>>,
    pub updated_at: Option<DateTime<Local>>,
}

fn valid_port(p: i32) -> bool {
    (1..=65535).contains(&p)
}

impl Tunnel {
    /// 去掉首尾空白并填充默认值，不覆盖已设置的字段；名称为空时由保存的地方补上。
    pub fn normalize(&mut self) {
        for s in [
            &mut self.name,
            &mut self.conn_id,
            &mut self.listen_host,
            &mut self.target_host,
        ] {
            let trimmed = s.trim();
            if trimmed.len() != s.len() {
                *s = trimmed.to_string();
            }
        }
        if self.listen_host.is_empty() {
            self.listen_host = DEFAULT_LISTEN_HOST.to_string();
        }
        if self.keepalive_seconds == 0 {
            self.keepalive_seconds = DEFAULT_KEEPALIVE;
        }
        if self.idle_timeout_seconds == 0 {
            self.idle_timeout_seconds = DEFAULT_IDLE_TIMEOUT;
        }
        if self.max_conns == 0 {
            self.max_conns = DEFAULT_MAX_CONNS;
        }
        if self.kind != TunnelType::Dynamic {
            self.enable_http = false;
            self.proxy_user.clear();
            self.proxy_pass.clear();
        } else {
            self.target_host.clear();
            self.target_port = 0;
        }
    }

    /// 校验隧道自身的字段；连接是否存在、是不是 SSH 由调用方检查。
    pub fn validate(&self) -> Result<(), Msg> {
        if self.conn_id.is_empty() {
            return Err(msg!("err.tunnel.connRequired", "请选择 SSH 连接"));
        }
        // 端口 0 表示由系统分配，只允许本机监听时使用。
        if !(0..=65535).contains(&self.listen_port)
            || (self.kind == TunnelType::Remote && self.listen_port == 0)
        {
            return Err(msg!(
                "err.tunnel.listenPortInvalid",
                "监听端口无效: {port}",
                port = self.listen_port
            ));
        }
        if self.kind == TunnelType::Dynamic {
            if self.proxy_user.is_empty() != self.proxy_pass.is_empty() {
                return Err(msg!(
                    "err.tunnel.proxyAuthPair",
                    "代理用户名和密码必须同时填写"
                ));
            }
            if !is_loopback(&self.listen_host) && self.proxy_user.is_empty() {
                return Err(msg!(
                    "err.tunnel.proxyAuthRequired",
                    "代理监听在 {host}，不是本机地址，必须设置代理用户名和密码",
                    host = self.listen_host
                ));
            }
        } else {
            if self.target_host.is_empty() {
                return Err(msg!("err.tunnel.targetHostRequired", "目标地址不能为空"));
            }
            if !valid_port(self.target_port) {
                return Err(msg!(
                    "err.tunnel.targetPortInvalid",
                    "目标端口无效: {port}",
                    port = self.target_port
                ));
            }
        }
        Ok(())
    }

    pub fn listen_addr(&self) -> String {
        join_host_port(&self.listen_host, self.listen_port)
    }

    pub fn target_addr(&self) -> String {
        join_host_port(&self.target_host, self.target_port)
    }

    pub fn clear_secrets(&mut self) {
        self.proxy_pass.clear();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TunnelState {
    Stopped,
    Connecting,
    Connected,
    Reconnecting,
    Failed,
}

impl TunnelState {
    /// 托盘菜单里显示的状态。
    pub fn label(self) -> &'static str {
        crate::i18n::pick(match self {
            TunnelState::Stopped => ["未启动", "未啟動", "Stopped"],
            TunnelState::Connecting => ["连接中", "連線中", "Connecting"],
            TunnelState::Connected => ["已连接", "已連線", "Connected"],
            TunnelState::Reconnecting => ["重连中", "重新連線中", "Reconnecting"],
            TunnelState::Failed => ["失败", "失敗", "Failed"],
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TunnelStatus {
    pub tunnel_id: String,
    pub state: TunnelState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<Msg>,
    pub since: DateTime<Local>,
    pub attempt: u32,
    pub listen_addr: String,
}

impl TunnelStatus {
    pub fn stopped(t: &Tunnel) -> Self {
        TunnelStatus {
            tunnel_id: t.id.clone(),
            state: TunnelState::Stopped,
            error: None,
            since: Local::now(),
            attempt: 0,
            listen_addr: t.listen_addr(),
        }
    }
}

/// 返回给前端的隧道：不包含代理密码，只告诉前端是否已保存。连接名称由前端按 connId 查。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TunnelView {
    #[serde(flatten)]
    pub tunnel: Tunnel,
    pub has_proxy_pass: bool,
    pub status: TunnelStatus,
    pub bytes_up: u64,
    pub bytes_down: u64,
    pub active_conns: usize,
}

/// 新建或修改隧道。编辑已有隧道时，代理密码留空表示保持原值。
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct SaveTunnelReq {
    #[serde(flatten)]
    pub tunnel: Tunnel,
    pub clear_proxy_pass: bool,
}

/// 每秒推送一次，速率单位为字节/秒。
#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Traffic {
    pub time: Option<DateTime<Local>>,
    pub up: u64,
    pub down: u64,
    /// 运行中隧道本次运行以来的上传、下载之和。
    pub total_up: u64,
    pub total_down: u64,
    pub active: usize,
    pub tunnels: HashMap<String, TunnelTraffic>,
}

#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct TunnelTraffic {
    pub up: u64,
    pub down: u64,
    /// 本次运行以来的上传、下载。
    pub total_up: u64,
    pub total_down: u64,
    pub active: usize,
}

/// 隧道窗口“连接”页的一行。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActiveConnView {
    pub id: String,
    pub tunnel_id: String,
    pub tunnel_name: String,
    pub conn_id: u64,
    pub proto: String,
    pub client: String,
    pub target: String,
    pub start: DateTime<Local>,
    pub bytes_up: u64,
    pub bytes_down: u64,
}

/// 测速的进度，依次测延迟、上传、下载；速率单位为字节/秒，done 为 true 时是最终结果。
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum SpeedEvent {
    /// 往返延迟，毫秒。
    Latency {
        ms: f64,
    },
    Upload {
        rate: u64,
        done: bool,
    },
    Download {
        rate: u64,
        done: bool,
    },
    /// 测速失败，一定是最后一条；取消时不推送。
    Failed {
        error: Msg,
    },
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub fn tunnel(kind: TunnelType, conn_id: &str) -> Tunnel {
        let mut t = Tunnel {
            name: "t".into(),
            kind,
            conn_id: conn_id.into(),
            listen_port: 1080,
            target_host: "127.0.0.1".into(),
            target_port: 80,
            ..Default::default()
        };
        t.normalize();
        t
    }

    #[test]
    fn normalize_defaults() {
        let t = tunnel(TunnelType::Local, "c");
        assert_eq!(t.listen_host, "127.0.0.1");
        assert_eq!(t.keepalive_seconds, DEFAULT_KEEPALIVE);
        assert_eq!(t.max_conns, DEFAULT_MAX_CONNS);
        assert!(t.validate().is_ok());
        let d = tunnel(TunnelType::Dynamic, "c");
        assert_eq!(
            (d.target_host.as_str(), d.target_port),
            ("", 0),
            "动态转发不用目标地址"
        );
    }

    #[test]
    fn validate_rules() {
        let t = tunnel(TunnelType::Local, "");
        assert_eq!(t.validate().unwrap_err().i18n, "err.tunnel.connRequired");

        let mut t = tunnel(TunnelType::Remote, "c");
        t.listen_port = 0;
        assert!(t.validate().is_err(), "远程转发不允许端口 0");

        let mut t = tunnel(TunnelType::Dynamic, "c");
        t.listen_host = "0.0.0.0".into();
        assert_eq!(
            t.validate().unwrap_err().i18n,
            "err.tunnel.proxyAuthRequired"
        );
        t.proxy_user = "u".into();
        assert!(t.validate().is_err(), "用户名密码要同时填写");
        t.proxy_pass = "p".into();
        assert!(t.validate().is_ok());

        let mut t = tunnel(TunnelType::Local, "c");
        t.target_port = 0;
        assert_eq!(
            t.validate().unwrap_err().i18n,
            "err.tunnel.targetPortInvalid"
        );
    }

    #[test]
    fn json_round_trip_without_secrets() {
        let mut t = tunnel(TunnelType::Dynamic, "c1");
        t.proxy_user = "u".into();
        t.proxy_pass = "secret".into();
        t.clear_secrets();
        let s = serde_json::to_string(&t).unwrap();
        assert!(!s.contains("secret"));
        assert!(s.contains("\"type\":\"dynamic\""));
        assert!(s.contains("\"connId\":\"c1\""));
        let back: Tunnel = serde_json::from_str(&s).unwrap();
        assert_eq!(back, t);
    }
}
