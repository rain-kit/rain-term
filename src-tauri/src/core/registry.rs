//! 镜像仓库：按 Registry HTTP API V2 列出镜像的全部版本（tag），处理匿名和带登录凭据的认证、翻页、
//! 不安全仓库改用 http，以及 Docker Hub 的镜像加速。登录凭据取自服务器上 docker login 保存的 config.json，
//! 以及 docker-credential-* 凭据助手。不依赖 Tauri。请求可由 reqwest 发出，也可由调用方在 SSH 服务器上执行。

use std::error::Error as _;
use std::fmt;
use std::future::Future;
use std::net::IpAddr;
use std::pin::Pin;

use base64::Engine;
use reqwest::header::{
    ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue, LINK, WWW_AUTHENTICATE,
};
use reqwest::{Client, Method, StatusCode, Url};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::docker_run;
use crate::i18n::Msg;

/// Docker Hub 在 docker info 和镜像名里的名字。
pub const DOCKER_HUB: &str = "docker.io";
const HUB_ENDPOINT: &str = "https://registry-1.docker.io/";
/// docker login 登录 Docker Hub 时保存凭据用的地址。
const HUB_AUTH_KEY: &str = "https://index.docker.io/v1/";
const PAGE_SIZE: &str = "1000";
const MAX_PAGES: usize = 30;
const MAX_TAGS: usize = 30000;
/// 查摘要时接受的清单格式：多架构镜像返回清单列表，和 docker pull 记下的摘要一致。
const MANIFEST_TYPES: &str = "application/vnd.oci.image.index.v1+json, \
application/vnd.docker.distribution.manifest.list.v2+json, \
application/vnd.docker.distribution.manifest.v2+json, \
application/vnd.oci.image.manifest.v1+json";
const DIGEST_HEADER: &str = "docker-content-digest";

/// 镜像所在的仓库和仓库内的名称。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageName {
    /// 去掉版本号后的镜像路径，原样用于 docker image ls。
    pub repo: String,
    /// 仓库地址，如 ghcr.io、harbor.local:5000；Docker Hub 为 docker.io。
    pub registry: String,
    /// 仓库内的名称，如 library/redis。
    pub path: String,
}

impl ImageName {
    /// 解析镜像路径，带版本号时去掉版本号；格式不对或用 digest 指定时返回 None。
    pub fn parse(image: &str) -> Option<ImageName> {
        if image.contains('@') || !docker_run::valid_image(image) {
            return None;
        }
        let repo = match image.rfind(':') {
            Some(i) if !image[i + 1..].contains('/') => &image[..i],
            _ => image,
        };
        let (host, path) = match repo.split_once('/') {
            Some((h, p)) if h.contains(['.', ':']) || h == "localhost" => (Some(h), p),
            _ => (None, repo),
        };
        let registry = match host.map(|h| h.to_ascii_lowercase()) {
            None => DOCKER_HUB.to_string(),
            Some(h) if is_hub_alias(&h) => DOCKER_HUB.to_string(),
            Some(h) => h,
        };
        let path = if registry == DOCKER_HUB && !path.contains('/') {
            format!("library/{path}")
        } else {
            path.to_string()
        };
        Some(ImageName {
            repo: repo.to_string(),
            registry,
            path,
        })
    }

    pub fn is_hub(&self) -> bool {
        self.registry == DOCKER_HUB
    }

    /// 访问仓库 API 的地址。
    pub fn endpoint(&self) -> Option<Url> {
        if self.is_hub() {
            Url::parse(HUB_ENDPOINT).ok()
        } else {
            Url::parse(&format!("https://{}/", self.registry)).ok()
        }
    }
}

fn is_hub_alias(host: &str) -> bool {
    matches!(
        host,
        "docker.io" | "index.docker.io" | "registry-1.docker.io"
    )
}

/// 访问仓库用的登录凭据。
#[derive(Clone, PartialEq, Eq)]
pub enum Credential {
    Basic {
        user: String,
        pass: String,
    },
    /// OAuth2 的 refresh token，即 config.json 里的 identitytoken。
    Identity(String),
    /// 直接发给仓库的 Bearer token，即 config.json 里的 registrytoken。
    Token(String),
}

impl fmt::Debug for Credential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Credential::Basic { user, .. } => write!(f, "Basic({user})"),
            Credential::Identity(_) => f.write_str("Identity"),
            Credential::Token(_) => f.write_str("Token"),
        }
    }
}

/// 在 config.json 里查到的凭据来源。
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Lookup {
    /// 要用 docker-credential-<helper> 取凭据。
    pub helper: Option<String>,
    /// auths 里直接保存的凭据；凭据助手取不到时用它。
    pub stored: Option<Credential>,
}

/// 按 docker CLI 的顺序查找 registry 的凭据：credHelpers、credsStore，然后是 auths。
pub fn find_credential(config: &str, registry: &str) -> Lookup {
    let Ok(v) = serde_json::from_str::<Value>(config) else {
        return Lookup::default();
    };
    let per_registry = v["credHelpers"].as_object().and_then(|m| {
        m.iter()
            .find(|(k, _)| same_registry(k, registry))
            .and_then(|(_, h)| h.as_str())
    });
    let helper = per_registry
        .or_else(|| v["credsStore"].as_str())
        .filter(|h| valid_helper(h))
        .map(String::from);
    let stored = v["auths"].as_object().and_then(|m| {
        m.iter()
            .filter(|(k, _)| same_registry(k, registry))
            .find_map(|(_, e)| entry_credential(e))
    });
    Lookup { helper, stored }
}

/// config.json 里记着登录过的仓库地址，按名称排序；Docker Hub 写作 docker.io。
/// 用 credsStore 保存密码时 auths 里只留一项空的，也算登录过。
pub fn logged_in(config: &str) -> Vec<String> {
    let Ok(v) = serde_json::from_str::<Value>(config) else {
        return Vec::new();
    };
    let store = v["credsStore"].as_str().is_some_and(valid_helper);
    let auths = v["auths"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, e)| store || entry_credential(e).is_some())
        .map(|(k, _)| k);
    let helpers = v["credHelpers"]
        .as_object()
        .into_iter()
        .flat_map(|m| m.keys());
    let mut out: Vec<String> = auths
        .chain(helpers)
        .map(|k| host_of(k))
        .filter(|h| !h.is_empty())
        .collect();
    out.sort();
    out.dedup();
    out
}

/// 去掉协议和路径后的仓库地址；Docker Hub 的几种写法都算 docker.io。
fn host_of(key: &str) -> String {
    let k = key.trim();
    let k = k
        .strip_prefix("https://")
        .or_else(|| k.strip_prefix("http://"))
        .unwrap_or(k);
    let k = k.split('/').next().unwrap_or_default().to_ascii_lowercase();
    if is_hub_alias(&k) {
        DOCKER_HUB.to_string()
    } else {
        k
    }
}

