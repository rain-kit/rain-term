//! 用进程内的 SSH 服务器端到端测试隧道：本地 / 远程 / 动态转发、跳板机、重连、连接联动。

mod common;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering::SeqCst;
use std::time::Duration;

use rain_term::core::rdp::cert::CertStore;
use rain_term::core::ssh::known_hosts::HostKeyStore;
use rain_term::core::ssh::speed::Limits;
use rain_term::error;
use rain_term::events::NoopSink;
use rain_term::model::tunnel::{SaveTunnelReq, SpeedEvent, Tunnel, TunnelState, TunnelType};
use rain_term::model::{ConnParams, Connection, SaveConnReq, SshParams};
use rain_term::secrets::{MemoryBackend, Secrets};
use rain_term::service::conn::ConnService;
use rain_term::service::hostkey::HostKeyService;
use rain_term::service::traffic::{TrafficService, UsageStore};
use rain_term::service::tunnel::{Tuning, TunnelService};
use rain_term::store::{ConnStore, TunnelStore};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

use common::{PASSWORD, TestServer, USER, echo_server, temp_dir};

struct Fixture {
    svc: Arc<TunnelService>,
    traffic: Arc<TrafficService>,
    conns: Arc<ConnService>,
    host_keys: Arc<HostKeyService>,
    dir: PathBuf,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// trusted 里的服务器指纹预先信任，其他服务器连接时会询问。
fn fixture(trusted: &[&TestServer]) -> Fixture {
    let dir = temp_dir();
    let known = dir.join("known_hosts");
    let store = HostKeyStore::new(known.clone(), vec![]);
    for srv in trusted {
        store
            .add("127.0.0.1", srv.addr.port(), srv.key.public_key())
            .unwrap();
    }
    let host_keys = HostKeyService::new(
        HostKeyStore::new(known, vec![]),
        CertStore::new(dir.join("rdp_known_hosts")),
        Arc::new(NoopSink),
    );
    let conns = Arc::new(ConnService::new(
        ConnStore::new(dir.join("connections.json")),
        Secrets::new(Box::new(MemoryBackend::default())),
        host_keys.clone(),
        Arc::new(NoopSink),
    ));
    let traffic = Arc::new(TrafficService::new(UsageStore::open(
        dir.join("traffic.json"),
    )));
    let svc = TunnelService::with_traffic(
        TunnelStore::new(dir.join("tunnels.json")),
        conns.clone(),
        Arc::new(NoopSink),
        Tuning {
            wait_connected: Duration::from_secs(3),
            keepalive_interval: None,
            min_backoff: Duration::from_millis(100),
            max_backoff: Duration::from_millis(300),
            denied_backoff: Duration::from_millis(100),
            speed: Limits {
                duration: Duration::from_millis(1500),
                warm_up: Duration::from_millis(300),
                max_bytes: u64::MAX,
            },
        },
        Some(traffic.clone()),
    );
    Fixture {
        svc,
        traffic,
        conns,
        host_keys,
        dir,
    }
}

impl Fixture {
    /// 保存一个 SSH 连接，返回连接 ID。
    fn add_conn(&self, name: &str, port: u16, password: &str, jump_id: &str) -> String {
        let conn = Connection {
            name: name.into(),
            params: ConnParams::Ssh(SshParams {
                host: "127.0.0.1".into(),
                port: port as i32,
                user: USER.into(),
                password: password.into(),
                jump_id: jump_id.into(),
                ..Default::default()
            }),
            ..Default::default()
        };
        self.conns
            .save(SaveConnReq {
                conn,
                ..Default::default()
            })
            .unwrap()
            .conn
            .id
    }

    fn set_password(&self, conn_id: &str, password: &str) {
        let mut conn = self.conns.get(conn_id).unwrap().conn;
        if let ConnParams::Ssh(p) = &mut conn.params {
            p.password = password.into();
        }
        self.conns
            .save(SaveConnReq {
                conn,
                ..Default::default()
            })
            .unwrap();
    }

    async fn add(&self, t: Tunnel) -> String {
        self.svc
            .save(SaveTunnelReq {
                tunnel: t,
                ..Default::default()
            })
            .await
            .unwrap()
            .tunnel
            .id
    }

