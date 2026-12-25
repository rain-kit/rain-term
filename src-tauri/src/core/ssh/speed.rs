//! 测量一条已建立的 SSH 连接的延迟和上传、下载速度。数据只在本机和 SSH 服务器之间传输：
//! 上传时服务器用 cat 读完丢弃，下载时服务器用 cat 输出 /dev/zero，不读写磁盘。

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use russh::ChannelMsg;
use russh::client::Msg as ClientMsg;
use russh::{ChannelReadHalf, ChannelWriteHalf};
use tokio::sync::Notify;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::{SshClient, SshError};

pub const UPLOAD_COMMAND: &str = "cat >/dev/null";
pub const DOWNLOAD_COMMAND: &str = "cat /dev/zero";

const PING_COUNT: usize = 5;
/// 服务器这么久没有任何响应就判定失败。
const STALL_TIMEOUT: Duration = Duration::from_secs(15);

static ZEROS: [u8; 32 * 1024] = [0; 32 * 1024];
/// 上传时已发出、服务器还没确认收到的数据上限，从小到大调整：慢的连接上不会积压太多，
/// 快的连接上能占满带宽。
const MIN_IN_FLIGHT: u64 = 32 * 1024;
const MAX_IN_FLIGHT: u64 = 8 * 1024 * 1024;
/// 确认一次的时间短于它时才继续放大上限。
const GROW_BELOW: Duration = Duration::from_millis(500);
/// 预热之后至少统计这么久，不够时改用整段时间。
const MIN_SPAN: Duration = Duration::from_millis(500);

/// 每个方向的测速时长和用量上限。
#[derive(Debug, Clone)]
pub struct Limits {
    pub duration: Duration,
    /// 开始阶段速度还在爬升，不计入结果。
    pub warm_up: Duration,
    /// 传输这么多字节后提前结束，避免在快的连接上消耗太多流量。
    pub max_bytes: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            duration: Duration::from_secs(6),
            warm_up: Duration::from_secs(2),
            max_bytes: 200 * 1024 * 1024,
        }
    }
}

/// 按累计字节数计算平均速度，去掉预热阶段。
struct Meter<'a> {
    limits: &'a Limits,
    start: Instant,
    /// 预热结束时的时间和累计字节数。
    base: Option<(Instant, u64)>,
    last: Instant,
    bytes: u64,
}

impl<'a> Meter<'a> {
    fn new(limits: &'a Limits, start: Instant) -> Self {
        Meter {
            limits,
            start,
            base: None,
            last: start,
            bytes: 0,
        }
    }

    fn update(&mut self, now: Instant, bytes: u64) {
        self.last = now;
        self.bytes = bytes;
        if self.base.is_none() && now - self.start >= self.limits.warm_up {
            self.base = Some((now, bytes));
        }
    }

    /// 字节/秒。
    fn rate(&self) -> u64 {
        let (since, before) = self
            .base
            .filter(|(t, _)| self.last - *t >= MIN_SPAN)
            .unwrap_or((self.start, 0));
        let secs = (self.last - since).as_secs_f64();
        if secs <= 0.0 {
            return 0;
        }
        ((self.bytes - before) as f64 / secs) as u64
    }

    fn done(&self) -> bool {
        self.last - self.start >= self.limits.duration || self.bytes >= self.limits.max_bytes
    }
}

fn timeout_err() -> SshError {
    SshError::Russh(russh::Error::ConnectionTimeout)
}

async fn ping(client: &SshClient) -> Result<Duration, SshError> {
    tokio::time::timeout(STALL_TIMEOUT, client.ping())
        .await
        .map_err(|_| timeout_err())?
}

/// 往返延迟，取几次的中位数。
pub async fn latency(client: &SshClient, cancel: &CancellationToken) -> Result<Duration, SshError> {
    let work = async {
        let mut all = Vec::with_capacity(PING_COUNT);
        for _ in 0..PING_COUNT {
            all.push(ping(client).await?);
        }
        all.sort();
        Ok(all[PING_COUNT / 2])
    };
    tokio::select! {
        _ = cancel.cancelled() => Err(SshError::Cancelled),
        r = work => r,
    }
}

