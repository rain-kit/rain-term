use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::i18n::{LANGUAGES, Msg};
use crate::util::write_file_atomic;

pub const APP_NAME: &str = "Rain Term";
pub const DATA_DIR_NAME: &str = "rain-term";
/// 设置后用它作为数据目录（便携模式、测试用）。
pub const DATA_DIR_ENV: &str = "RAIN_TERM_DATA_DIR";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SystemConfig {
    /// 日志级别 debug/info/warn/error
    pub log_level: String,
}

impl Default for SystemConfig {
    fn default() -> Self {
        SystemConfig {
            log_level: "info".into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UiConfig {
    /// 主题 system/light/dark
    pub theme: String,
    /// 界面语言 system/zh-CN/zh-TW/en
    pub language: String,
}

impl Default for UiConfig {
    fn default() -> Self {
        UiConfig {
            theme: "system".into(),
            language: "system".into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TerminalConfig {
    /// 终端字体，为空时使用界面的等宽字体
    pub font_family: String,
    pub font_size: u32,
    /// 回滚保留的行数
    pub scrollback: u32,
    /// 配色方案，取值见 COLOR_SCHEMES；auto 表示跟随界面明暗
    pub color_scheme: String,
    /// 光标样式 block/bar/underline
    pub cursor_style: String,
}

impl Default for TerminalConfig {
    fn default() -> Self {
        TerminalConfig {
            font_family: String::new(),
            font_size: 14,
            scrollback: 10_000,
            color_scheme: "auto".into(),
            cursor_style: "block".into(),
        }
    }
}

/// 设置页“终端”“SFTP”分类里的开关，按分组存放；导出连接时一起导出。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct ToolsConfig {
    pub enhance: EnhanceConfig,
    pub sftp: SftpToolsConfig,
}

/// 设置页“终端”分类里的开关，默认全部关闭。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct EnhanceConfig {
    /// 在 vim 等全屏程序里单击时把光标移到点击的位置
    pub click_moves_cursor: bool,
}

/// “SFTP”分组。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SftpToolsConfig {
    /// 连接没有单独设置时，SFTP 是否用 sudo 以 root 身份打开
    pub sudo: bool,
    /// SFTP 跟随终端目录：打开终端时注入报告当前目录的命令
    pub follow_terminal: bool,
    /// 服务器有 GNU du 时，进入目录自动统计子目录大小；默认关闭
    pub auto_dir_size: bool,
    /// 预览窗口里可以修改完整读入的文本文件并保存回服务器；默认打开
    pub edit_files: bool,
    /// 右键“查看日志”适用的文件后缀，小写、带前导点；为空时不显示这一项
    pub log_suffixes: Vec<String>,
}

impl Default for SftpToolsConfig {
    fn default() -> Self {
        SftpToolsConfig {
            sudo: false,
            follow_terminal: false,
            auto_dir_size: false,
            edit_files: true,
            log_suffixes: vec![".log".into(), ".out".into()],
        }
    }
}

/// 日志文件后缀：以点开头，2 到 32 个字符，不含路径分隔符和空白。
fn valid_log_suffix(s: &str) -> bool {
    s.starts_with('.')
        && (2..=32).contains(&s.chars().count())
        && !s
            .chars()
            .any(|c| c == '/' || c == '\\' || c.is_whitespace())
}

/// 设置页“隧道”分类。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TunnelConfig {
    /// 复制代理环境变量命令时使用的语法 bash/fish/nushell，Windows 另有 powershell/cmd
    pub shell: String,
}

impl Default for TunnelConfig {
    fn default() -> Self {
        TunnelConfig {
            shell: if cfg!(windows) { "powershell" } else { "bash" }.into(),
        }
    }
}

/// 设置页“代理”分类：SSH / 远程桌面连接选了经代理时使用，配置后检查更新也经它访问。
/// 密码不写在这里，加密保存在 secrets.json。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProxyConfig {
    /// none/socks5/http，none 表示不使用代理；切回 none 时保留下面的内容，方便再次启用
    pub kind: String,
    pub host: String,
    pub port: u16,
    /// 为空表示不认证
    pub user: String,
}

impl Default for ProxyConfig {
    fn default() -> Self {
        ProxyConfig {
            kind: "none".into(),
            host: String::new(),
            port: 1080,
            user: String::new(),
        }
    }
}

impl ProxyConfig {
    pub fn enabled(&self) -> bool {
        self.kind != "none"
    }