/// 凭据助手的名字会拼进命令 docker-credential-<helper>，只允许这些字符。
pub fn valid_helper(h: &str) -> bool {
    !h.is_empty()
        && h.len() <= 64
        && !h.starts_with(['-', '.'])
        && h.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

/// 向凭据助手查询时用的地址，和 docker login 保存时一致。
pub fn helper_key(registry: &str) -> String {
    if registry == DOCKER_HUB {
        HUB_AUTH_KEY.to_string()
    } else {
        registry.to_string()
    }
}

/// 解析 docker-credential-<helper> get 的输出；没有凭据时返回 None。
/// 助手有时会在 JSON 前后打日志，只取第一个 `{` 到最后一个 `}`。
pub fn parse_helper_output(out: &str) -> Option<Credential> {
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Out {
        #[serde(default)]
        username: String,
        #[serde(default)]
        secret: String,
    }
    let json = json_object(out)?;
    let o: Out = serde_json::from_str(json).ok()?;
    if o.secret.is_empty() {
        None
    } else if o.username == "<token>" {
        Some(Credential::Identity(o.secret))
    } else {
        Some(Credential::Basic {
            user: o.username,
            pass: o.secret,
        })
    }
}

fn json_object(s: &str) -> Option<&str> {
    let start = s.find('{')?;
    let end = s.rfind('}')?;
    (end > start).then_some(&s[start..=end])
}

/// config.json 里的地址写法不统一，去掉协议和路径后比较；Docker Hub 的几种写法都算同一个。
fn same_registry(key: &str, registry: &str) -> bool {
    host_of(key) == registry
}

fn entry_credential(e: &Value) -> Option<Credential> {
    let s = |k: &str| e[k].as_str().filter(|s| !s.is_empty());
    if let Some(t) = s("identitytoken") {
        return Some(Credential::Identity(t.to_string()));
    }
    if let Some(t) = s("registrytoken") {
        return Some(Credential::Token(t.to_string()));
    }
    let (user, pass) = match s("auth") {
        Some(a) => {
            let raw = base64::engine::general_purpose::STANDARD
                .decode(a.trim())
                .ok()?;
            let text = String::from_utf8(raw).ok()?;
            let (u, p) = text.split_once(':')?;
            (u.to_string(), p.to_string())
        }
        None => (s("username")?.to_string(), s("password")?.to_string()),
    };
    (!user.is_empty() && !pass.is_empty()).then_some(Credential::Basic { user, pass })
}

/// docker info 里的仓库设置：哪些仓库不安全，Docker Hub 的镜像加速地址。
#[derive(Debug, Default)]
pub struct DaemonRegistry {
    insecure_names: Vec<String>,
    insecure_cidrs: Vec<(IpAddr, u8)>,
    pub mirrors: Vec<Url>,
}

impl DaemonRegistry {
    /// 解析 docker info --format '{{json .RegistryConfig}}' 的输出，读不出来时当作没有设置。
    pub fn parse(json: &str) -> Self {
        let Ok(v) = serde_json::from_str::<Value>(json.trim()) else {
            return Self::default();
        };
        let insecure_names = v["IndexConfigs"]
            .as_object()
            .map(|m| {
                m.iter()
                    .filter(|(_, c)| c["Secure"] == Value::Bool(false))
                    .map(|(k, _)| k.to_ascii_lowercase())
                    .collect()
            })
            .unwrap_or_default();
        let strings = |key: &str| -> Vec<String> {
            v[key]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|s| s.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default()
        };
        let insecure_cidrs = strings("InsecureRegistryCIDRs")
            .iter()
            .filter_map(|c| parse_cidr(c))
            .collect();
        let mirrors = strings("Mirrors")
            .iter()
            .filter_map(|m| {
                let mut u = Url::parse(m).ok()?;
                if !matches!(u.scheme(), "http" | "https") {
                    return None;
                }
                if !u.path().ends_with('/') {
                    u.set_path(&format!("{}/", u.path()));
                }
                Some(u)
            })
            .collect();
        DaemonRegistry {
            insecure_names,
            insecure_cidrs,
            mirrors,
        }
    }

    /// 和 docker 一样，不安全仓库先试 https（不校验证书），连不上再用 http；本机地址总是当作不安全。
    pub fn insecure(&self, registry: &str) -> bool {
        if self.insecure_names.iter().any(|n| n == registry) {
            return true;
        }
        let host = strip_port(registry);
        if host == "localhost" {
            return true;
        }
        let Ok(ip) = host.parse::<IpAddr>() else {
            return false;
        };
        ip.is_loopback()
            || self
                .insecure_cidrs
                .iter()
                .any(|&(net, bits)| in_cidr(ip, net, bits))
    }
}

fn strip_port(host: &str) -> &str {
    if let Some(rest) = host.strip_prefix('[') {
        return rest.split(']').next().unwrap_or(rest);
    }
    match host.rsplit_once(':') {
        Some((h, p)) if !h.contains(':') && p.bytes().all(|b| b.is_ascii_digit()) => h,
        _ => host,
    }
}

fn parse_cidr(s: &str) -> Option<(IpAddr, u8)> {
    let (ip, bits) = s.trim().split_once('/')?;
    let ip: IpAddr = ip.parse().ok()?;
    let bits: u8 = bits.parse().ok()?;
    let max = if ip.is_ipv4() { 32 } else { 128 };
    (bits <= max).then_some((ip, bits))
}

fn in_cidr(ip: IpAddr, net: IpAddr, bits: u8) -> bool {
    let (a, b, width) = match (ip, net) {
        (IpAddr::V4(a), IpAddr::V4(b)) => (u32::from(a) as u128, u32::from(b) as u128, 32),
        (IpAddr::V6(a), IpAddr::V6(b)) => (u128::from(a), u128::from(b), 128),
        _ => return false,
    };
    if bits == 0 {
        return true;
    }
    let shift = width - u32::from(bits);
    (a >> shift) == (b >> shift)
}

/// 仓库在 401 响应的 WWW-Authenticate 里要求的认证方式。
#[derive(Debug, PartialEq, Eq)]
pub enum Challenge {
    Bearer {
        realm: String,
        service: Option<String>,
    },
    Basic,
}

pub fn parse_challenge(h: &str) -> Option<Challenge> {
    let h = h.trim();
    let (scheme, rest) = h.split_once(char::is_whitespace).unwrap_or((h, ""));
    if scheme.eq_ignore_ascii_case("basic") {
        return Some(Challenge::Basic);
    }
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    let params = auth_params(rest);
    let get = |k: &str| {
        params
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(k))
            .map(|(_, v)| v.clone())
    };
    Some(Challenge::Bearer {
        realm: get("realm").filter(|r| !r.is_empty())?,
        service: get("service"),
    })
}