/// 上传速度，字节/秒；on_rate 在测速过程中收到到目前为止的速度。
pub async fn upload(
    client: &SshClient,
    limits: &Limits,
    cancel: &CancellationToken,
    mut on_rate: impl FnMut(u64),
) -> Result<u64, SshError> {
    let (mut read, write) = open(client, UPLOAD_COMMAND).await?;
    let (sent, acked) = (AtomicU64::new(0), AtomicU64::new(0));
    let in_flight = AtomicU64::new(MIN_IN_FLIGHT);
    let room = Notify::new();

    let pump = async {
        loop {
            while sent.load(Ordering::SeqCst) - acked.load(Ordering::SeqCst)
                >= in_flight.load(Ordering::SeqCst)
            {
                room.notified().await;
            }
            write.data_bytes(&ZEROS[..]).await?;
            sent.fetch_add(ZEROS.len() as u64, Ordering::SeqCst);
        }
    };
    // 写出去的数据可能还在本机的缓冲里。服务器按顺序处理，收到 ping 的回复说明在它之前发的数据都已收到。
    let probe = async {
        let mut meter = Meter::new(limits, Instant::now());
        loop {
            let n = sent.load(Ordering::SeqCst);
            let rtt = ping(client).await?;
            let cap = in_flight.load(Ordering::SeqCst);
            if n > acked.load(Ordering::SeqCst) && rtt < GROW_BELOW && cap < MAX_IN_FLIGHT {
                in_flight.store(cap * 2, Ordering::SeqCst);
            }
            acked.store(n, Ordering::SeqCst);
            room.notify_one();
            meter.update(Instant::now(), n);
            on_rate(meter.rate());
            if meter.done() {
                return Ok(meter.rate());
            }
        }
    };
    // 命令应该一直运行到测速结束，提前退出说明服务器上不能执行。
    let watch = async {
        loop {
            if let Some(e) = ended(read.wait().await.as_ref()) {
                return Err(e);
            }
        }
    };
    let r = tokio::select! {
        _ = cancel.cancelled() => Err(SshError::Cancelled),
        r = pump => r,
        r = probe => r,
        r = watch => r,
    };
    // 不关闭的话命令会一直留在服务器上。
    let _ = write.close().await;
    r
}

/// 下载速度，字节/秒；on_rate 在测速过程中收到到目前为止的速度。
pub async fn download(
    client: &SshClient,
    limits: &Limits,
    cancel: &CancellationToken,
    mut on_rate: impl FnMut(u64),
) -> Result<u64, SshError> {
    let (mut read, write) = open(client, DOWNLOAD_COMMAND).await?;
    let work = async {
        let mut bytes = 0;
        let mut meter: Option<Meter> = None;
        loop {
            let msg = tokio::time::timeout(STALL_TIMEOUT, read.wait())
                .await
                .map_err(|_| timeout_err())?;
            if let Some(ChannelMsg::Data { data }) = &msg {
                let now = Instant::now();
                match &mut meter {
                    // 从收到第一段数据开始计时，不含命令启动的时间。
                    None => meter = Some(Meter::new(limits, now)),
                    Some(m) => {
                        bytes += data.len() as u64;
                        m.update(now, bytes);
                        on_rate(m.rate());
                        if m.done() {
                            return Ok(m.rate());
                        }
                    }
                }
            } else if let Some(e) = ended(msg.as_ref()) {
                return Err(e);
            }
        }
    };
    let r = tokio::select! {
        _ = cancel.cancelled() => Err(SshError::Cancelled),
        r = work => r,
    };
    // 不关闭的话服务器会一直发送数据。
    let _ = write.close().await;
    r
}

async fn open(
    client: &SshClient,
    command: &str,
) -> Result<(ChannelReadHalf, ChannelWriteHalf<ClientMsg>), SshError> {
    let channel = tokio::time::timeout(STALL_TIMEOUT, client.handle.channel_open_session())
        .await
        .map_err(|_| timeout_err())?
        .map_err(|e| match e {
            russh::Error::ChannelOpenFailure(_) => unsupported(),
            e => SshError::Russh(e),
        })?;
    channel.exec(true, command).await?;
    Ok(channel.split())
}

/// 命令结束或没能执行时返回错误，其他消息返回 None。
fn ended(msg: Option<&ChannelMsg>) -> Option<SshError> {
    match msg {
        None => Some(SshError::Russh(russh::Error::Disconnect)),
        Some(
            ChannelMsg::Failure
            | ChannelMsg::Eof
            | ChannelMsg::Close
            | ChannelMsg::ExitStatus { .. }
            | ChannelMsg::ExitSignal { .. },
        ) => Some(unsupported()),
        Some(_) => None,
    }
}

fn unsupported() -> SshError {
    SshError::Other(msg!(
        "err.tunnel.speedUnsupported",
        "服务器上无法执行测速命令：登录用户不能执行命令，或服务器不是 Linux、macOS 等类 Unix 系统"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meter_skips_warm_up() {
        let limits = Limits {
            duration: Duration::from_secs(6),
            warm_up: Duration::from_secs(2),
            max_bytes: 10_000,
        };
        let start = Instant::now();
        let at = |s: f64| start + Duration::from_secs_f64(s);
        let mut m = Meter::new(&limits, start);
        assert_eq!(m.rate(), 0);
        m.update(at(1.0), 100);
        assert_eq!(m.rate(), 100, "预热阶段显示到目前为止的速度");
        m.update(at(2.0), 200);
        assert_eq!(m.rate(), 100);
        m.update(at(4.0), 2200);
        assert_eq!(m.rate(), 1000, "不含预热阶段");
        assert!(!m.done());
        m.update(at(6.0), 4200);
        assert!(m.done(), "时间到");

        let mut m = Meter::new(&limits, start);
        m.update(at(1.0), 10_000);
        assert!(m.done(), "达到用量上限");
        assert_eq!(m.rate(), 10_000);
    }
}
