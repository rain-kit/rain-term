use std::fmt;

use serde::Serialize;

use crate::i18n::Msg;

/// 返回给前端的错误，序列化为 `{ code, i18n, params }`：code 区分错误类型，i18n 和 params 由前端翻译成文案。
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ApiError {
    pub code: u32,
    #[serde(flatten)]
    pub msg: Msg,
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "错误码:{},消息:{},i18n:{}",
            self.code,
            self.msg.text(),
            self.msg.i18n
        )
    }
}

impl std::error::Error for ApiError {}

pub type ApiResult<T> = Result<T, ApiError>;

/// 错误码定义：码值、国际化 key、中文说明（只用于日志）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Code(pub u32, pub &'static str, pub &'static str);

impl Code {
    pub fn err(self) -> ApiError {
        ApiError {
            code: self.0,
            msg: Msg::new(self.1, self.2.to_string(), Vec::new()),
        }
    }

    /// 附带底层错误原文，前端显示为“错误码文案: 原文”。
    pub fn cause(self, cause: impl fmt::Display) -> ApiError {
        let mut e = self.err();
        e.msg = e.msg.with_cause(cause);
        e
    }

    /// 用更具体的消息代替错误码本身的文案。
    pub fn msg(self, msg: Msg) -> ApiError {
        ApiError { code: self.0, msg }
    }
}

impl From<Code> for ApiError {
    fn from(c: Code) -> Self {
        c.err()
    }
}

impl From<crate::core::ssh::SshError> for ApiError {
    fn from(e: crate::core::ssh::SshError) -> Self {
        SSH_CONNECT_FAILED.msg(e.msg())
    }
}

impl From<crate::core::rdp::RdpError> for ApiError {
    fn from(e: crate::core::rdp::RdpError) -> Self {
        RDP_CONNECT_FAILED.msg(e.msg())
    }
}

// -------------------- 系统 -------------------- //
pub const SERVICE_ERROR: Code = Code(1, "err.service", "系统异常");
pub const PARAM_INVALID: Code = Code(2, "err.paramInvalid", "请求参数错误");
pub const OPEN_URL_FAILED: Code = Code(4, "err.openUrlFailed", "打开链接失败");
pub const SECRET_STORE_FAILED: Code = Code(5, "err.secretStoreFailed", "保存密码失败");
pub const SECRET_READ_FAILED: Code = Code(6, "err.secretReadFailed", "读取已保存的密码失败");
pub const OPEN_DIR_FAILED: Code = Code(7, "err.openDirFailed", "打开文件夹失败");
// -------------------- 连接 100000 -------------------- //
pub const CONN_NOT_FOUND: Code = Code(100001, "err.connNotFound", "连接不存在");
pub const CONN_INVALID: Code = Code(100002, "err.connInvalid", "连接配置无效");
pub const CONN_FILE_INVALID: Code =
    Code(100003, "err.connFileInvalid", "connections.json 格式错误");
pub const CONN_FILE_IO: Code = Code(100004, "err.connFileIo", "读写 connections.json 失败");
pub const CONN_IN_USE: Code = Code(100005, "err.connInUse", "连接正被其他连接使用");
pub const IMPORT_FAILED: Code = Code(100008, "err.importFailed", "导入失败");
pub const EXPORT_FAILED: Code = Code(100009, "err.exportFailed", "导出失败");
pub const IMPORT_WRONG_PASSWORD: Code = Code(100010, "err.importWrongPassword", "导出密码不正确");

// -------------------- 设置 200000 -------------------- //
pub const SETTING_SAVE_FAILED: Code = Code(200001, "err.settingSaveFailed", "保存设置失败");
pub const AUTOSTART_FAILED: Code = Code(200002, "err.autostartFailed", "设置开机自启失败");
pub const UPDATE_CHECK_FAILED: Code = Code(200003, "err.updateCheckFailed", "检查更新失败");
pub const UPDATE_INSTALL_FAILED: Code = Code(200004, "err.updateInstallFailed", "更新失败");
pub const UPDATE_NOT_AVAILABLE: Code = Code(
    200005,
    "err.updateNotAvailable",
    "没有可直接安装的新版本，请前往下载页更新",
);
pub const UPDATE_JUMP_FAILED: Code =
    Code(200006, "err.updateJumpFailed", "经跳板机访问 GitHub 失败");
pub const PROXY_FAILED: Code = Code(200007, "err.proxyFailed", "代理不可用");
pub const UPDATE_PROXY_FAILED: Code =
    Code(200008, "err.updateProxyFailed", "经代理访问 GitHub 失败");

// -------------------- SSH 300000 -------------------- //
pub const SSH_CONNECT_FAILED: Code = Code(300001, "err.sshConnectFailed", "SSH 连接失败");
pub const HOST_KEY_EXPIRED: Code = Code(300002, "err.hostKeyExpired", "指纹确认请求已过期");
pub const SESSION_NOT_FOUND: Code = Code(300004, "err.sessionNotFound", "终端会话不存在或已关闭");
pub const SESSION_WRITE_FAILED: Code = Code(300005, "err.sessionWriteFailed", "发送到终端失败");
pub const MONITOR_NOT_CONNECTED: Code = Code(
    300006,
    "err.monitorNotConnected",
    "连接尚未建立，无法读取服务器状态",
);

// -------------------- SFTP 400000 -------------------- //
pub const SFTP_OPEN_FAILED: Code = Code(400001, "err.sftpOpenFailed", "打开 SFTP 失败");
pub const SFTP_NOT_FOUND: Code = Code(400002, "err.sftpNotFound", "SFTP 会话不存在或已关闭");
pub const SFTP_FAILED: Code = Code(400003, "err.sftpFailed", "SFTP 操作失败");
pub const SFTP_SUDO_PASSWORD_REQUIRED: Code =
    Code(400004, "err.sftpSudoPasswordRequired", "sudo 需要密码");