/// 解析 key=value 或 key="value" 的列表，逗号分隔，引号里可以有逗号和 \" 转义。
fn auth_params(s: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut chars = s.chars().peekable();
    loop {
        while chars.next_if(|c| c.is_whitespace() || *c == ',').is_some() {}
        let key: String =
            std::iter::from_fn(|| chars.next_if(|c| *c != '=' && *c != ',')).collect();
        if key.trim().is_empty() {
            break;
        }
        if chars.next_if_eq(&'=').is_none() {
            continue;
        }
        let mut value = String::new();
        if chars.next_if_eq(&'"').is_some() {
            while let Some(c) = chars.next() {
                match c {
                    '\\' => value.extend(chars.next()),
                    '"' => break,
                    c => value.push(c),
                }
            }
        } else {
            value = std::iter::from_fn(|| chars.next_if(|c| *c != ',')).collect();
        }
        out.push((key.trim().to_string(), value.trim().to_string()));
    }
    out
}

/// 从 Link 头里取出 rel="next" 的地址。
pub fn next_link(h: &str) -> Option<&str> {
    h.split(',').find_map(|part| {
        let part = part.trim();
        let (url, params) = part.strip_prefix('<')?.split_once('>')?;
        params
            .split(';')
            .any(|p| {
                let p = p.trim();
                p.eq_ignore_ascii_case("rel=\"next\"") || p.eq_ignore_ascii_case("rel=next")
            })
            .then_some(url.trim())
    })
}

#[derive(Debug, PartialEq, Eq)]
pub enum FetchError {
    /// 连不上、超时、TLS 握手失败等，附带原因。
    Network(String),
    /// 没有凭据时被拒绝：需要登录，或者镜像不存在。
    NeedLogin,
    /// 带了凭据仍被拒绝。
    Denied,
    NotFound,
    /// 返回的数据无法识别，附带原因。
    Bad(String),
}

impl FetchError {
    pub fn msg(&self, registry: &str) -> Msg {
        match self {
            FetchError::Network(reason) => msg!(
                "err.registry.unreachable",
                "无法从服务器访问镜像仓库 {registry}: {reason}",
                registry,
                reason
            ),
            FetchError::NeedLogin => msg!(
                "err.registry.needLogin",
                "镜像仓库 {registry} 拒绝访问：镜像不存在，或者需要先在服务器上用 docker login 或凭据助手登录",
                registry
            ),
            FetchError::Denied => msg!(
                "err.registry.denied",
                "服务器上保存的登录凭据无效，或者没有权限查看 {registry} 上的版本",
                registry
            ),
            FetchError::NotFound => msg!(
                "err.registry.notFound",
                "镜像仓库 {registry} 里没有这个镜像",
                registry
            ),
            FetchError::Bad(reason) => msg!(
                "err.registry.badResponse",
                "镜像仓库 {registry} 返回的数据无法识别: {reason}",
                registry,
                reason
            ),
        }
    }
}

/// 一次仓库 HTTP 响应。
#[derive(Debug, PartialEq, Eq)]
pub struct HttpReply {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
}

impl HttpReply {
    pub fn headers(&self) -> &HeaderMap {
        &self.headers
    }

    pub fn json<T: DeserializeOwned>(&self) -> Result<T, FetchError> {
        serde_json::from_slice(&self.body).map_err(|e| FetchError::Bad(e.to_string()))
    }
}

/// 向镜像仓库发 HTTP 请求。
pub trait RegistryHttp: Send + Sync {
    fn send<'a>(
        &'a self,
        method: Method,
        url: &'a Url,
        headers: HeaderMap,
        body: Option<Vec<u8>>,
    ) -> Pin<Box<dyn Future<Output = Result<HttpReply, FetchError>> + Send + 'a>>;
}

impl RegistryHttp for Client {
    fn send<'a>(
        &'a self,
        method: Method,
        url: &'a Url,
        headers: HeaderMap,
        body: Option<Vec<u8>>,
    ) -> Pin<Box<dyn Future<Output = Result<HttpReply, FetchError>> + Send + 'a>> {
        Box::pin(async move {
            let mut req = self.request(method, url.clone()).headers(headers);
            if let Some(b) = body {
                req = req.body(b);
            }
            let resp = req.send().await.map_err(network)?;
            let status = resp.status();
            let headers = resp.headers().clone();
            let body = resp
                .bytes()
                .await
                .map_err(|e| FetchError::Bad(describe(&e.without_url())))?
                .to_vec();
            Ok(HttpReply {
                status,
                headers,
                body,
            })
        })
    }
}

const CURL_HEADERS: &str = "#rain-headers";
const CURL_BODY: &str = "#rain-body";

/// 在 SSH 服务器上执行 curl 的脚本。没有 curl 时输出 `#nocurl`。
/// 请求参数写进脚本，经 SSH 送到服务器，由服务器访问仓库。
/// 响应头和正文写进临时文件再输出，避免命令替换丢掉末尾换行。
pub fn curl_script(
    method: &str,
    url: &str,
    headers: &[(String, String)],
    body: Option<&str>,
    insecure: bool,
    timeout_secs: u64,
    user_agent: &str,
) -> String {
    let mut args = format!(
        "curl -sS --http1.1 --max-time {timeout_secs} -A {} -D \"$hdr\" -o \"$body\" -X {}",
        docker_run::quote(user_agent),
        docker_run::quote(method)
    );
    if insecure {
        args.push_str(" -k");
    }
    for (k, v) in headers {
        args.push_str(" -H ");
        args.push_str(&docker_run::quote(&format!("{k}: {v}")));
    }
    if let Some(b) = body {
        args.push_str(" --data-binary ");
        args.push_str(&docker_run::quote(b));
    }
    args.push_str(" --url ");
    args.push_str(&docker_run::quote(url));
    format!(
        "LC_ALL=C; export LC_ALL\n\
         if ! command -v curl >/dev/null 2>&1; then echo '#nocurl'; exit 0; fi\n\
         hdr=$(mktemp 2>/dev/null || echo /tmp/rain-term-hdr-$$)\n\
         body=$(mktemp 2>/dev/null || echo /tmp/rain-term-body-$$)\n\
         err=$(mktemp 2>/dev/null || echo /tmp/rain-term-err-$$)\n\
         if ! {args} 2>\"$err\"; then echo '#error'; cat \"$err\"; rm -f \"$hdr\" \"$body\" \"$err\"; exit 0; fi\n\
         rm -f \"$err\"\n\
         echo '{CURL_HEADERS}'\n\
         cat \"$hdr\"\n\
         echo '{CURL_BODY}'\n\
         cat \"$body\"\n\
         rm -f \"$hdr\" \"$body\"\n"
    )
}