    fn listen_addr(&self, id: &str) -> String {
        self.svc.snapshot_running()[id].listen_addr()
    }

    async fn wait_state(&self, id: &str, want: TunnelState) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let st = self.svc.get(id).unwrap().status;
            if st.state == want {
                return;
            }
            if tokio::time::Instant::now() > deadline {
                panic!(
                    "等待状态 {want:?} 超时，当前 {:?}：{:?}",
                    st.state, st.error
                );
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

fn tunnel(kind: TunnelType, conn_id: &str) -> Tunnel {
    Tunnel {
        name: "test".into(),
        kind,
        conn_id: conn_id.into(),
        listen_host: "127.0.0.1".into(),
        listen_port: 0,
        auto_reconnect: true,
        ..Default::default()
    }
}

fn to_echo(kind: TunnelType, conn_id: &str, echo: SocketAddr) -> Tunnel {
    let mut t = tunnel(kind, conn_id);
    t.target_host = "127.0.0.1".into();
    t.target_port = echo.port() as i32;
    t
}

async fn echo_roundtrip(s: &mut TcpStream, msg: &[u8]) {
    s.write_all(msg).await.unwrap();
    let mut buf = vec![0u8; msg.len()];
    tokio::time::timeout(Duration::from_secs(5), s.read_exact(&mut buf))
        .await
        .expect("读取超时")
        .unwrap();
    assert_eq!(buf, msg);
}

async fn assert_closed(s: &mut TcpStream) {
    let mut buf = [0u8; 1];
    let n = tokio::time::timeout(Duration::from_secs(3), s.read(&mut buf))
        .await
        .expect("连接未关闭");
    assert!(matches!(n, Ok(0) | Err(_)));
}

async fn socks5_connect(
    proxy: &str,
    target: SocketAddr,
    auth: Option<(&str, &str)>,
) -> std::io::Result<TcpStream> {
    let mut s = TcpStream::connect(proxy).await?;
    match auth {
        None => s.write_all(&[5, 1, 0]).await?,
        Some(_) => s.write_all(&[5, 1, 2]).await?,
    }
    let mut r = [0u8; 2];
    s.read_exact(&mut r).await?;
    if let Some((u, p)) = auth {
        assert_eq!(r, [5, 2]);
        let mut req = vec![1, u.len() as u8];
        req.extend_from_slice(u.as_bytes());
        req.push(p.len() as u8);
        req.extend_from_slice(p.as_bytes());
        s.write_all(&req).await?;
        s.read_exact(&mut r).await?;
        if r[1] != 0 {
            return Err(std::io::Error::other("代理认证失败"));
        }
    } else if r != [5, 0] {
        return Err(std::io::Error::other("代理要求认证"));
    }
    let std::net::IpAddr::V4(ip) = target.ip() else {
        unreachable!()
    };
    let mut req = vec![5, 1, 0, 1];
    req.extend_from_slice(&ip.octets());
    req.extend_from_slice(&target.port().to_be_bytes());
    s.write_all(&req).await?;
    let mut rep = [0u8; 10];
    s.read_exact(&mut rep).await?;
    if rep[1] != 0 {
        return Err(std::io::Error::other(format!("SOCKS5 回复 {}", rep[1])));
    }
    Ok(s)
}

#[tokio::test]
async fn local_forward() {
    let srv = TestServer::start().await;
    let echo = echo_server().await;
    let f = fixture(&[&srv]);
    let c = f.add_conn("srv", srv.addr.port(), PASSWORD, "");
    let id = f.add(to_echo(TunnelType::Local, &c, echo)).await;

    f.svc.start(&id).await.unwrap();
    // 不等连上就连本地端口，SSH 连上后再转发。
    let mut s = TcpStream::connect(f.listen_addr(&id)).await.unwrap();
    echo_roundtrip(&mut s, b"hello local").await;
    f.wait_state(&id, TunnelState::Connected).await;
    assert_eq!(f.svc.get(&id).unwrap().active_conns, 1);
    assert_eq!(f.svc.running_count(), (1, 1));

    f.svc.stop(&id).await;
    assert_closed(&mut s).await;
    assert_eq!(f.svc.get(&id).unwrap().status.state, TunnelState::Stopped);
}

#[tokio::test]
async fn restart_rejects_stale_close_and_settles_each_instance_once() {
    let srv = TestServer::start().await;
    let f = fixture(&[&srv]);
    let c = f.add_conn("srv", srv.addr.port(), PASSWORD, "");
    let id = f
        .add(to_echo(TunnelType::Local, &c, echo_server().await))
        .await;

    // 第一个实例在两次采样之间启动和停止。
    f.svc.start(&id).await.unwrap();
    let mut first = TcpStream::connect(f.listen_addr(&id)).await.unwrap();
    echo_roundtrip(&mut first, b"old").await;
    let old = f.svc.connections()[0].conn_id;
    f.svc.stop(&id).await;
    assert_eq!(f.traffic.usage(1).tunnels[&id].total.up, 3);

    f.svc.start(&id).await.unwrap();
    let mut second = TcpStream::connect(f.listen_addr(&id)).await.unwrap();
    echo_roundtrip(&mut second, b"new").await;
    assert_ne!(old, f.svc.connections()[0].conn_id);
    assert_eq!(
        f.svc.close_connection(&id, old).unwrap_err().code,
        error::TUNNEL_CONN_NOT_FOUND.0
    );
    f.traffic.sample();
    echo_roundtrip(&mut second, b"still open").await;
    f.svc.stop_all().await;
    f.traffic.sample();
    f.traffic.flush();

    let usage = f.traffic.usage(1);
    let u = &usage.tunnels[&id];
    assert_eq!((u.total.up, u.total.down), (16, 16));
    assert_eq!(u.days[&usage.today], u.total);
    let reopened = UsageStore::open(f.dir.join("traffic.json"));
    assert_eq!(reopened.view(usage.today, 1).tunnels[&id], *u);

    f.svc.delete(&id).await.unwrap();
    f.traffic.sample();
    f.traffic.flush();
    assert!(f.traffic.usage(1).tunnels.is_empty());
    assert!(
        UsageStore::open(f.dir.join("traffic.json"))
            .view(usage.today, 1)
            .tunnels
            .is_empty()
    );
}

#[tokio::test]
async fn dynamic_socks5_http_and_auth() {
    let srv = TestServer::start().await;
    let echo = echo_server().await;
    let f = fixture(&[&srv]);
    let c = f.add_conn("srv", srv.addr.port(), PASSWORD, "");
    let mut t = tunnel(TunnelType::Dynamic, &c);
    t.enable_http = true;
    let id = f.add(t).await;
    f.svc.start(&id).await.unwrap();
    f.wait_state(&id, TunnelState::Connected).await;
    let proxy = f.listen_addr(&id);

    let mut s = socks5_connect(&proxy, echo, None).await.unwrap();
    echo_roundtrip(&mut s, b"via socks5").await;

    let mut h = TcpStream::connect(&proxy).await.unwrap();
    h.write_all(format!("CONNECT {echo} HTTP/1.1\r\nHost: {echo}\r\n\r\n").as_bytes())
        .await
        .unwrap();
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        let mut b = [0u8; 1];
        h.read_exact(&mut b).await.unwrap();
        head.push(b[0]);
    }
    assert!(
        String::from_utf8_lossy(&head).starts_with("HTTP/1.1 200"),
        "{}",
        String::from_utf8_lossy(&head)
    );
    echo_roundtrip(&mut h, b"via http connect").await;

    let dead = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap()
        .local_addr()
        .unwrap();
    assert!(socks5_connect(&proxy, dead, None).await.is_err());

    // 加上代理认证：运行中的隧道保存后自动重启。
    let mut t = f.svc.get(&id).unwrap().tunnel;
    t.proxy_user = "pu".into();
    t.proxy_pass = "pp".into();
    f.add(t).await;
    f.wait_state(&id, TunnelState::Connected).await;
    let proxy = f.listen_addr(&id);
    assert!(socks5_connect(&proxy, echo, None).await.is_err());
    assert!(
        socks5_connect(&proxy, echo, Some(("pu", "bad")))
            .await
            .is_err()
    );
    let mut s = socks5_connect(&proxy, echo, Some(("pu", "pp")))
        .await
        .unwrap();
    echo_roundtrip(&mut s, b"authed").await;

    // 活动连接可以单独断开。
    let conns = f.svc.connections();
    assert_eq!(conns.len(), 1);
    assert_eq!(conns[0].target, echo.to_string());
    f.svc.close_connection(&id, conns[0].conn_id).unwrap();
    assert_closed(&mut s).await;
    assert_eq!(
        f.svc
            .close_connection(&id, conns[0].conn_id)
            .unwrap_err()
            .code,
        error::TUNNEL_CONN_NOT_FOUND.0
    );
    f.svc.stop_all().await;
}

/// 接受一条连接并发出 total 字节，全部写完后通知。
async fn flood_server(total: usize) -> (SocketAddr, tokio::sync::oneshot::Receiver<()>) {
    let ln = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = ln.local_addr().unwrap();
    let (tx, rx) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let (mut s, _) = ln.accept().await.unwrap();
        s.write_all(&common::pattern(total, 7)).await.unwrap();
        s.shutdown().await.unwrap();
        let _ = tx.send(());
        // 读完对方发来的再关闭，否则没读的数据会让连接被重置。
        let _ = s.read_to_end(&mut Vec::new()).await;
    });
    (addr, rx)
}