pub const SFTP_SUDO_WRONG_PASSWORD: Code =
    Code(400005, "err.sftpSudoWrongPassword", "sudo 密码错误");
pub const SFTP_FILE_CHANGED: Code = Code(400006, "err.sftpFileChanged", "文件已被修改");
pub const SFTP_SAVE_INTERRUPTED: Code = Code(
    400007,
    "err.sftpSaveInterrupted",
    "保存没有完成，服务器上的文件可能只写了一部分；修改还在，可以重新保存",
);

// -------------------- 工作区 500000 -------------------- //
pub const WORKSPACE_SAVE_FAILED: Code =
    Code(500001, "err.workspaceSaveFailed", "保存打开的标签失败");
pub const WORKSPACE_LOAD_FAILED: Code =
    Code(500002, "err.workspaceLoadFailed", "读取打开的标签失败");

// -------------------- 密钥 700000 -------------------- //
pub const KEY_NOT_FOUND: Code = Code(700001, "err.keyNotFound", "密钥不存在，可能已被删除");
pub const KEY_INVALID: Code = Code(700002, "err.keyInvalid", "密钥无效");
pub const KEY_EXISTS: Code = Code(700003, "err.keyExists", "这个密钥已经导入过");
pub const KEY_IN_USE: Code = Code(700004, "err.keyInUse", "密钥正被连接使用");
pub const KEY_FILE_IO: Code = Code(700005, "err.keyFileIo", "读写 keys.json 失败");
// -------------------- 登录用户 800000 -------------------- //
pub const ACCOUNT_NOT_FOUND: Code = Code(800001, "err.accountNotFound", "用户不存在，可能已被删除");
pub const ACCOUNT_INVALID: Code = Code(800002, "err.accountInvalid", "用户配置无效");
pub const ACCOUNT_IN_USE: Code = Code(800003, "err.accountInUse", "用户正被连接使用");
pub const ACCOUNT_FILE_IO: Code = Code(800004, "err.accountFileIo", "读写 accounts.json 失败");

// -------------------- 隧道 900000 -------------------- //
pub const TUNNEL_NOT_FOUND: Code = Code(900001, "err.tunnelNotFound", "隧道不存在，可能已被删除");
pub const TUNNEL_INVALID: Code = Code(900002, "err.tunnelInvalid", "隧道配置无效");
pub const TUNNEL_START_FAILED: Code = Code(900003, "err.tunnelStartFailed", "启动隧道失败");
pub const TUNNEL_FILE_INVALID: Code =
    Code(900004, "err.tunnelFileInvalid", "tunnels.json 格式错误");
pub const TUNNEL_FILE_IO: Code = Code(900005, "err.tunnelFileIo", "读写 tunnels.json 失败");
pub const TUNNEL_CONN_NOT_FOUND: Code = Code(900006, "err.tunnelConnNotFound", "这个连接已经关闭");
pub const TUNNEL_NOT_CONNECTED: Code =
    Code(900007, "err.tunnelNotConnected", "隧道还没有连接，无法测速");

// -------------------- 远程桌面 600000 -------------------- //
pub const RDP_CONNECT_FAILED: Code = Code(600001, "err.rdpConnectFailed", "远程桌面连接失败");
pub const RDP_NOT_FOUND: Code = Code(600002, "err.rdpNotFound", "远程桌面会话不存在或已关闭");
pub const RDP_TRANSFER_FAILED: Code = Code(600003, "err.rdpTransferFailed", "远程桌面文件传输失败");
pub const RDP_SHARE_FAILED: Code = Code(600004, "err.rdpShareFailed", "设置共享文件夹失败");

// -------------------- Docker 1000000 -------------------- //
pub const DOCKER_NOT_CONNECTED: Code = Code(
    1000001,
    "err.dockerNotConnected",
    "连接尚未建立，无法读取容器",
);
pub const DOCKER_FAILED: Code = Code(1000002, "err.dockerFailed", "读取容器失败");
pub const DOCKER_BAD_NAME: Code = Code(1000003, "err.dockerBadName", "容器名称无效");
pub const DOCKER_RECREATE_INVALID: Code =
    Code(1000004, "err.dockerRecreateInvalid", "更换镜像的参数无效");
pub const DOCKER_RECREATE_CHANGED: Code = Code(
    1000005,
    "err.dockerRecreateChanged",
    "容器在打开弹窗后被修改过，请重新打开“更换镜像”",
);
pub const DOCKER_RECREATE_BUSY: Code =
    Code(1000006, "err.dockerRecreateBusy", "这个容器正在更换镜像");
pub const DOCKER_RECREATE_UNSUPPORTED: Code = Code(
    1000007,
    "err.dockerRecreateUnsupported",
    "这个容器不支持更换镜像",
);
pub const DOCKER_IMAGE_INVALID: Code = Code(1000008, "err.dockerImageInvalid", "镜像名称无效");
pub const DOCKER_PULL_BUSY: Code = Code(1000009, "err.dockerPullBusy", "这个镜像正在拉取");
pub const DOCKER_PUSH_BUSY: Code = Code(1000010, "err.dockerPushBusy", "这个镜像正在推送");
pub const DOCKER_ACTION_FAILED: Code = Code(1000011, "err.dockerActionFailed", "操作容器失败");
pub const DOCKER_COMPOSE_ACTION_FAILED: Code = Code(
    1000012,
    "err.dockerComposeActionFailed",
    "操作 Compose 项目失败",
);