    pub fn validate(&self) -> Result<(), Msg> {
        if !PROXY_KINDS.contains(&self.kind.as_str()) {
            return Err(msg!(
                "err.config.proxyKindInvalid",
                "代理类型无效: {value}",
                value = self.kind
            ));
        }
        if !self.enabled() {
            return Ok(());
        }
        if self.host.is_empty() || self.host.chars().any(char::is_whitespace) {
            return Err(msg!("err.config.proxyHostRequired", "请填写代理地址"));
        }
        if self.port == 0 {
            let port = self.port;
            return Err(msg!("err.conn.portInvalid", "端口无效：{port}", port));
        }
        if self.user.len() > MAX_PROXY_CREDENTIAL {
            return Err(msg!(
                "err.config.proxyUserTooLong",
                "代理用户名不能超过 {max} 个字节",
                max = MAX_PROXY_CREDENTIAL
            ));
        }
        Ok(())
    }
}

/// 启动和窗口行为。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AppSection {
    /// 关闭窗口时留在托盘（销毁界面以释放内存）
    pub close_to_tray: bool,
    /// 最小化方式 minimize/close：close 表示最小化时关闭主界面，程序留在托盘
    pub minimize_action: String,
    /// 启动时不显示主窗口
    pub silent_start: bool,
}

impl Default for AppSection {
    fn default() -> Self {
        AppSection {
            close_to_tray: false,
            minimize_action: "minimize".into(),
            silent_start: false,
        }
    }
}

/// config.yaml 的内容。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct AppConfig {
    pub system: SystemConfig,
    pub ui: UiConfig,
    pub terminal: TerminalConfig,
    pub tools: ToolsConfig,
    pub tunnel: TunnelConfig,
    pub app: AppSection,
    pub proxy: ProxyConfig,
}

pub const LOG_LEVELS: [&str; 4] = ["debug", "info", "warn", "error"];
pub const PROXY_KINDS: [&str; 3] = ["none", "socks5", "http"];
/// SOCKS5 的用户名和密码最长 255 字节（RFC 1929）。
pub const MAX_PROXY_CREDENTIAL: usize = 255;
#[cfg(windows)]
pub const SHELLS: &[&str] = &["powershell", "cmd", "bash", "fish", "nushell"];
#[cfg(not(windows))]
pub const SHELLS: &[&str] = &["bash", "fish", "nushell"];
pub const THEMES: [&str; 3] = ["system", "light", "dark"];
pub const MINIMIZE_ACTIONS: [&str; 2] = ["minimize", "close"];
/// 与前端 src/lib/terminalThemes.ts 对应。
pub const COLOR_SCHEMES: [&str; 6] = [
    "auto",
    "oneDark",
    "dracula",
    "nord",
    "solarizedDark",
    "solarizedLight",
];
pub const CURSOR_STYLES: [&str; 3] = ["block", "bar", "underline"];
pub const FONT_SIZES: RangeInclusive<u32> = 8..=32;
pub const SCROLLBACK: RangeInclusive<u32> = 100..=100_000;

fn check_range(name: &'static str, value: u32, range: RangeInclusive<u32>) -> Result<(), Msg> {
    if range.contains(&value) {
        return Ok(());
    }
    let (min, max) = (*range.start(), *range.end());
    Err(msg!(
        "err.config.outOfRange",
        "{name} 应在 {min} 到 {max} 之间：{value}",
        name,
        min,
        max,
        value
    ))
}

