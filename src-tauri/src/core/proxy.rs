//! 出站代理客户端：经 SOCKS5 或 HTTP CONNECT 代理连到目标地址，SSH 和远程桌面在它返回的 TCP 连接上继续握手。
//! SOCKS5 把域名交给代理解析；HTTP 代理用 Basic 认证。

use std::fmt;
use std::io;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::time::Duration;

use base64::Engine;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::i18n::Msg;
use crate::util::join_host_port;

const VERSION: u8 = 0x05;
const METHOD_NONE: u8 = 0x00;
const METHOD_USER_PASS: u8 = 0x02;
const METHOD_NO_ACCEPTABLE: u8 = 0xFF;
const USER_PASS_VERSION: u8 = 0x01;
const CMD_CONNECT: u8 = 0x01;
const ATYP_IPV4: u8 = 0x01;
const ATYP_DOMAIN: u8 = 0x03;
const ATYP_IPV6: u8 = 0x04;
/// HTTP 代理响应头的长度上限，超过时当作无法识别的响应。
const MAX_HTTP_HEADER: usize = 8 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProxyKind {
    Socks5,
    Http,
}

impl ProxyKind {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "socks5" => Some(ProxyKind::Socks5),
            "http" => Some(ProxyKind::Http),
            _ => None,
        }
    }
}

/// 一个代理服务器；user 为空表示不认证。
#[derive(Clone, PartialEq, Eq)]
pub struct Proxy {
    pub kind: ProxyKind,
    pub host: String,
    pub port: u16,
    pub user: String,
    pub pass: String,
}

impl fmt::Debug for Proxy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Proxy")
            .field("kind", &self.kind)
            .field("addr", &self.addr())
            .field("user", &self.user)
            .finish_non_exhaustive()
    }
}

/// 握手失败的原因，由 [`Proxy::connect`] 转成带代理地址的消息。
enum Fail {
    Io(io::Error),
    /// 代理要求认证，但没有设置用户名。
    AuthRequired,
    AuthFailed,
    /// 代理连不上目标，参数是原因。
    Rejected(Msg),
    BadResponse,
}

impl From<io::Error> for Fail {
    fn from(e: io::Error) -> Self {
        Fail::Io(e)
    }
}

impl Proxy {
    /// host:port，IPv6 地址加方括号。
    pub fn addr(&self) -> String {
        join_host_port(&self.host, self.port)
    }

    /// 给 reqwest 用的代理地址：socks5h://（由代理解析域名）或 http://，用户名密码做百分号编码。
    pub fn url(&self) -> String {
        let scheme = match self.kind {
            ProxyKind::Socks5 => "socks5h",
            ProxyKind::Http => "http",
        };
        let auth = if self.user.is_empty() {
            String::new()
        } else {
            format!(
                "{}:{}@",
                encode_userinfo(&self.user),
                encode_userinfo(&self.pass)
            )
        };
        format!("{scheme}://{auth}{}", self.addr())
    }

    /// 连接代理并请求它连到 host:port，返回可以直接收发目标数据的 TCP 连接。timeout 包括连接代理和握手。
    pub async fn connect(
        &self,
        host: &str,
        port: u16,
        timeout: Duration,
    ) -> Result<TcpStream, Msg> {
        let proxy = self.addr();
        let addr = join_host_port(host, port);
        let dial = async {
            let mut tcp = TcpStream::connect((self.host.as_str(), self.port))
                .await
                .map_err(|e| {
                    msg!("err.proxy.connectFailed", "连接代理 {proxy} 失败", proxy).with_cause(e)
                })?;
            let _ = tcp.set_nodelay(true);
            self.handshake(&mut tcp, host, port)
                .await
                .map_err(|f| self.describe(f, &addr))?;
            Ok(tcp)
        };
        match tokio::time::timeout(timeout, dial).await {
            Ok(r) => r,
            Err(_) => Err(msg!(
                "err.proxy.timeout",
                "经代理 {proxy} 连接 {addr} 超时",
                proxy,
                addr
            )),
        }
    }