/// stuck 对面的数据全部发出、stuck 一直不读时，同一条隧道上的 other 照常收发；之后 stuck 能收全。
async fn assert_not_blocked(
    mut stuck: TcpStream,
    sent: tokio::sync::oneshot::Receiver<()>,
    mut other: TcpStream,
    total: usize,
) {
    const LONG_WAIT: Duration = Duration::from_secs(120);
    tokio::time::timeout(LONG_WAIT, sent)
        .await
        .expect("客户端不读时，数据应先读进缓冲")
        .unwrap();
    // 发出的数据可能还在系统的发送缓冲里，多试一段时间，等它们都到达隧道。
    for _ in 0..20 {
        echo_roundtrip(&mut other, b"not blocked").await;
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let mut got = Vec::new();
    tokio::time::timeout(LONG_WAIT, stuck.read_to_end(&mut got))
        .await
        .expect("恢复读取后应收完")
        .unwrap();
    assert!(got == common::pattern(total, 7), "收到 {} 字节", got.len());
}

#[tokio::test]
async fn unread_connection_does_not_block_others() {
    // 超过 russh 每个 channel 100 条消息的缓冲，原来这时整条隧道都会停住。
    const TOTAL: usize = 12 * 1024 * 1024;
    let srv = TestServer::start().await;
    let echo = echo_server().await;
    let f = fixture(&[&srv]);
    let c = f.add_conn("srv", srv.addr.port(), PASSWORD, "");
    let mut t = tunnel(TunnelType::Dynamic, &c);
    t.enable_http = true;
    let id = f.add(t).await;
    f.svc.start(&id).await.unwrap();
    f.wait_state(&id, TunnelState::Connected).await;
    let proxy = f.listen_addr(&id);

    let (flood, sent) = flood_server(TOTAL).await;
    let stuck = socks5_connect(&proxy, flood, None).await.unwrap();
    let other = socks5_connect(&proxy, echo, None).await.unwrap();
    assert_not_blocked(stuck, sent, other, TOTAL).await;

    // 普通 HTTP 代理请求走另一段转发代码。
    let (flood, sent) = flood_server(TOTAL).await;
    let mut stuck = TcpStream::connect(&proxy).await.unwrap();
    stuck
        .write_all(format!("GET http://{flood}/ HTTP/1.1\r\nHost: {flood}\r\n\r\n").as_bytes())
        .await
        .unwrap();
    let other = socks5_connect(&proxy, echo, None).await.unwrap();
    assert_not_blocked(stuck, sent, other, TOTAL).await;
    f.svc.stop(&id).await;
}

/// 远程转发时 SSH 通道在接入的一侧：本机目标不读数据，同样不影响其他连接。
#[tokio::test]
async fn unread_target_does_not_block_remote_forward() {
    const TOTAL: usize = 12 * 1024 * 1024;
    let srv = TestServer::start().await;
    let f = fixture(&[&srv]);
    let c = f.add_conn("srv", srv.addr.port(), PASSWORD, "");
    let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let free = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = free.local_addr().unwrap().port();
    drop(free);
    let mut t = to_echo(TunnelType::Remote, &c, target.local_addr().unwrap());
    t.listen_port = port as i32;
    let id = f.add(t).await;
    f.svc.start(&id).await.unwrap();
    f.wait_state(&id, TunnelState::Connected).await;

    let mut up = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let (stuck, _) = target.accept().await.unwrap();
    let (tx, sent) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        up.write_all(&common::pattern(TOTAL, 7)).await.unwrap();
        up.shutdown().await.unwrap();
        let _ = tx.send(());
        let _ = up.read_to_end(&mut Vec::new()).await;
    });
    tokio::spawn(async move {
        let (mut s, _) = target.accept().await.unwrap();
        let (mut r, mut w) = s.split();
        let _ = tokio::io::copy(&mut r, &mut w).await;
    });
    let other = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    assert_not_blocked(stuck, sent, other, TOTAL).await;
    f.svc.stop(&id).await;
}