impl AppConfig {
    pub fn validate(&self) -> Result<(), Msg> {
        if !LOG_LEVELS.contains(&self.system.log_level.as_str()) {
            return Err(msg!(
                "err.config.logLevelInvalid",
                "日志级别无效: {value}",
                value = self.system.log_level
            ));
        }
        if !THEMES.contains(&self.ui.theme.as_str()) {
            return Err(msg!(
                "err.config.themeInvalid",
                "主题无效: {value}",
                value = self.ui.theme
            ));
        }
        if !LANGUAGES.contains(&self.ui.language.as_str()) {
            return Err(msg!(
                "err.config.languageInvalid",
                "语言无效: {value}",
                value = self.ui.language
            ));
        }
        if !MINIMIZE_ACTIONS.contains(&self.app.minimize_action.as_str()) {
            return Err(msg!(
                "err.config.minimizeActionInvalid",
                "最小化方式无效: {value}",
                value = self.app.minimize_action
            ));
        }
        if !COLOR_SCHEMES.contains(&self.terminal.color_scheme.as_str()) {
            return Err(msg!(
                "err.config.colorSchemeInvalid",
                "终端配色无效: {value}",
                value = self.terminal.color_scheme
            ));
        }
        if !CURSOR_STYLES.contains(&self.terminal.cursor_style.as_str()) {
            return Err(msg!(
                "err.config.cursorStyleInvalid",
                "光标样式无效: {value}",
                value = self.terminal.cursor_style
            ));
        }
        if !SHELLS.contains(&self.tunnel.shell.as_str()) {
            return Err(msg!(
                "err.config.shellInvalid",
                "终端类型无效: {value}",
                value = self.tunnel.shell
            ));
        }
        check_range("terminal.fontSize", self.terminal.font_size, FONT_SIZES)?;
        check_range("terminal.scrollback", self.terminal.scrollback, SCROLLBACK)?;
        if let Some(s) = self
            .tools
            .sftp
            .log_suffixes
            .iter()
            .find(|s| !valid_log_suffix(s))
        {
            return Err(msg!(
                "err.config.logSuffixInvalid",
                "日志文件后缀无效：{value}",
                value = s
            ));
        }
        self.proxy.validate()
    }

    /// 把无效的值恢复为默认值，用于读取手动改坏的配置文件。
    fn sanitize(&mut self) {
        let def = AppConfig::default();
        if !LOG_LEVELS.contains(&self.system.log_level.as_str()) {
            self.system.log_level = def.system.log_level;
        }
        if !THEMES.contains(&self.ui.theme.as_str()) {
            self.ui.theme = def.ui.theme;
        }
        if !LANGUAGES.contains(&self.ui.language.as_str()) {
            self.ui.language = def.ui.language;
        }
        if !MINIMIZE_ACTIONS.contains(&self.app.minimize_action.as_str()) {
            self.app.minimize_action = def.app.minimize_action;
        }
        if !COLOR_SCHEMES.contains(&self.terminal.color_scheme.as_str()) {
            self.terminal.color_scheme = def.terminal.color_scheme;
        }
        if !CURSOR_STYLES.contains(&self.terminal.cursor_style.as_str()) {
            self.terminal.cursor_style = def.terminal.cursor_style;
        }
        if !SHELLS.contains(&self.tunnel.shell.as_str()) {
            self.tunnel.shell = def.tunnel.shell;
        }
        if self.proxy.validate().is_err() {
            // 保留填过的内容，只是不启用；类型本身无效时连同其他内容恢复默认。
            if PROXY_KINDS.contains(&self.proxy.kind.as_str()) {
                self.proxy.kind = def.proxy.kind.clone();
            } else {
                self.proxy = def.proxy;
            }
        }
        let fix = |v: &mut u32, range: RangeInclusive<u32>, default: u32| {
            if !range.contains(v) {
                *v = default;
            }
        };
        fix(
            &mut self.terminal.font_size,
            FONT_SIZES,
            def.terminal.font_size,
        );
        fix(
            &mut self.terminal.scrollback,
            SCROLLBACK,
            def.terminal.scrollback,
        );
        let mut suffixes: Vec<String> = Vec::new();
        for s in &self.tools.sftp.log_suffixes {
            let s = s.trim().to_lowercase();
            if valid_log_suffix(&s) && !suffixes.contains(&s) {
                suffixes.push(s);
            }
        }
        self.tools.sftp.log_suffixes = suffixes;
    }