    async fn handshake<S>(&self, s: &mut S, host: &str, port: u16) -> Result<(), Fail>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        match self.kind {
            ProxyKind::Socks5 => socks5(s, &self.user, &self.pass, host, port).await,
            ProxyKind::Http => http_connect(s, &self.user, &self.pass, host, port).await,
        }
    }

    fn describe(&self, f: Fail, addr: &str) -> Msg {
        let proxy = self.addr();
        match f {
            Fail::Io(e) => msg!(
                "err.proxy.handshakeFailed",
                "与代理 {proxy} 握手失败",
                proxy
            )
            .with_cause(e),
            Fail::AuthRequired => msg!(
                "err.proxy.authRequired",
                "代理 {proxy} 要求用户名和密码",
                proxy
            ),
            Fail::AuthFailed => msg!(
                "err.proxy.authFailed",
                "代理 {proxy} 认证失败，请检查用户名和密码",
                proxy
            ),
            Fail::Rejected(reason) => msg!(
                "err.proxy.rejected",
                "代理 {proxy} 无法连接到 {addr}：{reason}",
                proxy,
                addr,
                reason
            ),
            Fail::BadResponse => msg!(
                "err.proxy.badResponse",
                "代理 {proxy} 的响应无法识别",
                proxy
            ),
        }
    }
}

/// 百分号编码 URL 里的用户名或密码，只保留 RFC 3986 的非保留字符。
fn encode_userinfo(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

async fn socks5<S>(s: &mut S, user: &str, pass: &str, host: &str, port: u16) -> Result<(), Fail>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    if user.is_empty() {
        s.write_all(&[VERSION, 1, METHOD_NONE]).await?;
    } else {
        s.write_all(&[VERSION, 2, METHOD_NONE, METHOD_USER_PASS])
            .await?;
    }
    let mut resp = [0u8; 2];
    s.read_exact(&mut resp).await?;
    if resp[0] != VERSION {
        return Err(Fail::BadResponse);
    }
    match resp[1] {
        METHOD_NONE => {}
        METHOD_USER_PASS if !user.is_empty() => {
            if user.len() > 255 || pass.len() > 255 {
                return Err(Fail::AuthFailed);
            }
            let mut req = vec![USER_PASS_VERSION, user.len() as u8];
            req.extend_from_slice(user.as_bytes());
            req.push(pass.len() as u8);
            req.extend_from_slice(pass.as_bytes());
            s.write_all(&req).await?;
            let mut status = [0u8; 2];
            s.read_exact(&mut status).await?;
            if status[1] != 0x00 {
                return Err(Fail::AuthFailed);
            }
        }
        METHOD_NO_ACCEPTABLE if user.is_empty() => return Err(Fail::AuthRequired),
        METHOD_NO_ACCEPTABLE => return Err(Fail::AuthFailed),
        _ => return Err(Fail::BadResponse),
    }

    let mut req = vec![VERSION, CMD_CONNECT, 0x00];
    if let Ok(ip) = host.parse::<Ipv4Addr>() {
        req.push(ATYP_IPV4);
        req.extend_from_slice(&ip.octets());
    } else if let Ok(ip) = host.trim_matches(['[', ']']).parse::<Ipv6Addr>() {
        req.push(ATYP_IPV6);
        req.extend_from_slice(&ip.octets());
    } else {
        if host.is_empty() || host.len() > 255 {
            return Err(Fail::Rejected(socks_reason(0x08)));
        }
        req.push(ATYP_DOMAIN);
        req.push(host.len() as u8);
        req.extend_from_slice(host.as_bytes());
    }
    req.extend_from_slice(&port.to_be_bytes());
    s.write_all(&req).await?;

    let mut hdr = [0u8; 4];
    s.read_exact(&mut hdr).await?;
    if hdr[0] != VERSION {
        return Err(Fail::BadResponse);
    }
    if hdr[1] != 0x00 {
        return Err(Fail::Rejected(socks_reason(hdr[1])));
    }
    // 读掉代理绑定的地址和端口，后面才是目标的数据。
    let bound = match hdr[3] {
        ATYP_IPV4 => 4,
        ATYP_IPV6 => 16,
        ATYP_DOMAIN => {
            let mut n = [0u8; 1];
            s.read_exact(&mut n).await?;
            n[0] as usize
        }
        _ => return Err(Fail::BadResponse),
    };
    let mut rest = vec![0u8; bound + 2];
    s.read_exact(&mut rest).await?;
    Ok(())
}

