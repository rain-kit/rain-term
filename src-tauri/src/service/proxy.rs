//! 设置里的出站代理：配置随 config.yaml 保存（由设置命令写盘后同步到这里），密码加密保存在 secrets.json。

use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::time::Instant;
use tracing::{info, warn};

use crate::config::{MAX_PROXY_CREDENTIAL, ProxyConfig};
use crate::core::proxy::{Proxy, ProxyKind};
use crate::error::{self, ApiResult};
use crate::secrets::{OUTBOUND_PROXY_ID, OUTBOUND_PROXY_PASS, Secrets};

/// 测试代理时请它连接的地址，检查更新也访问这里。
const TEST_HOST: &str = "github.com";
const TEST_PORT: u16 = 443;
const TEST_TIMEOUT: Duration = Duration::from_secs(15);

pub struct ProxyService {
    config: Mutex<ProxyConfig>,
    secrets: Arc<Secrets>,
}

impl ProxyService {
    pub fn new(secrets: Arc<Secrets>) -> Self {
        ProxyService {
            config: Mutex::new(ProxyConfig::default()),
            secrets,
        }
    }

    pub fn config(&self) -> ProxyConfig {
        self.config.lock().unwrap().clone()
    }

    /// 只更新内存里的配置，写盘由调用方负责。
    pub fn set_config(&self, cfg: ProxyConfig) {
        *self.config.lock().unwrap() = cfg;
    }

    pub fn enabled(&self) -> bool {
        self.config.lock().unwrap().enabled()
    }

    pub fn has_password(&self) -> bool {
        self.secrets.has(OUTBOUND_PROXY_ID, OUTBOUND_PROXY_PASS)
    }

    pub fn password(&self) -> ApiResult<String> {
        self.secrets
            .get(OUTBOUND_PROXY_ID, OUTBOUND_PROXY_PASS)
            .map_err(|e| error::SECRET_READ_FAILED.cause(e))
    }

    /// value 不为空时保存；为空时 clear 表示删除，否则保持原值。
    pub fn store_password(&self, value: &str, clear: bool) -> ApiResult<()> {
        if value.is_empty() && !clear {
            return Ok(());
        }
        self.secrets
            .set(OUTBOUND_PROXY_ID, OUTBOUND_PROXY_PASS, value)
            .map_err(|e| error::SECRET_STORE_FAILED.cause(e))
    }

    /// 当前启用的代理（含密码），没有启用时返回 None。
    pub fn current(&self) -> ApiResult<Option<Proxy>> {
        let cfg = self.config();
        if !cfg.enabled() {
            return Ok(None);
        }
        Ok(build(&cfg, self.password()?))
    }
}

/// 按配置和密码生成代理；不使用代理或配置无效时返回 None。
pub fn build(cfg: &ProxyConfig, pass: String) -> Option<Proxy> {
    let kind = ProxyKind::parse(&cfg.kind)?;
    cfg.validate().ok()?;
    Some(Proxy {
        kind,
        host: cfg.host.clone(),
        port: cfg.port,
        user: cfg.user.clone(),
        pass,
    })
}

/// 密码超长时 SOCKS5 无法认证，保存前检查。
pub fn check_password(pass: &str) -> ApiResult<()> {
    if pass.len() > MAX_PROXY_CREDENTIAL {
        return Err(error::PARAM_INVALID.msg(msg!(
            "err.config.proxyPassTooLong",
            "代理密码不能超过 {max} 个字节",
            max = MAX_PROXY_CREDENTIAL
        )));
    }
    Ok(())
}

/// 经代理连接 github.com:443，只完成代理握手，返回耗时（毫秒）。
pub async fn test(p: &Proxy) -> ApiResult<u64> {
    let begin = Instant::now();
    match p.connect(TEST_HOST, TEST_PORT, TEST_TIMEOUT).await {
        Ok(_) => {
            let elapsed_ms = begin.elapsed().as_millis() as u64;
            info!(proxy = %p.addr(), elapsed_ms, "代理测试成功");
            Ok(elapsed_ms)
        }
        Err(m) => {
            warn!(proxy = %p.addr(), err = m.text(), "代理测试失败");
            Err(error::PROXY_FAILED.msg(m))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secrets::MemoryBackend;

    fn svc() -> ProxyService {
        ProxyService::new(Arc::new(Secrets::new(Box::new(MemoryBackend::default()))))
    }

    fn cfg(kind: &str) -> ProxyConfig {
        ProxyConfig {
            kind: kind.into(),
            host: "127.0.0.1".into(),
            port: 7890,
            user: "u".into(),
        }
    }

    #[test]
    fn current_follows_config_and_password() {
        let s = svc();
        assert_eq!(s.current().unwrap(), None, "默认不使用代理");
        s.set_config(cfg("socks5"));
        s.store_password("pw", false).unwrap();
        let p = s.current().unwrap().unwrap();
        assert_eq!(
            (p.kind, p.port, p.pass.as_str()),
            (ProxyKind::Socks5, 7890, "pw")
        );

        s.store_password("", false).unwrap();
        assert!(s.has_password(), "留空表示保持原值");
        s.store_password("", true).unwrap();
        assert!(!s.has_password());

        s.set_config(cfg("none"));
        assert_eq!(s.current().unwrap(), None);
        assert!(!s.enabled());
    }

    #[test]
    fn build_rejects_invalid() {
        assert!(build(&cfg("http"), String::new()).is_some());
        let mut c = cfg("http");
        c.host.clear();
        assert!(build(&c, String::new()).is_none());
        assert!(check_password(&"x".repeat(256)).is_err());
        assert!(check_password("ok").is_ok());
    }
}