    /// 环境变量可以覆盖配置：把 yaml 路径里的 . 换成 _ 并大写，例如 SYSTEM_LOGLEVEL=debug。
    fn apply_env(&mut self, var: impl Fn(&str) -> Option<String>) {
        let var = |k: &str| var(k).filter(|v| !v.is_empty());
        let flag =
            |v: String| matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on");
        if let Some(v) = var("SYSTEM_LOGLEVEL") {
            self.system.log_level = v.to_ascii_lowercase();
        }
        if let Some(v) = var("UI_THEME") {
            self.ui.theme = v.to_ascii_lowercase();
        }
        if let Some(v) = var("UI_LANGUAGE") {
            self.ui.language = v;
        }
        if let Some(v) = var("APP_CLOSETOTRAY") {
            self.app.close_to_tray = flag(v);
        }
        if let Some(v) = var("APP_MINIMIZEACTION") {
            self.app.minimize_action = v.to_ascii_lowercase();
        }
        if let Some(v) = var("APP_SILENTSTART") {
            self.app.silent_start = flag(v);
        }
    }
}

pub fn config_file(data_dir: &Path) -> PathBuf {
    data_dir.join("config.yaml")
}

/// 读取数据目录下的 config.yaml，不存在时写入默认配置。不含环境变量的覆盖。
pub fn load(data_dir: &Path) -> Result<AppConfig, String> {
    let path = config_file(data_dir);
    let mut cfg = match std::fs::read_to_string(&path) {
        Ok(text) if text.trim().is_empty() => AppConfig::default(),
        Ok(text) => {
            serde_yaml::from_str(&text).map_err(|e| format!("解析 {} 失败: {e}", path.display()))?
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let cfg = AppConfig::default();
            save(data_dir, &cfg).map_err(|e| format!("写入默认配置失败: {e}"))?;
            cfg
        }
        Err(e) => return Err(format!("读取 {} 失败: {e}", path.display())),
    };
    cfg.sanitize();
    Ok(cfg)
}

/// config.yaml 里保存的内容。环境变量只影响运行时生效的配置，不写回文件。
pub struct ConfigFile {
    data_dir: PathBuf,
    saved: AppConfig,
    /// 启动时没能读出 config.yaml，第一次保存前先复制一份。
    unreadable: bool,
}

impl ConfigFile {
    /// 读取失败时用默认配置，并返回原因。
    pub fn open(data_dir: &Path) -> (Self, Option<String>) {
        let (saved, err) = match load(data_dir) {
            Ok(c) => (c, None),
            Err(e) => (AppConfig::default(), Some(e)),
        };
        let file = ConfigFile {
            data_dir: data_dir.to_path_buf(),
            saved,
            unreadable: err.is_some(),
        };
        (file, err)
    }

    /// 运行时生效的配置：文件内容加上环境变量的覆盖。
    pub fn effective(&self) -> AppConfig {
        self.effective_with(|k| std::env::var(k).ok())
    }

    fn effective_with(&self, var: impl Fn(&str) -> Option<String>) -> AppConfig {
        let mut cfg = self.saved.clone();
        cfg.apply_env(var);
        cfg.sanitize();
        cfg
    }

    /// 保存设置。old 是修改前生效的配置：可以被环境变量覆盖的项没有改动时，文件里保持原来的值。
    pub fn save(&mut self, old: &AppConfig, new: &AppConfig) -> std::io::Result<()> {
        fn keep<T: PartialEq + Clone>(new: &mut T, old: &T, saved: &T) {
            if new == old {
                *new = saved.clone();
            }
        }
        let saved = &self.saved;
        let mut cfg = new.clone();
        keep(
            &mut cfg.system.log_level,
            &old.system.log_level,
            &saved.system.log_level,
        );
        keep(&mut cfg.ui.theme, &old.ui.theme, &saved.ui.theme);
        keep(&mut cfg.ui.language, &old.ui.language, &saved.ui.language);
        keep(
            &mut cfg.app.close_to_tray,
            &old.app.close_to_tray,
            &saved.app.close_to_tray,
        );
        keep(
            &mut cfg.app.minimize_action,
            &old.app.minimize_action,
            &saved.app.minimize_action,
        );
        keep(
            &mut cfg.app.silent_start,
            &old.app.silent_start,
            &saved.app.silent_start,
        );
        if self.unreadable {
            copy_broken(&config_file(&self.data_dir))?;
            self.unreadable = false;
        }
        save(&self.data_dir, &cfg)?;
        self.saved = cfg;
        Ok(())
    }
}