#[tokio::test]
async fn remote_forward() {
    let srv = TestServer::start().await;
    let echo = echo_server().await;
    let f = fixture(&[&srv]);
    let c = f.add_conn("srv", srv.addr.port(), PASSWORD, "");
    let port = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let mut t = to_echo(TunnelType::Remote, &c, echo);
    t.listen_port = port as i32;
    let id = f.add(t).await;
    f.svc.start(&id).await.unwrap();
    f.wait_state(&id, TunnelState::Connected).await;
    let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    echo_roundtrip(&mut s, b"hello remote").await;

    // 重连后重新申请远程转发。
    srv.kick_all().await;
    f.wait_state(&id, TunnelState::Reconnecting).await;
    f.wait_state(&id, TunnelState::Connected).await;
    let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    echo_roundtrip(&mut s, b"after reconnect").await;
    f.svc.stop(&id).await;
}

/// 重连时认证途中又断网，继续重试直到连上。
#[tokio::test]
async fn reconnects_after_connection_lost_during_auth() {
    let srv = TestServer::start().await;
    let f = fixture(&[&srv]);
    let c = f.add_conn("srv", srv.addr.port(), PASSWORD, "");
    let id = f.add(tunnel(TunnelType::Dynamic, &c)).await;
    f.svc.start(&id).await.unwrap();
    f.wait_state(&id, TunnelState::Connected).await;

    srv.auth_drops.store(5, SeqCst);
    srv.kick_all().await;
    f.wait_state(&id, TunnelState::Reconnecting).await;
    f.wait_state(&id, TunnelState::Connected).await;
    assert_eq!(srv.auth_drops.load(SeqCst), 0);
    f.svc.stop(&id).await;
}