/// 解析 curl 脚本的输出：`#rain-headers`、响应头、`#rain-body`、正文。
pub fn parse_curl_output(out: &str) -> Result<HttpReply, FetchError> {
    let text = out.trim_start_matches('\u{feff}');
    if text.trim() == "#nocurl" {
        return Err(FetchError::Network("curl not found".into()));
    }
    if let Some(rest) = text
        .strip_prefix("#error\n")
        .or_else(|| text.strip_prefix("#error"))
    {
        let reason = rest
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or("curl failed");
        return Err(FetchError::Network(reason.chars().take(200).collect()));
    }
    let rest = text
        .split_once(CURL_HEADERS)
        .map(|(_, r)| r.trim_start_matches(['\r', '\n']))
        .ok_or_else(|| FetchError::Bad("curl headers".into()))?;
    let (head, body) = rest
        .split_once(CURL_BODY)
        .ok_or_else(|| FetchError::Bad("curl body".into()))?;
    let body = body
        .strip_prefix('\n')
        .or_else(|| body.strip_prefix("\r\n"))
        .unwrap_or(body)
        .as_bytes()
        .to_vec();
    let mut lines = head.lines();
    let status_line = lines.next().unwrap_or_default();
    let code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .and_then(|n| StatusCode::from_u16(n).ok())
        .ok_or_else(|| FetchError::Bad("curl status".into()))?;
    let mut headers = HeaderMap::new();
    for line in lines {
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        let Ok(name) = HeaderName::from_bytes(k.trim().as_bytes()) else {
            continue;
        };
        let Ok(value) = HeaderValue::from_str(v.trim()) else {
            continue;
        };
        headers.append(name, value);
    }
    Ok(HttpReply {
        status: code,
        headers,
        body,
    })
}

/// 列出版本需要的信息。
pub struct Query<'a> {
    pub http: &'a dyn RegistryHttp,
    /// 仓库内的名称，如 library/redis。
    pub path: &'a str,
    pub endpoint: Url,
    /// 不安全仓库：https 连不上时改用 http。
    pub plain_fallback: bool,
    /// 连不上仓库时依次尝试的镜像加速地址，只匿名访问。
    pub mirrors: &'a [Url],
    pub cred: Option<&'a Credential>,
}

/// 列出镜像的全部版本，顺序和仓库返回的一致；超过上限时截断。
pub async fn list_tags(q: &Query<'_>) -> Result<Vec<String>, FetchError> {
    with_fallback(q, |base, cred| fetch_tags(q.http, base, q.path, cred)).await
}

/// 版本号现在指向的清单摘要（sha256:...），和 docker pull 后 RepoDigests 里记下的一致：多架构镜像是清单列表的摘要。
pub async fn manifest_digest(q: &Query<'_>, tag: &str) -> Result<String, FetchError> {
    with_fallback(q, |base, cred| {
        fetch_digest(q.http, base, q.path, tag, cred)
    })
    .await
}

/// 先访问仓库；不安全仓库的 https 连不上时改用 http；仍然连不上时依次匿名访问镜像加速地址。
async fn with_fallback<'a, T, F, Fut>(q: &Query<'a>, f: F) -> Result<T, FetchError>
where
    F: Fn(Url, Option<&'a Credential>) -> Fut,
    Fut: Future<Output = Result<T, FetchError>>,
{
    let mut r = f(q.endpoint.clone(), q.cred).await;
    if q.plain_fallback
        && q.endpoint.scheme() == "https"
        && let Err(FetchError::Network(_)) = &r
    {
        let mut plain = q.endpoint.clone();
        if plain.set_scheme("http").is_ok() {
            let second = f(plain, q.cred).await;
            if !matches!(second, Err(FetchError::Network(_))) {
                r = second;
            }
        }
    }
    if let Err(FetchError::Network(_)) = &r {
        for m in q.mirrors {
            if let Ok(v) = f(m.clone(), None).await {
                return Ok(v);
            }
        }
    }
    r
}

#[derive(Deserialize)]
struct TagList {
    #[serde(default)]
    tags: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct TokenReply {
    #[serde(default)]
    token: Option<String>,
    #[serde(default)]
    access_token: Option<String>,
}

/// 对同一个镜像的一组请求：第一次被要求认证时按仓库要求的方式取得 Authorization，之后的请求都带上。
struct Session<'a> {
    http: &'a dyn RegistryHttp,
    base: &'a Url,
    path: &'a str,
    cred: Option<&'a Credential>,
    auth: Option<String>,
    challenged: bool,
}

impl<'a> Session<'a> {
    fn new(
        http: &'a dyn RegistryHttp,
        base: &'a Url,
        path: &'a str,
        cred: Option<&'a Credential>,
    ) -> Self {
        let auth = match cred {
            Some(Credential::Token(t)) => Some(format!("Bearer {t}")),
            _ => None,
        };
        Session {
            http,
            base,
            path,
            cred,
            auth,
            challenged: false,
        }
    }

    fn rejected(&self) -> FetchError {
        if self.cred.is_some() {
            FetchError::Denied
        } else {
            FetchError::NeedLogin
        }
    }

    async fn send(
        &mut self,
        method: Method,
        url: &Url,
        accept: Option<&str>,
    ) -> Result<HttpReply, FetchError> {
        loop {
            let mut headers = HeaderMap::new();
            if let Some(a) = &self.auth {
                headers.insert(
                    AUTHORIZATION,
                    HeaderValue::from_str(a).map_err(|e| FetchError::Bad(e.to_string()))?,
                );
            }
            if let Some(a) = accept {
                headers.insert(
                    ACCEPT,
                    HeaderValue::from_str(a).map_err(|e| FetchError::Bad(e.to_string()))?,
                );
            }
            let resp = self.http.send(method.clone(), url, headers, None).await?;
            match resp.status {
                s if s.is_success() => return Ok(resp),
                StatusCode::UNAUTHORIZED if !self.challenged => {
                    self.challenged = true;
                    let ch = resp
                        .headers()
                        .get(WWW_AUTHENTICATE)
                        .and_then(|v| v.to_str().ok())
                        .and_then(parse_challenge)
                        .ok_or_else(|| self.rejected())?;
                    self.auth =
                        Some(authorize(self.http, self.base, self.path, &ch, self.cred).await?);
                }
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => return Err(self.rejected()),
                StatusCode::NOT_FOUND => return Err(FetchError::NotFound),
                s => return Err(FetchError::Bad(format!("HTTP {s}"))),
            }
        }
    }
}

async fn fetch_tags(
    http: &dyn RegistryHttp,
    base: Url,
    path: &str,
    cred: Option<&Credential>,
) -> Result<Vec<String>, FetchError> {
    let mut url = base
        .join(&format!("v2/{path}/tags/list"))
        .map_err(|e| FetchError::Bad(e.to_string()))?;
    url.query_pairs_mut().append_pair("n", PAGE_SIZE);
    let mut s = Session::new(http, &base, path, cred);
    let mut tags = Vec::new();
    for _ in 0..MAX_PAGES {
        let resp = s.send(Method::GET, &url, None).await?;
        let next = resp
            .headers()
            .get(LINK)
            .and_then(|v| v.to_str().ok())
            .and_then(next_link)
            .and_then(|l| url.join(l).ok());
        let page: TagList = resp.json()?;
        tags.extend(page.tags.unwrap_or_default());
        match next {
            Some(n) if same_origin(&n, &url) && tags.len() < MAX_TAGS => url = n,
            _ => break,
        }
    }
    tags.truncate(MAX_TAGS);
    Ok(tags)
}

async fn fetch_digest(
    http: &dyn RegistryHttp,
    base: Url,
    path: &str,
    tag: &str,
    cred: Option<&Credential>,
) -> Result<String, FetchError> {
    let url = base
        .join(&format!("v2/{path}/manifests/{tag}"))
        .map_err(|e| FetchError::Bad(e.to_string()))?;
    let mut s = Session::new(http, &base, path, cred);
    // HEAD 不算 Docker Hub 的拉取次数；有的仓库 HEAD 不返回摘要，再取清单内容自己算。
    let head = s.send(Method::HEAD, &url, Some(MANIFEST_TYPES)).await?;
    if let Some(d) = content_digest(head.headers()) {
        return Ok(d);
    }
    let resp = s.send(Method::GET, &url, Some(MANIFEST_TYPES)).await?;
    if let Some(d) = content_digest(resp.headers()) {
        return Ok(d);
    }
    Ok(sha256_digest(&resp.body))
}

fn content_digest(h: &HeaderMap) -> Option<String> {
    let d = h
        .get(DIGEST_HEADER)?
        .to_str()
        .ok()?
        .trim()
        .to_ascii_lowercase();
    let hex = d.strip_prefix("sha256:")?;
    (hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit())).then_some(d)
}