/// 把读不出来的 config.yaml 复制为 "config.yaml.broken-时间"。复制不了时返回错误，不能接着覆盖它。
fn copy_broken(path: &Path) -> std::io::Result<()> {
    let stamp = chrono::Local::now().format("%Y%m%d%H%M%S");
    let target = path.with_file_name(format!("config.yaml.broken-{stamp}"));
    match std::fs::copy(path, &target) {
        Ok(_) => {
            warn!(file = %target.display(), "无法读取的配置文件已复制保留");
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

pub fn save(data_dir: &Path, cfg: &AppConfig) -> std::io::Result<()> {
    let text = serde_yaml::to_string(cfg).map_err(std::io::Error::other)?;
    write_file_atomic(&config_file(data_dir), text.as_bytes())
}

/// 数据目录：环境变量 RAIN_TERM_DATA_DIR 优先，
/// 否则为 Windows 的 %AppData%\rain-term、macOS 的 ~/Library/Application Support/rain-term、Linux 的 ~/.config/rain-term。
pub fn default_data_dir() -> PathBuf {
    if let Some(dir) = env_dir(DATA_DIR_ENV) {
        return dir;
    }
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(DATA_DIR_NAME)
}

fn env_dir(key: &str) -> Option<PathBuf> {
    std::env::var_os(key)
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir() -> PathBuf {
        std::env::temp_dir().join(format!("rd-cfg-{}", crate::util::new_id()))
    }

    #[test]
    fn missing_fields_use_defaults() {
        let yaml =
            "system:\n    logLevel: debug\nui:\n    theme: dark\nterminal:\n    fontSize: 16\n";
        let cfg: AppConfig = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(cfg.system.log_level, "debug");
        assert_eq!(cfg.ui.theme, "dark");
        assert_eq!(cfg.ui.language, "system");
        assert_eq!(cfg.terminal.font_size, 16);
        assert_eq!(cfg.terminal.scrollback, 10_000);
        assert!(!cfg.tools.enhance.click_moves_cursor, "增强功能默认关闭");
        assert!(!cfg.tools.sftp.sudo, "SFTP 默认不用 sudo");
        assert!(!cfg.tools.sftp.follow_terminal, "SFTP 默认不跟随终端目录");
        assert!(!cfg.tools.sftp.auto_dir_size, "默认不自动统计目录大小");
        let cfg: AppConfig =
            serde_yaml::from_str("tools:\n    sftp:\n        sudo: true\n").unwrap();
        assert!(
            !cfg.tools.sftp.auto_dir_size,
            "旧配置没有这一项时也默认关闭"
        );
        assert!(
            cfg.tools.sftp.edit_files,
            "旧配置没有 editFiles 时默认可以编辑"
        );
        assert!(!cfg.app.close_to_tray, "关闭窗口默认退出程序");
        assert_eq!(cfg.app.minimize_action, "minimize");
        assert!(!cfg.app.silent_start);

        let cfg: AppConfig = serde_yaml::from_str(
            "app:\n    silentStart: true\n    closeToTray: true\n    minimizeAction: close\n",
        )
        .unwrap();
        assert!(cfg.app.silent_start);
        assert!(cfg.app.close_to_tray);
        assert_eq!(cfg.app.minimize_action, "close");

        let cfg: AppConfig =
            serde_yaml::from_str("tools:\n    enhance:\n        clickMovesCursor: true\n").unwrap();
        assert!(cfg.tools.enhance.click_moves_cursor);

        // 旧版本写入的 app.autoCheckUpdate 不影响读取。
        let cfg: AppConfig = serde_yaml::from_str("app:\n    autoCheckUpdate: false\n").unwrap();
        assert_eq!(cfg, AppConfig::default());
    }

    #[test]
    fn load_writes_default() {
        let dir = temp_dir();
        let cfg = load(&dir).unwrap();
        assert_eq!(cfg, AppConfig::default());
        assert!(config_file(&dir).exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn load_resets_invalid_values() {
        let dir = temp_dir();
        std::fs::create_dir_all(&dir).unwrap();
        // 旧版本写入的 editor 段会被忽略。
        let yaml = "ui:\n    theme: neon\nterminal:\n    fontSize: 99\n    colorScheme: neon\n    cursorStyle: bar\n    scrollback: 500\neditor:\n    maxRows: 0\napp:\n    minimizeAction: drop\ntunnel:\n    shell: zsh\n";
        std::fs::write(config_file(&dir), yaml).unwrap();
        let cfg = load(&dir).unwrap();
        assert_eq!(cfg.ui.theme, "system");
        assert_eq!(cfg.terminal.font_size, 14);
        assert_eq!(
            (
                cfg.terminal.color_scheme.as_str(),
                cfg.terminal.cursor_style.as_str()
            ),
            ("auto", "bar")
        );
        assert_eq!(cfg.terminal.scrollback, 500, "有效值保持不变");
        assert_eq!(
            cfg.app.minimize_action, "minimize",
            "无效的最小化方式恢复默认"
        );
        assert_eq!(
            cfg.tunnel,
            TunnelConfig::default(),
            "无效的终端类型恢复默认"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn proxy_defaults_and_validation() {
        let cfg: AppConfig = serde_yaml::from_str("ui:\n    theme: dark\n").unwrap();
        assert!(!cfg.proxy.enabled(), "旧配置没有代理时不使用代理");

        let mut cfg = AppConfig::default();
        cfg.proxy.kind = "socks5".into();
        assert_eq!(
            cfg.validate().unwrap_err().i18n,
            "err.config.proxyHostRequired"
        );
        cfg.proxy.host = "127.0.0.1".into();
        assert!(cfg.validate().is_ok());
        cfg.proxy.port = 0;
        assert_eq!(cfg.validate().unwrap_err().i18n, "err.conn.portInvalid");
        cfg.proxy.port = 7890;
        cfg.proxy.kind = "ftp".into();
        assert_eq!(
            cfg.validate().unwrap_err().i18n,
            "err.config.proxyKindInvalid"
        );
        cfg.proxy.kind = "none".into();
        cfg.proxy.host.clear();
        assert!(cfg.validate().is_ok(), "不使用代理时不检查地址");
    }

    #[test]
    fn load_disables_invalid_proxy() {
        let dir = temp_dir();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            config_file(&dir),
            "proxy:\n    kind: http\n    host: ''\n    port: 8080\n    user: u\n",
        )
        .unwrap();
        let cfg = load(&dir).unwrap();
        assert_eq!(cfg.proxy.kind, "none", "地址为空时不启用");
        assert_eq!(
            (cfg.proxy.port, cfg.proxy.user.as_str()),
            (8080, "u"),
            "填过的内容保留"
        );

        std::fs::write(config_file(&dir), "proxy:\n    kind: ftp\n    host: h\n").unwrap();
        assert_eq!(load(&dir).unwrap().proxy, ProxyConfig::default());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn validate_rejects_out_of_range() {
        let mut cfg = AppConfig::default();
        assert!(cfg.validate().is_ok());
        cfg.app.minimize_action = "drop".into();
        assert_eq!(
            cfg.validate().unwrap_err().i18n,
            "err.config.minimizeActionInvalid"
        );
        cfg.app.minimize_action = "minimize".into();
        cfg.terminal.scrollback = 0;
        let err = cfg.validate().unwrap_err();
        assert_eq!(err.i18n, "err.config.outOfRange");
        assert_eq!(err.text(), "terminal.scrollback 应在 100 到 100000 之间：0");
        cfg.terminal.scrollback = 1000;
        for bad in ["log", ".", ".a/b", ".a b"] {
            cfg.tools.sftp.log_suffixes = vec![bad.into()];
            assert_eq!(
                cfg.validate().unwrap_err().i18n,
                "err.config.logSuffixInvalid",
                "{bad}"
            );
        }
        cfg.tools.sftp.log_suffixes = vec![];
        assert!(cfg.validate().is_ok(), "可以清空");
    }

    #[test]
    fn log_suffixes_default_and_sanitize() {
        assert_eq!(
            AppConfig::default().tools.sftp.log_suffixes,
            vec![".log", ".out"]
        );
        let mut cfg: AppConfig =
            serde_yaml::from_str("tools:\n    sftp:\n        sudo: true\n").unwrap();
        assert_eq!(
            cfg.tools.sftp.log_suffixes,
            vec![".log", ".out"],
            "旧配置没有这一项时用默认值"
        );
        cfg.tools.sftp.log_suffixes = [".LOG", "bad", ".log", ".txt"].map(String::from).to_vec();
        cfg.sanitize();
        assert_eq!(cfg.tools.sftp.log_suffixes, vec![".log", ".txt"]);
    }

    fn read(path: PathBuf) -> String {
        std::fs::read_to_string(path).unwrap()
    }

    #[test]
    fn env_overrides_are_not_saved() {
        let dir = temp_dir();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(config_file(&dir), "ui:\n    theme: light\n").unwrap();
        let (mut file, err) = ConfigFile::open(&dir);
        assert!(err.is_none());
        let old = file.effective_with(|k| match k {
            "SYSTEM_LOGLEVEL" => Some("debug".into()),
            "UI_THEME" => Some("dark".into()),
            "APP_CLOSETOTRAY" => Some("1".into()),
            _ => None,
        });
        assert_eq!(
            (old.system.log_level.as_str(), old.ui.theme.as_str()),
            ("debug", "dark")
        );
        assert!(old.app.close_to_tray);

        // 界面保存时会带上全部设置，没改过的项不写进文件。
        let mut new = old.clone();
        new.terminal.font_size = 18;
        file.save(&old, &new).unwrap();
        let saved = load(&dir).unwrap();
        assert_eq!(saved.terminal.font_size, 18);
        assert_eq!(
            (saved.system.log_level.as_str(), saved.ui.theme.as_str()),
            ("info", "light")
        );
        assert!(!saved.app.close_to_tray);

        // 用户改了被覆盖的项时照常保存。
        let old = new.clone();
        new.ui.theme = "system".into();
        file.save(&old, &new).unwrap();
        let saved = load(&dir).unwrap();
        assert_eq!(
            (saved.ui.theme.as_str(), saved.system.log_level.as_str()),
            ("system", "info")
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn broken_config_is_copied_before_overwrite() {
        let dir = temp_dir();
        std::fs::create_dir_all(&dir).unwrap();
        let broken = "ui: [\n    theme: dark\n";
        std::fs::write(config_file(&dir), broken).unwrap();
        let copies = || -> Vec<PathBuf> {
            std::fs::read_dir(&dir)
                .unwrap()
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.file_name()
                        .unwrap()
                        .to_string_lossy()
                        .starts_with("config.yaml.broken-")
                })
                .collect()
        };
        let (mut file, err) = ConfigFile::open(&dir);
        assert!(err.is_some());
        assert_eq!(read(config_file(&dir)), broken, "只读取时不动文件");
        assert!(copies().is_empty());

        let old = AppConfig::default();
        let mut new = old.clone();
        new.ui.theme = "light".into();
        file.save(&old, &new).unwrap();
        file.save(&new, &old).unwrap();
        let copies = copies();
        assert_eq!(copies.len(), 1, "只在第一次覆盖前复制");
        assert_eq!(read(copies[0].clone()), broken);
        assert_eq!(load(&dir).unwrap(), old);
        let _ = std::fs::remove_dir_all(dir);
    }
}