/// 连上过的隧道重连时被拒绝登录：暂时的拒绝重试后能连上，一直拒绝则试几次后停止。
#[tokio::test]
async fn reconnect_retries_denied_login_a_few_times() {
    let srv = TestServer::start().await;
    let f = fixture(&[&srv]);
    let c = f.add_conn("srv", srv.addr.port(), PASSWORD, "");
    let id = f.add(tunnel(TunnelType::Dynamic, &c)).await;
    f.svc.start(&id).await.unwrap();
    f.wait_state(&id, TunnelState::Connected).await;

    // 每次连上后重新计数，所以两轮都能恢复。
    for _ in 0..2 {
        srv.auth_rejects.store(3, SeqCst);
        srv.kick_all().await;
        f.wait_state(&id, TunnelState::Reconnecting).await;
        f.wait_state(&id, TunnelState::Connected).await;
        assert_eq!(srv.auth_rejects.load(SeqCst), 0);
    }

    srv.auth_rejects.store(100, SeqCst);
    let before = srv.accepted.load(SeqCst);
    srv.kick_all().await;
    f.wait_state(&id, TunnelState::Failed).await;
    let st = f.svc.get(&id).unwrap().status;
    assert_eq!(st.error.map(|e| e.i18n), Some("err.ssh.authDenied"));
    assert_eq!(srv.accepted.load(SeqCst) - before, 4, "首次重连加 3 次重试");
    f.svc.stop(&id).await;
}