fn sha256_digest(data: &[u8]) -> String {
    let hex: String = Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    format!("sha256:{hex}")
}

/// 按仓库要求的方式取得 Authorization 头的值。认证地址不是 https、也不和仓库同一个地址时不发送凭据。
async fn authorize(
    http: &dyn RegistryHttp,
    base: &Url,
    path: &str,
    ch: &Challenge,
    cred: Option<&Credential>,
) -> Result<String, FetchError> {
    let rejected = || {
        if cred.is_some() {
            FetchError::Denied
        } else {
            FetchError::NeedLogin
        }
    };
    let (realm, service) = match ch {
        Challenge::Basic => {
            return match cred {
                Some(Credential::Basic { user, pass }) => Ok(basic(user, pass)),
                _ => Err(rejected()),
            };
        }
        Challenge::Bearer { realm, service } => (realm, service.as_deref().unwrap_or_default()),
    };
    let realm = base
        .join(realm)
        .map_err(|e| FetchError::Bad(e.to_string()))?;
    let trusted = realm.scheme() == "https" || same_origin(&realm, base);
    let scope = format!("repository:{path}:pull");
    let mut get = realm.clone();
    {
        let mut q = get.query_pairs_mut();
        if !service.is_empty() {
            q.append_pair("service", service);
        }
        q.append_pair("scope", &scope);
    }
    let mut headers = HeaderMap::new();
    let (method, url, body) = match cred.filter(|_| trusted) {
        None => (Method::GET, get, None),
        Some(Credential::Basic { user, pass }) => {
            headers.insert(
                AUTHORIZATION,
                HeaderValue::from_str(&basic(user, pass))
                    .map_err(|e| FetchError::Bad(e.to_string()))?,
            );
            (Method::GET, get, None)
        }
        Some(Credential::Identity(token)) => {
            headers.insert(
                CONTENT_TYPE,
                HeaderValue::from_static("application/x-www-form-urlencoded"),
            );
            let body = form(&[
                ("grant_type", "refresh_token"),
                ("refresh_token", token),
                ("service", service),
                ("scope", &scope),
                ("client_id", "rain-term"),
            ])
            .into_bytes();
            (Method::POST, realm, Some(body))
        }
        Some(Credential::Token(_)) => return Err(rejected()),
    };
    let resp = http.send(method, &url, headers, body).await?;
    match resp.status {
        s if s.is_success() => {}
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => return Err(rejected()),
        s => return Err(FetchError::Bad(format!("HTTP {s}"))),
    }
    let reply: TokenReply = resp.json()?;
    reply
        .token
        .or(reply.access_token)
        .filter(|t| !t.is_empty())
        .map(|t| format!("Bearer {t}"))
        .ok_or_else(|| FetchError::Bad("token".into()))
}

fn basic(user: &str, pass: &str) -> String {
    let raw = format!("{user}:{pass}");
    format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(raw)
    )
}

fn form(pairs: &[(&str, &str)]) -> String {
    let mut u = Url::parse("http://form/").expect("固定的地址");
    u.query_pairs_mut().extend_pairs(pairs);
    u.query().unwrap_or_default().to_string()
}

fn same_origin(a: &Url, b: &Url) -> bool {
    a.host_str() == b.host_str() && a.port_or_known_default() == b.port_or_known_default()
}

fn network(e: reqwest::Error) -> FetchError {
    FetchError::Network(describe(&e.without_url()))
}