/// SOCKS5 回复码对应的原因（RFC 1928）。
fn socks_reason(code: u8) -> Msg {
    match code {
        0x01 => msg!("err.proxy.socks.general", "代理服务器内部错误"),
        0x02 => msg!("err.proxy.socks.notAllowed", "代理的规则不允许这个连接"),
        0x03 => msg!("err.proxy.socks.netUnreachable", "网络不可达"),
        0x04 => msg!("err.proxy.socks.hostUnreachable", "主机不可达"),
        0x05 => msg!("err.proxy.socks.refused", "连接被拒绝"),
        0x06 => msg!("err.proxy.socks.ttlExpired", "连接超时"),
        0x07 => msg!("err.proxy.socks.cmdUnsupported", "代理不支持 CONNECT 命令"),
        0x08 => msg!("err.proxy.socks.addrUnsupported", "代理不支持这种地址"),
        _ => {
            let code = format!("0x{code:02X}");
            msg!("err.proxy.socks.code", "错误码 {code}", code)
        }
    }
}

async fn http_connect<S>(
    s: &mut S,
    user: &str,
    pass: &str,
    host: &str,
    port: u16,
) -> Result<(), Fail>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let authority = join_host_port(host.trim_matches(['[', ']']), port);
    let mut req = format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n");
    if !user.is_empty() {
        let token = base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pass}"));
        req.push_str(&format!("Proxy-Authorization: Basic {token}\r\n"));
    }
    req.push_str("\r\n");
    s.write_all(req.as_bytes()).await?;
    s.flush().await?;

    // 逐字节读到空行为止，不能多读：代理之后转发的就是目标服务器的数据（比如 SSH 的版本号）。
    let mut head = Vec::with_capacity(256);
    let mut b = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() >= MAX_HTTP_HEADER {
            return Err(Fail::BadResponse);
        }
        s.read_exact(&mut b).await?;
        head.push(b[0]);
    }
    let text = String::from_utf8_lossy(&head);
    let line = text.lines().next().unwrap_or_default();
    let mut parts = line.splitn(3, ' ');
    let (Some(ver), Some(code)) = (parts.next(), parts.next()) else {
        return Err(Fail::BadResponse);
    };
    let Ok(code) = code.parse::<u16>() else {
        return Err(Fail::BadResponse);
    };
    if !ver.starts_with("HTTP/") {
        return Err(Fail::BadResponse);
    }
    match code {
        200..=299 => Ok(()),
        407 if user.is_empty() => Err(Fail::AuthRequired),
        407 => Err(Fail::AuthFailed),
        _ => {
            let status = line[ver.len()..].trim().to_string();
            Err(Fail::Rejected(msg!(
                "err.proxy.httpStatus",
                "HTTP {status}",
                status
            )))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    fn proxy(kind: ProxyKind, user: &str, pass: &str) -> Proxy {
        Proxy {
            kind,
            host: "127.0.0.1".into(),
            port: 1080,
            user: user.into(),
            pass: pass.into(),
        }
    }

    async fn read_n<S: AsyncRead + Unpin>(s: &mut S, n: usize) -> Vec<u8> {
        let mut b = vec![0u8; n];
        s.read_exact(&mut b).await.unwrap();
        b
    }

    #[tokio::test]
    async fn socks5_with_password_and_domain() {
        let (mut client, mut server) = tokio::io::duplex(1024);
        let srv = tokio::spawn(async move {
            assert_eq!(
                read_n(&mut server, 4).await,
                [VERSION, 2, METHOD_NONE, METHOD_USER_PASS]
            );
            server
                .write_all(&[VERSION, METHOD_USER_PASS])
                .await
                .unwrap();
            assert_eq!(
                read_n(&mut server, 5).await,
                [USER_PASS_VERSION, 1, b'u', 1, b'p']
            );
            server.write_all(&[USER_PASS_VERSION, 0]).await.unwrap();
            assert_eq!(
                read_n(&mut server, 5).await,
                [VERSION, CMD_CONNECT, 0, ATYP_DOMAIN, 8]
            );
            assert_eq!(read_n(&mut server, 8).await, b"host.com");
            assert_eq!(read_n(&mut server, 2).await, 22u16.to_be_bytes());
            server
                .write_all(&[VERSION, 0, 0, ATYP_IPV4, 10, 0, 0, 1, 0x04, 0x38])
                .await
                .unwrap();
            server.write_all(b"SSH-2.0-test\r\n").await.unwrap();
        });
        let p = proxy(ProxyKind::Socks5, "u", "p");
        assert!(p.handshake(&mut client, "host.com", 22).await.is_ok());
        assert_eq!(
            read_n(&mut client, 14).await,
            b"SSH-2.0-test\r\n",
            "握手后的数据原样留给调用方"
        );
        srv.await.unwrap();
    }

    #[tokio::test]
    async fn socks5_without_auth_and_ip_targets() {
        for (host, atyp, len) in [
            ("10.1.2.3", ATYP_IPV4, 4),
            ("::1", ATYP_IPV6, 16),
            ("[::1]", ATYP_IPV6, 16),
        ] {
            let (mut client, mut server) = tokio::io::duplex(1024);
            let srv = tokio::spawn(async move {
                assert_eq!(read_n(&mut server, 3).await, [VERSION, 1, METHOD_NONE]);
                server.write_all(&[VERSION, METHOD_NONE]).await.unwrap();
                let hdr = read_n(&mut server, 4).await;
                assert_eq!(hdr[3], atyp);
                read_n(&mut server, len + 2).await;
                server
                    .write_all(&[VERSION, 0, 0, ATYP_DOMAIN, 1, b'x', 0, 1])
                    .await
                    .unwrap();
            });
            let p = proxy(ProxyKind::Socks5, "", "");
            assert!(p.handshake(&mut client, host, 3389).await.is_ok(), "{host}");
            srv.await.unwrap();
        }
    }

    #[tokio::test]
    async fn socks5_failures() {
        // 要求认证但没有设置用户名。
        let (mut client, mut server) = tokio::io::duplex(1024);
        tokio::spawn(async move {
            read_n(&mut server, 3).await;
            server
                .write_all(&[VERSION, METHOD_NO_ACCEPTABLE])
                .await
                .unwrap();
        });
        let p = proxy(ProxyKind::Socks5, "", "");
        assert!(matches!(
            p.handshake(&mut client, "h", 22).await,
            Err(Fail::AuthRequired)
        ));

        // 密码错误。
        let (mut client, mut server) = tokio::io::duplex(1024);
        tokio::spawn(async move {
            read_n(&mut server, 4).await;
            server
                .write_all(&[VERSION, METHOD_USER_PASS])
                .await
                .unwrap();
            read_n(&mut server, 5).await;
            server.write_all(&[USER_PASS_VERSION, 1]).await.unwrap();
        });
        let p = proxy(ProxyKind::Socks5, "u", "x");
        assert!(matches!(
            p.handshake(&mut client, "h", 22).await,
            Err(Fail::AuthFailed)
        ));

        // 代理连不上目标。
        let (mut client, mut server) = tokio::io::duplex(1024);
        tokio::spawn(async move {
            read_n(&mut server, 3).await;
            server.write_all(&[VERSION, METHOD_NONE]).await.unwrap();
            read_n(&mut server, 4 + 1 + 1 + 2).await;
            server
                .write_all(&[VERSION, 0x05, 0, ATYP_IPV4, 0, 0, 0, 0, 0, 0])
                .await
                .unwrap();
        });
        let p = proxy(ProxyKind::Socks5, "", "");
        match p.handshake(&mut client, "h", 22).await {
            Err(Fail::Rejected(m)) => assert_eq!(m.i18n, "err.proxy.socks.refused"),
            _ => panic!("应当是连接被拒绝"),
        }
    }

    async fn http_case(user: &str, response: &'static [u8]) -> (Result<(), Fail>, String) {
        let (mut client, mut server) = tokio::io::duplex(4096);
        let srv = tokio::spawn(async move {
            let mut req = Vec::new();
            let mut b = [0u8; 1];
            while !req.ends_with(b"\r\n\r\n") {
                server.read_exact(&mut b).await.unwrap();
                req.push(b[0]);
            }
            server.write_all(response).await.unwrap();
            String::from_utf8(req).unwrap()
        });
        let p = proxy(ProxyKind::Http, user, "p:w");
        let r = p.handshake(&mut client, "example.com", 22).await;
        (r, srv.await.unwrap())
    }

    #[tokio::test]
    async fn http_connect_success_keeps_following_bytes() {
        let (mut client, mut server) = tokio::io::duplex(4096);
        tokio::spawn(async move {
            let mut b = [0u8; 1];
            let mut req = Vec::new();
            while !req.ends_with(b"\r\n\r\n") {
                server.read_exact(&mut b).await.unwrap();
                req.push(b[0]);
            }
            server
                .write_all(b"HTTP/1.1 200 Connection established\r\nVia: x\r\n\r\nSSH-2.0-x\r\n")
                .await
                .unwrap();
        });
        let p = proxy(ProxyKind::Http, "", "");
        assert!(p.handshake(&mut client, "example.com", 22).await.is_ok());
        assert_eq!(read_n(&mut client, 11).await, b"SSH-2.0-x\r\n");
    }

    #[tokio::test]
    async fn http_connect_request_and_errors() {
        let (r, req) = http_case("u", b"HTTP/1.1 200 OK\r\n\r\n").await;
        assert!(r.is_ok());
        assert!(req.starts_with("CONNECT example.com:22 HTTP/1.1\r\nHost: example.com:22\r\n"));
        let token = base64::engine::general_purpose::STANDARD.encode("u:p:w");
        assert!(req.contains(&format!("Proxy-Authorization: Basic {token}\r\n")));

        let (r, req) = http_case("", b"HTTP/1.1 407 Proxy Authentication Required\r\n\r\n").await;
        assert!(matches!(r, Err(Fail::AuthRequired)));
        assert!(!req.contains("Proxy-Authorization"), "没有用户名时不带认证");
        let (r, _) = http_case("u", b"HTTP/1.1 407 Proxy Authentication Required\r\n\r\n").await;
        assert!(matches!(r, Err(Fail::AuthFailed)));

        let (r, _) = http_case("", b"HTTP/1.1 502 Bad Gateway\r\n\r\n").await;
        match r {
            Err(Fail::Rejected(m)) => assert_eq!(m.text(), "HTTP 502 Bad Gateway"),
            _ => panic!("应当是 502"),
        }
        let (r, _) = http_case("", b"SSH-2.0-x\r\n\r\n").await;
        assert!(matches!(r, Err(Fail::BadResponse)));
    }

    #[tokio::test]
    async fn http_header_too_long() {
        let (mut client, mut server) = tokio::io::duplex(64 * 1024);
        tokio::spawn(async move {
            let mut b = [0u8; 256];
            let _ = server.read(&mut b).await;
            let junk = vec![b'a'; MAX_HTTP_HEADER + 10];
            let _ = server.write_all(&junk).await;
        });
        let p = proxy(ProxyKind::Http, "", "");
        assert!(matches!(
            p.handshake(&mut client, "h", 22).await,
            Err(Fail::BadResponse)
        ));
    }

    #[tokio::test]
    async fn connect_reports_unreachable_proxy() {
        // 先占一个端口再关掉，连过去会被拒绝。
        let port = {
            let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
            l.local_addr().unwrap().port()
        };
        let mut p = proxy(ProxyKind::Socks5, "", "");
        p.port = port;
        let err = p
            .connect("h", 22, Duration::from_secs(5))
            .await
            .unwrap_err();
        assert_eq!(err.i18n, "err.proxy.connectFailed");
    }

    #[tokio::test]
    async fn connect_through_local_http_proxy() {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut s, _) = l.accept().await.unwrap();
            let mut b = [0u8; 1];
            let mut req = Vec::new();
            while !req.ends_with(b"\r\n\r\n") {
                s.read_exact(&mut b).await.unwrap();
                req.push(b[0]);
            }
            s.write_all(b"HTTP/1.0 200 OK\r\n\r\nhello").await.unwrap();
        });
        let mut p = proxy(ProxyKind::Http, "", "");
        p.port = port;
        let mut s = p
            .connect("example.com", 22, Duration::from_secs(5))
            .await
            .unwrap();
        assert_eq!(read_n(&mut s, 5).await, b"hello");
    }

    #[test]
    fn url_encodes_credentials() {
        let p = proxy(ProxyKind::Socks5, "", "");
        assert_eq!(p.url(), "socks5h://127.0.0.1:1080");
        let mut p = proxy(ProxyKind::Http, "a@b", "p:w/%");
        p.host = "::1".into();
        assert_eq!(p.url(), "http://a%40b:p%3Aw%2F%25@[::1]:1080");
        assert!(!format!("{p:?}").contains("p:w"), "调试输出里没有密码");
    }
}