impl Fixture {
    /// 开始测速，返回测速 ID 和收到的事件。
    fn speed(&self, id: &str) -> (String, UnboundedReceiver<SpeedEvent>) {
        let (tx, rx) = unbounded_channel();
        let sink = Box::new(move |ev| {
            let _ = tx.send(ev);
        });
        (self.svc.speed_start(id, sink).unwrap(), rx)
    }
}

async fn next_event(rx: &mut UnboundedReceiver<SpeedEvent>) -> Option<SpeedEvent> {
    tokio::time::timeout(Duration::from_secs(10), rx.recv())
        .await
        .expect("测速没有响应")
}

/// 测速命令都已在服务器上结束。
async fn wait_commands_gone(srv: &TestServer) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while srv.exec_running.load(std::sync::atomic::Ordering::SeqCst) > 0 {
        assert!(tokio::time::Instant::now() < deadline, "测速命令没有结束");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn speed_test_reports_latency_and_rates() {
    let srv = TestServer::start().await;
    let echo = echo_server().await;
    let f = fixture(&[&srv]);
    let c = f.add_conn("srv", srv.addr.port(), PASSWORD, "");
    let id = f.add(to_echo(TunnelType::Local, &c, echo)).await;
    let err = f.svc.speed_start(&id, Box::new(|_| {})).unwrap_err();
    assert_eq!(err.code, error::TUNNEL_NOT_CONNECTED.0, "没启动时不能测速");
    f.svc.start(&id).await.unwrap();
    f.wait_state(&id, TunnelState::Connected).await;

    let (_, mut rx) = f.speed(&id);
    let (mut latency, mut up, mut down, mut progress) = (None, None, None, 0);
    while let Some(ev) = next_event(&mut rx).await {
        match ev {
            SpeedEvent::Latency { ms } => latency = Some(ms),
            SpeedEvent::Upload { rate, done: true } => up = Some(rate),
            SpeedEvent::Download { rate, done: true } => down = Some(rate),
            SpeedEvent::Failed { error } => panic!("测速失败：{}", error.text()),
            _ => progress += 1,
        }
    }
    assert!(latency.unwrap() < 1000.0);
    assert!(up.unwrap() > 100 * 1024, "上传 {up:?}");
    assert!(down.unwrap() > 100 * 1024, "下载 {down:?}");
    assert!(progress >= 2, "测速过程中应推送速度");
    wait_commands_gone(&srv).await;

    // 测速不影响隧道，也不计入隧道的流量和连接。
    let v = f.svc.get(&id).unwrap();
    assert_eq!((v.bytes_up, v.bytes_down, v.active_conns), (0, 0, 0));
    let mut s = TcpStream::connect(f.listen_addr(&id)).await.unwrap();
    echo_roundtrip(&mut s, b"after speed test").await;
    f.svc.stop(&id).await;
}

#[tokio::test]
async fn speed_test_cancel_and_failures() {
    let srv = TestServer::start().await;
    let f = fixture(&[&srv]);
    let c = f.add_conn("srv", srv.addr.port(), PASSWORD, "");
    let id = f.add(tunnel(TunnelType::Dynamic, &c)).await;
    f.svc.start(&id).await.unwrap();
    f.wait_state(&id, TunnelState::Connected).await;

    // 上传、下载途中取消：不再推送，服务器上的命令也结束。
    for download in [false, true] {
        let (test, mut rx) = f.speed(&id);
        loop {
            match next_event(&mut rx).await.expect("测速提前结束") {
                SpeedEvent::Upload { done: false, .. } if !download => break,
                SpeedEvent::Download { done: false, .. } => break,
                _ => {}
            }
        }
        f.svc.speed_cancel(&test);
        while let Some(ev) = next_event(&mut rx).await {
            assert!(!matches!(ev, SpeedEvent::Failed { .. }), "取消不算失败");
        }
        wait_commands_gone(&srv).await;
    }

    // 登录用户不能执行命令。
    srv.exec_off
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let (_, mut rx) = f.speed(&id);
    let mut last = None;
    while let Some(ev) = next_event(&mut rx).await {
        last = Some(ev);
    }
    let Some(SpeedEvent::Failed { error }) = last else {
        panic!("应报告失败：{last:?}");
    };
    assert_eq!(error.i18n, "err.tunnel.speedUnsupported");
    srv.exec_off
        .store(false, std::sync::atomic::Ordering::SeqCst);

    // 测速途中停止隧道。
    let (_, mut rx) = f.speed(&id);
    next_event(&mut rx).await;
    f.svc.stop(&id).await;
    let mut last = None;
    while let Some(ev) = next_event(&mut rx).await {
        last = Some(ev);
    }
    assert!(matches!(last, Some(SpeedEvent::Failed { .. })), "{last:?}");
}

#[tokio::test]
async fn via_jump_host() {
    let (jump, target) = (TestServer::start().await, TestServer::start().await);
    let echo = echo_server().await;
    let f = fixture(&[&jump, &target]);
    let j = f.add_conn("跳板", jump.addr.port(), PASSWORD, "");
    let t = f.add_conn("内网", target.addr.port(), PASSWORD, &j);
    let id = f.add(to_echo(TunnelType::Local, &t, echo)).await;
    f.svc.start(&id).await.unwrap();
    f.wait_state(&id, TunnelState::Connected).await;
    let mut s = TcpStream::connect(f.listen_addr(&id)).await.unwrap();
    echo_roundtrip(&mut s, b"via jump").await;
    assert_eq!(jump.accepted.load(std::sync::atomic::Ordering::SeqCst), 1);
    f.svc.stop(&id).await;
}

#[tokio::test]
async fn conn_password_change_restarts_tunnel() {
    let srv = TestServer::start().await;
    let f = fixture(&[&srv]);
    let c = f.add_conn("srv", srv.addr.port(), "wrong", "");
    let id = f.add(tunnel(TunnelType::Dynamic, &c)).await;
    f.svc.start(&id).await.unwrap();
    f.wait_state(&id, TunnelState::Failed).await;
    let st = f.svc.get(&id).unwrap().status;
    assert_eq!(st.error.map(|e| e.i18n), Some("err.ssh.authDenied"));
    // 失败后释放本地端口。
    let addr = f.listen_addr(&id);
    drop(
        TcpListener::bind(&addr)
            .await
            .expect("失败后应释放本地端口"),
    );

    // 改了连接的密码，经过它的隧道重启后用上新密码。
    f.set_password(&c, PASSWORD);
    f.svc.restart_by_conn(&c).await;
    f.wait_state(&id, TunnelState::Connected).await;
    f.svc.stop(&id).await;
}

#[tokio::test]
async fn only_dial_changes_need_restart() {
    let f = fixture(&[]);
    let c = f.add_conn("srv", 22, PASSWORD, "");
    let before = f.conns.dial_params(&c).unwrap();
    let mut conn = f.conns.get(&c).unwrap().conn;
    conn.name = "renamed".into();
    conn.group = "g".into();
    f.conns
        .save(SaveConnReq {
            conn,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(f.conns.dial_params(&c).unwrap(), before, "改名不影响隧道");
    f.set_password(&c, "new");
    assert_ne!(f.conns.dial_params(&c).unwrap(), before);
}

#[tokio::test]
async fn jump_change_restarts_tunnel() {
    let (jump, target) = (TestServer::start().await, TestServer::start().await);
    let f = fixture(&[&jump, &target]);
    let j = f.add_conn("跳板", jump.addr.port(), "wrong", "");
    let t = f.add_conn("内网", target.addr.port(), PASSWORD, &j);
    let id = f.add(tunnel(TunnelType::Dynamic, &t)).await;
    f.svc.start(&id).await.unwrap();
    f.wait_state(&id, TunnelState::Failed).await;

    f.set_password(&j, PASSWORD);
    f.svc.restart_by_conn(&j).await;
    f.wait_state(&id, TunnelState::Connected).await;
    f.svc.stop(&id).await;
}

#[tokio::test]
async fn host_key_rejected_fails() {
    let srv = TestServer::start().await;
    let f = fixture(&[]);
    let c = f.add_conn("srv", srv.addr.port(), PASSWORD, "");
    let id = f.add(tunnel(TunnelType::Dynamic, &c)).await;
    f.svc.start(&id).await.unwrap();
    let hk = f.host_keys.clone();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Some(p) = hk.pending().first() {
                hk.answer(&p.request_id, false).unwrap();
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("应询问主机指纹");
    f.wait_state(&id, TunnelState::Failed).await;
    f.svc.stop(&id).await;
}

#[tokio::test]
async fn port_in_use_fails_fast() {
    let srv = TestServer::start().await;
    let f = fixture(&[&srv]);
    let c = f.add_conn("srv", srv.addr.port(), PASSWORD, "");
    let busy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut t = tunnel(TunnelType::Dynamic, &c);
    t.listen_port = busy.local_addr().unwrap().port() as i32;
    let id = f.add(t).await;
    let err = f.svc.start(&id).await.unwrap_err();
    assert_eq!(
        (err.code, err.msg.i18n),
        (error::TUNNEL_START_FAILED.0, "err.listen.addrInUse")
    );
    assert_eq!(f.svc.running_count(), (0, 0));
}

#[tokio::test]
async fn editing_to_busy_port_keeps_original_listener_and_credentials() {
    let srv = TestServer::start().await;
    let echo = echo_server().await;
    let f = fixture(&[&srv]);
    let c = f.add_conn("srv", srv.addr.port(), PASSWORD, "");
    let mut t = tunnel(TunnelType::Dynamic, &c);
    t.proxy_user = "pu".into();
    t.proxy_pass = "old".into();
    let id = f.add(t).await;
    f.svc.start(&id).await.unwrap();
    f.wait_state(&id, TunnelState::Connected).await;
    let addr = f.listen_addr(&id);
    let mut stream = socks5_connect(&addr, echo, Some(("pu", "old")))
        .await
        .unwrap();
    let saved = f.svc.get(&id).unwrap().tunnel;
    let mut edit = saved.clone();
    let busy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    edit.listen_port = busy.local_addr().unwrap().port().into();
    edit.proxy_pass = "new".into();
    let err = f
        .svc
        .save(SaveTunnelReq {
            tunnel: edit.clone(),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(err.msg.i18n, "err.listen.addrInUse");
    assert_eq!(f.svc.get(&id).unwrap().tunnel, saved);
    assert_eq!(f.svc.export().unwrap()[0].proxy_pass, "old");
    assert_eq!(f.listen_addr(&id), addr);
    echo_roundtrip(&mut stream, b"not interrupted").await;

    // 在编辑框里改回原来可用的实际端口，保存后仍自动运行。
    edit.listen_port = addr.parse::<SocketAddr>().unwrap().port().into();
    f.add(edit).await;
    f.wait_state(&id, TunnelState::Connected).await;
    let mut stream = socks5_connect(&addr, echo, Some(("pu", "new")))
        .await
        .unwrap();
    echo_roundtrip(&mut stream, b"restarted").await;
    f.svc.stop(&id).await;
}

#[tokio::test]
async fn deleting_conn_stops_and_deletes_tunnels() {
    let srv = TestServer::start().await;
    let echo = echo_server().await;
    let f = fixture(&[&srv]);
    let c = f.add_conn("srv", srv.addr.port(), PASSWORD, "");
    let id = f.add(to_echo(TunnelType::Local, &c, echo)).await;
    f.svc.start(&id).await.unwrap();
    f.wait_state(&id, TunnelState::Connected).await;
    let addr = f.listen_addr(&id);
    let mut s = TcpStream::connect(&addr).await.unwrap();
    echo_roundtrip(&mut s, b"x").await;
    f.traffic.sample();

    f.conns.delete(&c).unwrap();
    assert_eq!(f.svc.delete_by_conn(&c).await, vec![id.clone()]);
    assert!(f.traffic.current().tunnels.is_empty());
    f.traffic.sample();
    f.traffic.flush();
    assert!(f.traffic.usage(1).tunnels.is_empty());
    assert_closed(&mut s).await;
    assert!(f.svc.list().unwrap().is_empty());
    assert_eq!(f.svc.running_count(), (0, 0));
    drop(
        TcpListener::bind(&addr)
            .await
            .expect("删除后应释放本地端口"),
    );
}