/// reqwest 的错误本身只说“发送请求失败”，把底层原因接在后面。
fn describe(e: &reqwest::Error) -> String {
    let mut text = e.to_string();
    let mut source = e.source();
    while let Some(s) = source {
        let s_text = s.to_string();
        if !text.contains(&s_text) {
            text.push_str(": ");
            text.push_str(&s_text);
        }
        source = s.source();
    }
    text
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;

    #[test]
    fn parses_image_names() {
        let p = |s: &str| {
            let n = ImageName::parse(s).unwrap();
            (n.repo, n.registry, n.path)
        };
        let t = |a: &str, b: &str, c: &str| (a.to_string(), b.to_string(), c.to_string());
        assert_eq!(p("redis"), t("redis", "docker.io", "library/redis"));
        assert_eq!(p("redis:7.4"), t("redis", "docker.io", "library/redis"));
        assert_eq!(
            p("bitnami/redis"),
            t("bitnami/redis", "docker.io", "bitnami/redis")
        );
        assert_eq!(
            p("docker.io/redis"),
            t("docker.io/redis", "docker.io", "library/redis")
        );
        assert_eq!(
            p("index.docker.io/library/redis"),
            t(
                "index.docker.io/library/redis",
                "docker.io",
                "library/redis"
            )
        );
        assert_eq!(
            p("ghcr.io/owner/app"),
            t("ghcr.io/owner/app", "ghcr.io", "owner/app")
        );
        assert_eq!(
            p("harbor.local:5000/team/app:v2"),
            t(
                "harbor.local:5000/team/app",
                "harbor.local:5000",
                "team/app"
            )
        );
        assert_eq!(p("localhost/app"), t("localhost/app", "localhost", "app"));
        assert!(ImageName::parse("redis@sha256:0123456789abcdef0123456789abcdef").is_none());
        assert!(ImageName::parse("Bad Image").is_none());
        assert!(ImageName::parse("").is_none());

        assert_eq!(
            ImageName::parse("redis")
                .unwrap()
                .endpoint()
                .unwrap()
                .as_str(),
            "https://registry-1.docker.io/"
        );
        assert_eq!(
            ImageName::parse("harbor.local:5000/a")
                .unwrap()
                .endpoint()
                .unwrap()
                .as_str(),
            "https://harbor.local:5000/"
        );
    }

    #[test]
    fn finds_credentials() {
        let b64 = |s: &str| base64::engine::general_purpose::STANDARD.encode(s);
        let config = serde_json::json!({
            "auths": {
                "https://index.docker.io/v1/": { "auth": b64("hub:pw") },
                "harbor.local:5000": { "username": "u", "password": "p" },
                "https://acr.example.com/v2/": { "auth": b64("00000000-0000:"), "identitytoken": "refresh" },
                "tok.example.com": { "registrytoken": "rt" },
                "empty.example.com": {}
            },
            "credHelpers": { "xxx.ecr.aws": "ecr-login", "bad.example.com": "x;rm" }
        })
        .to_string();
        let basic = |u: &str, p: &str| Credential::Basic {
            user: u.into(),
            pass: p.into(),
        };
        let find = |r: &str| find_credential(&config, r);
        assert_eq!(find("docker.io").stored, Some(basic("hub", "pw")));
        assert_eq!(find("harbor.local:5000").stored, Some(basic("u", "p")));
        assert_eq!(
            find("acr.example.com").stored,
            Some(Credential::Identity("refresh".into()))
        );
        assert_eq!(
            find("tok.example.com").stored,
            Some(Credential::Token("rt".into()))
        );
        assert_eq!(find("empty.example.com"), Lookup::default());
        assert_eq!(find("ghcr.io"), Lookup::default());
        assert_eq!(find("xxx.ecr.aws").helper.as_deref(), Some("ecr-login"));
        assert_eq!(
            find("bad.example.com").helper,
            None,
            "名字不合法的凭据助手不用"
        );

        let with_store = serde_json::json!({
            "auths": { "ghcr.io": {} },
            "credsStore": "pass",
            "credHelpers": { "ghcr.io": "gh" }
        })
        .to_string();
        assert_eq!(
            find_credential(&with_store, "ghcr.io").helper.as_deref(),
            Some("gh"),
            "credHelpers 优先"
        );
        assert_eq!(
            find_credential(&with_store, "docker.io").helper.as_deref(),
            Some("pass")
        );
        assert_eq!(find_credential("not json", "docker.io"), Lookup::default());

        assert_eq!(
            logged_in(&config),
            vec![
                "acr.example.com",
                "bad.example.com",
                "docker.io",
                "harbor.local:5000",
                "tok.example.com",
                "xxx.ecr.aws"
            ],
            "没有凭据的空项不算"
        );
        assert_eq!(logged_in(&with_store), vec!["ghcr.io"]);
        assert!(logged_in("").is_empty());

        assert_eq!(helper_key("docker.io"), "https://index.docker.io/v1/");
        assert_eq!(helper_key("ghcr.io"), "ghcr.io");
        assert!(valid_helper("desktop.exe"));
        assert!(valid_helper("ecr-login"));
        assert!(!valid_helper("-x"));
        assert!(!valid_helper("a b"));
        assert!(!valid_helper("a$(id)"));

        assert_eq!(
            parse_helper_output(r#"{"ServerURL":"ghcr.io","Username":"me","Secret":"s"}"#),
            Some(basic("me", "s"))
        );
        assert_eq!(
            parse_helper_output(r#"{"Username":"<token>","Secret":"refresh"}"#),
            Some(Credential::Identity("refresh".into()))
        );
        assert_eq!(
            parse_helper_output("credentials not found in native keychain"),
            None
        );
        assert_eq!(
            parse_helper_output("time=now level=info\n{\"Username\":\"AWS\",\"Secret\":\"tok\"}\n"),
            Some(basic("AWS", "tok")),
            "JSON 前后的日志不影响解析"
        );
        assert_eq!(
            format!("{:?}", basic("me", "secret")),
            "Basic(me)",
            "日志里不出现密码"
        );
    }

    #[test]
    fn insecure_registries() {
        let d = DaemonRegistry::parse(
            r#"{"InsecureRegistryCIDRs":["127.0.0.0/8","10.1.0.0/16","fd00::/8"],
                "IndexConfigs":{"docker.io":{"Secure":true},"harbor:5000":{"Secure":false}},
                "Mirrors":["https://mirror.example.com","ftp://bad"]}"#,
        );
        assert!(d.insecure("harbor:5000"));
        assert!(d.insecure("10.1.2.3:5000"));
        assert!(d.insecure("[fd00::1]:5000"));
        assert!(d.insecure("localhost:5000"));
        assert!(d.insecure("127.0.0.1"));
        assert!(!d.insecure("10.2.0.1"));
        assert!(!d.insecure("docker.io"));
        assert!(!d.insecure("ghcr.io"));
        assert_eq!(
            d.mirrors.iter().map(Url::as_str).collect::<Vec<_>>(),
            vec!["https://mirror.example.com/"]
        );
        assert!(DaemonRegistry::parse("").mirrors.is_empty());
    }

    #[test]
    fn parses_headers() {
        assert_eq!(
            parse_challenge(
                r#"Bearer realm="https://auth.docker.io/token",service="registry.docker.io",scope="repository:library/redis:pull,push""#
            ),
            Some(Challenge::Bearer {
                realm: "https://auth.docker.io/token".into(),
                service: Some("registry.docker.io".into()),
            })
        );
        assert_eq!(
            parse_challenge(r#"bearer Realm=https://h/t, error="insufficient_scope""#),
            Some(Challenge::Bearer {
                realm: "https://h/t".into(),
                service: None,
            })
        );
        assert_eq!(
            parse_challenge(r#"Basic realm="Registry""#),
            Some(Challenge::Basic)
        );
        assert_eq!(parse_challenge("Bearer service=x"), None, "没有 realm");
        assert_eq!(parse_challenge("Negotiate"), None);

        assert_eq!(
            next_link(r#"</v2/library/redis/tags/list?last=7.4&n=1000>; rel="next""#),
            Some("/v2/library/redis/tags/list?last=7.4&n=1000")
        );
        assert_eq!(
            next_link(r#"<https://a/prev>; rel="prev", <https://a/next>; rel=next"#),
            Some("https://a/next")
        );
        assert_eq!(next_link(r#"<https://a/x>; rel="prev""#), None);
    }

    #[test]
    fn parses_curl_output() {
        let ok = concat!(
            "#rain-headers\n",
            "HTTP/1.1 200 OK\r\n",
            "Content-Type: application/json\r\n",
            "Link: </v2/a/tags/list?last=b>; rel=\"next\"\r\n",
            "\r\n",
            "#rain-body\n",
            "{\"tags\":[\"a\"]}\n",
        );
        let r = parse_curl_output(ok).unwrap();
        assert_eq!(r.status, StatusCode::OK);
        assert_eq!(
            r.headers.get(LINK).and_then(|v| v.to_str().ok()),
            Some("</v2/a/tags/list?last=b>; rel=\"next\"")
        );
        assert_eq!(r.body, b"{\"tags\":[\"a\"]}\n");

        assert_eq!(
            parse_curl_output("#nocurl\n"),
            Err(FetchError::Network("curl not found".into()))
        );
        assert_eq!(
            parse_curl_output("#error\ncurl: (6) Could not resolve host\n"),
            Err(FetchError::Network(
                "curl: (6) Could not resolve host".into()
            ))
        );

        let script = curl_script(
            "GET",
            "https://example.com/v2/",
            &[("Authorization".into(), "Basic abc".into())],
            None,
            true,
            10,
            "rain-term/test",
        );
        assert!(script.contains("curl -sS"));
        assert!(script.contains(" -k"));
        assert!(script.contains("'Authorization: Basic abc'"));
        assert!(script.contains("'https://example.com/v2/'"));
        assert!(script.contains("#nocurl"));
    }

    #[derive(Debug, Clone)]
    struct Req {
        method: String,
        target: String,
        auth: Option<String>,
        body: String,
    }

    type Reply = (u16, Vec<(&'static str, String)>, String);
    type Handler = Arc<dyn Fn(&Req, u16) -> Reply + Send + Sync>;

    /// 只够测试用的 HTTP 服务：每个连接处理一个请求；收到的不是 HTTP（如 TLS 握手）时直接断开。
    async fn serve(handler: Handler) -> (u16, Arc<Mutex<Vec<Req>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let log: Arc<Mutex<Vec<Req>>> = Arc::default();
        let seen = log.clone();
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let (handler, seen) = (handler.clone(), seen.clone());
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut chunk = [0u8; 4096];
                    let head_end = loop {
                        let Ok(n) = sock.read(&mut chunk).await else {
                            return;
                        };
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&chunk[..n]);
                        if !buf[0].is_ascii_uppercase() {
                            return;
                        }
                        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            break i + 4;
                        }
                    };
                    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
                    let mut lines = head.lines();
                    let mut first = lines.next().unwrap_or_default().split(' ');
                    let (method, target) = (
                        first.next().unwrap_or_default(),
                        first.next().unwrap_or_default(),
                    );
                    let header = |name: &str| {
                        head.lines().find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.eq_ignore_ascii_case(name).then(|| v.trim().to_string())
                        })
                    };
                    let len: usize = header("content-length")
                        .and_then(|v| v.parse().ok())
                        .unwrap_or(0);
                    while buf.len() < head_end + len {
                        let Ok(n) = sock.read(&mut chunk).await else {
                            return;
                        };
                        if n == 0 {
                            break;
                        }
                        buf.extend_from_slice(&chunk[..n]);
                    }
                    let req = Req {
                        method: method.to_string(),
                        target: target.to_string(),
                        auth: header("authorization"),
                        body: String::from_utf8_lossy(&buf[head_end..]).to_string(),
                    };
                    seen.lock().unwrap().push(req.clone());
                    let (code, headers, body) = handler(&req, port);
                    let mut out = format!(
                        "HTTP/1.1 {code} X\r\nContent-Length: {}\r\nConnection: close\r\n",
                        body.len()
                    );
                    for (k, v) in headers {
                        out.push_str(&format!("{k}: {v}\r\n"));
                    }
                    out.push_str("\r\n");
                    out.push_str(&body);
                    let _ = sock.write_all(out.as_bytes()).await;
                    let _ = sock.shutdown().await;
                });
            }
        });
        (port, log)
    }

    fn http() -> Client {
        Client::builder().no_proxy().build().unwrap()
    }

    fn query<'a>(http: &'a Client, endpoint: &str, cred: Option<&'a Credential>) -> Query<'a> {
        Query {
            http,
            path: "library/redis",
            endpoint: Url::parse(endpoint).unwrap(),
            plain_fallback: false,
            mirrors: &[],
            cred,
        }
    }

    fn tags(list: &[&str]) -> String {
        serde_json::json!({ "name": "library/redis", "tags": list }).to_string()
    }

    /// Bearer 认证的仓库：/token 发 token，有 token 才能列出版本，分两页返回。
    fn bearer_registry(expect_basic: Option<&'static str>) -> Handler {
        Arc::new(move |r: &Req, port| {
            let path = r.target.split('?').next().unwrap_or_default();
            if path == "/token" {
                if r.method == "POST" {
                    return if r.body.contains("refresh_token=refresh") {
                        (200, vec![], r#"{"access_token":"t2"}"#.into())
                    } else {
                        (401, vec![], String::new())
                    };
                }
                return match (expect_basic, &r.auth) {
                    (Some(want), Some(got)) if got == want => {
                        (200, vec![], r#"{"token":"t1"}"#.into())
                    }
                    (Some(_), _) => (401, vec![], String::new()),
                    (None, _) => (200, vec![], r#"{"token":"t1"}"#.into()),
                };
            }
            let ok = matches!(r.auth.as_deref(), Some("Bearer t1" | "Bearer t2"));
            if !ok {
                let challenge = format!(
                    r#"Bearer realm="http://127.0.0.1:{port}/token",service="reg",scope="repository:library/redis:pull""#
                );
                return (401, vec![("WWW-Authenticate", challenge)], String::new());
            }
            if r.target.contains("last=b") {
                (200, vec![], tags(&["c"]))
            } else {
                let link = "</v2/library/redis/tags/list?last=b&n=1000>; rel=\"next\"".to_string();
                (200, vec![("Link", link)], tags(&["a", "b"]))
            }
        })
    }

    #[tokio::test]
    async fn anonymous_bearer_with_pages() {
        let (port, log) = serve(bearer_registry(None)).await;
        let http = http();
        let got = list_tags(&query(&http, &format!("http://127.0.0.1:{port}/"), None)).await;
        assert_eq!(got.unwrap(), vec!["a", "b", "c"]);
        let log = log.lock().unwrap();
        let token = log.iter().find(|r| r.target.starts_with("/token")).unwrap();
        assert!(token.target.contains("service=reg"));
        assert!(
            token
                .target
                .contains("scope=repository%3Alibrary%2Fredis%3Apull")
        );
        assert_eq!(token.auth, None);
        assert!(
            log[0]
                .target
                .ends_with("/v2/library/redis/tags/list?n=1000")
        );
    }

    #[tokio::test]
    async fn bearer_with_credentials() {
        let want = "Basic dTpw";
        let (port, log) = serve(bearer_registry(Some(want))).await;
        let http = http();
        let endpoint = format!("http://127.0.0.1:{port}/");
        let good = Credential::Basic {
            user: "u".into(),
            pass: "p".into(),
        };
        assert_eq!(
            list_tags(&query(&http, &endpoint, Some(&good)))
                .await
                .unwrap()
                .len(),
            3
        );
        assert!(
            log.lock()
                .unwrap()
                .iter()
                .any(|r| r.auth.as_deref() == Some(want))
        );

        let bad = Credential::Basic {
            user: "u".into(),
            pass: "wrong".into(),
        };
        assert_eq!(
            list_tags(&query(&http, &endpoint, Some(&bad))).await,
            Err(FetchError::Denied)
        );

        let identity = Credential::Identity("refresh".into());
        assert_eq!(
            list_tags(&query(&http, &endpoint, Some(&identity)))
                .await
                .unwrap()
                .len(),
            3
        );
        let post = log
            .lock()
            .unwrap()
            .iter()
            .find(|r| r.method == "POST")
            .cloned()
            .unwrap();
        assert!(post.body.contains("grant_type=refresh_token"));
        assert!(
            post.body
                .contains("scope=repository%3Alibrary%2Fredis%3Apull")
        );
    }

    #[tokio::test]
    async fn basic_and_errors() {
        let (port, _) = serve(Arc::new(|r: &Req, _| {
            if r.target.starts_with("/v2/missing/") {
                return (404, vec![], String::new());
            }
            if r.auth.as_deref() == Some("Basic dTpw") {
                (200, vec![], tags(&["1.0"]))
            } else {
                (
                    401,
                    vec![("WWW-Authenticate", r#"Basic realm="r""#.into())],
                    String::new(),
                )
            }
        }))
        .await;
        let http = http();
        let endpoint = format!("http://127.0.0.1:{port}/");
        let cred = Credential::Basic {
            user: "u".into(),
            pass: "p".into(),
        };
        assert_eq!(
            list_tags(&query(&http, &endpoint, Some(&cred)))
                .await
                .unwrap(),
            vec!["1.0"]
        );
        assert_eq!(
            list_tags(&query(&http, &endpoint, None)).await,
            Err(FetchError::NeedLogin)
        );
        let mut q = query(&http, &endpoint, None);
        q.path = "missing/app";
        assert_eq!(list_tags(&q).await, Err(FetchError::NotFound));
    }

    #[tokio::test]
    async fn credentials_not_sent_to_other_plain_realm() {
        let (auth_port, auth_log) = serve(Arc::new(|_: &Req, _| {
            (200, vec![], r#"{"token":"t1"}"#.into())
        }))
        .await;
        let (port, _) = serve(Arc::new(move |r: &Req, _| {
            if r.auth.as_deref() == Some("Bearer t1") {
                (200, vec![], tags(&["x"]))
            } else {
                let challenge = format!(r#"Bearer realm="http://127.0.0.1:{auth_port}/token""#);
                (401, vec![("WWW-Authenticate", challenge)], String::new())
            }
        }))
        .await;
        let http = http();
        let cred = Credential::Basic {
            user: "u".into(),
            pass: "p".into(),
        };
        let got = list_tags(&query(
            &http,
            &format!("http://127.0.0.1:{port}/"),
            Some(&cred),
        ))
        .await;
        assert_eq!(got.unwrap(), vec!["x"]);
        assert_eq!(
            auth_log.lock().unwrap()[0].auth,
            None,
            "认证地址是别处的 http，不发送凭据"
        );
    }

    #[tokio::test]
    async fn manifest_digests() {
        let digest = format!("sha256:{}", "AB".repeat(32));
        let reply = digest.clone();
        let (port, log) = serve(Arc::new(move |r: &Req, port| {
            if r.target.starts_with("/token") {
                return (200, vec![], r#"{"token":"t1"}"#.into());
            }
            if r.auth.as_deref() != Some("Bearer t1") {
                let challenge = format!(r#"Bearer realm="http://127.0.0.1:{port}/token""#);
                return (401, vec![("WWW-Authenticate", challenge)], String::new());
            }
            match r.target.as_str() {
                "/v2/library/redis/manifests/7" => (
                    200,
                    vec![("Docker-Content-Digest", reply.clone())],
                    String::new(),
                ),
                "/v2/library/redis/manifests/plain" if r.method == "HEAD" => {
                    (200, vec![], String::new())
                }
                "/v2/library/redis/manifests/plain" => (200, vec![], "{}".into()),
                _ => (404, vec![], String::new()),
            }
        }))
        .await;
        let http = http();
        let q = query(&http, &format!("http://127.0.0.1:{port}/"), None);
        assert_eq!(
            manifest_digest(&q, "7").await.unwrap(),
            digest.to_ascii_lowercase()
        );
        assert!(
            log.lock()
                .unwrap()
                .iter()
                .all(|r| r.method != "GET" || r.target.starts_with("/token")),
            "有摘要时只用 HEAD"
        );
        assert_eq!(
            manifest_digest(&q, "plain").await.unwrap(),
            "sha256:44136fa355b3678a1146ad16f7e8649e94fb4fc21fe77e8310c060f61caaff8a",
            "HEAD 没有摘要时取清单内容自己算"
        );
        assert_eq!(
            manifest_digest(&q, "missing").await,
            Err(FetchError::NotFound)
        );
    }

    #[tokio::test]
    async fn falls_back_to_http_and_mirrors() {
        let (port, _) = serve(Arc::new(|_: &Req, _| (200, vec![], tags(&["7"])))).await;
        let http = http();
        let mut q = query(&http, &format!("https://127.0.0.1:{port}/"), None);
        assert!(
            matches!(list_tags(&q).await, Err(FetchError::Network(_))),
            "安全仓库不改用 http"
        );
        q.plain_fallback = true;
        assert_eq!(list_tags(&q).await.unwrap(), vec!["7"]);

        let closed = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let dead = closed.local_addr().unwrap().port();
        drop(closed);
        let mirrors = [Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap()];
        let mut q = query(&http, &format!("http://127.0.0.1:{dead}/"), None);
        q.mirrors = &mirrors;
        assert_eq!(list_tags(&q).await.unwrap(), vec!["7"]);
    }
}
