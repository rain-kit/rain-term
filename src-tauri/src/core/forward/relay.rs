use std::collections::VecDeque;
use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::core::stats::Conn;

const BUF_SIZE: usize = 32 * 1024;
/// 缓冲清空后，占用超过它就释放，避免长连接一直占着峰值时的内存。
const KEEP_CAPACITY: usize = 1024 * 1024;

/// 从 SSH 通道预读的限制，见 [`pipe_ahead`]。
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// 每条连接最多缓冲的字节数。
    pub buffer: usize,
    /// 缓冲已满，并且接收方这么久没有收下任何数据时关闭连接。
    pub stall: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            buffer: 16 * 1024 * 1024,
            stall: Duration::from_secs(10),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum RelayError {
    #[error("空闲超时")]
    Idle,
    #[error("接收方长时间没有读取数据")]
    Stalled,
    #[error("{0}")]
    Io(#[from] io::Error),
}

/// 记录最近一次读写时间，用于空闲超时。
pub struct Activity {
    start: Instant,
    last_ms: AtomicU64,
}

impl Activity {
    pub fn new() -> Self {
        Activity {
            start: Instant::now(),
            last_ms: AtomicU64::new(0),
        }
    }
}

impl Default for Activity {
    fn default() -> Self {
        Self::new()
    }
}

impl Activity {
    pub fn touch(&self) {
        self.last_ms
            .store(self.start.elapsed().as_millis() as u64, Ordering::Relaxed);
    }

    /// 超过 idle 时长没有活动时返回。
    pub async fn idle(&self, idle: Duration) {
        loop {
            let last = Duration::from_millis(self.last_ms.load(Ordering::Relaxed));
            let since = self.start.elapsed().saturating_sub(last);
            if since >= idle {
                return;
            }
            tokio::time::sleep(idle - since).await;
        }
    }

    /// idle 为 None 时永远不返回。
    pub async fn idle_opt(&self, idle: Option<Duration>) {
        match idle {
            Some(d) => self.idle(d).await,
            None => std::future::pending().await,
        }
    }
}

/// 单向拷贝并计数；读到 EOF 时关闭写方向（半关闭），让另一方向继续传完。
pub async fn pipe<R, W>(r: &mut R, w: &mut W, count: impl Fn(u64), act: &Activity) -> io::Result<()>
where
    R: AsyncRead + Unpin + ?Sized,
    W: AsyncWrite + Unpin + ?Sized,
{
    let mut buf = vec![0u8; BUF_SIZE];
    loop {
        let n = r.read(&mut buf).await?;
        if n == 0 {
            let _ = w.shutdown().await;
            return Ok(());
        }
        act.touch();
        w.write_all(&buf[..n]).await?;
        count(n as u64);
    }
}

/// 从 SSH 通道单向拷贝并计数，边读边写，写得慢时先把数据读进缓冲。
/// 读取不能轻易停：russh 在连接的主循环里等 channel 有空位，一停同一条 SSH 连接上的其他转发都会卡住。
/// 缓冲满了才停止读取，这时接收方若已有 limits.stall 没收下任何数据，返回 [`RelayError::Stalled`]。
/// 读到 EOF 或读取出错时，先把缓冲里的数据写完再半关闭或返回；stop 取消后不再读取，写完缓冲就返回。
pub async fn pipe_ahead<R, W>(
    r: &mut R,
    w: &mut W,
    count: impl Fn(u64),
    act: &Activity,
    stop: &CancellationToken,
    limits: Limits,
) -> Result<(), RelayError>
where
    R: AsyncRead + Unpin + ?Sized,
    W: AsyncWrite + Unpin + ?Sized,
{
    let mut chunk = vec![0u8; BUF_SIZE];
    let mut buf: VecDeque<u8> = VecDeque::new();
    // 读取结束的原因，None 表示还在读。
    let mut end: Option<io::Result<()>> = None;
    let mut stopped = false;
    // 接收方最近一次收下数据，或缓冲从空变为非空的时间。
    let mut progress = Instant::now();
    loop {
        if buf.is_empty() {
            if let Some(r) = end {
                r?;
                let _ = w.shutdown().await;
                return Ok(());
            }
            if stopped {
                return Ok(());
            }
            if buf.capacity() > KEEP_CAPACITY {
                buf = VecDeque::new();
            }
        }
        let reading = end.is_none() && !stopped;
        let room = BUF_SIZE.min(limits.buffer.saturating_sub(buf.len()));
        let front = buf.as_slices().0;
        let front = &front[..front.len().min(BUF_SIZE)];
        // 先看能不能写：接收方只要还在读，就不会走到超时。
        tokio::select! {
            biased;
            n = w.write(front), if !front.is_empty() => {
                let n = n?;
                if n == 0 {
                    return Err(io::Error::from(io::ErrorKind::WriteZero).into());
                }
                buf.drain(..n);
                progress = Instant::now();
                act.touch();
                count(n as u64);
            }
            n = r.read(&mut chunk[..room]), if reading && room > 0 => match n {
                Ok(0) => end = Some(Ok(())),
                Ok(n) => {
                    if buf.is_empty() {
                        progress = Instant::now();
                    }
                    buf.extend(&chunk[..n]);
                    act.touch();
                }
                Err(e) => end = Some(Err(e)),
            },
            _ = stop.cancelled(), if !stopped => stopped = true,
            _ = tokio::time::sleep_until(progress + limits.stall), if stopped || (reading && room == 0) => {
                return Err(RelayError::Stalled);
            }
        }
    }
}

/// 同时跑两个方向：ahead 是从 SSH 通道读的 [`pipe_ahead`]，出错时立即返回；
/// plain 出错时取消 stop，等 ahead 把已缓冲的数据写完再返回。
async fn both(
    ahead: impl Future<Output = Result<(), RelayError>>,
    plain: impl Future<Output = io::Result<()>>,
    stop: &CancellationToken,
) -> Result<(), RelayError> {
    let plain = async {
        let r = plain.await;
        if r.is_err() {
            stop.cancel();
        }
        Ok::<_, RelayError>(r)
    };
    let (_, r) = tokio::try_join!(ahead, plain)?;
    Ok(r?)
}

/// 双向转发 client 与 target 之间的数据，直到两个方向都结束、任一方向出错或空闲超时。
/// ssh_client 为 true 时 client 一侧是 SSH 通道，否则 target 一侧是。
pub async fn relay<A, B>(
    client: A,
    target: B,
    conn: &Conn,
    idle: Option<Duration>,
    ssh_client: bool,
) -> Result<(), RelayError>
where
    A: AsyncRead + AsyncWrite + Unpin,
    B: AsyncRead + AsyncWrite + Unpin,
{
    let (mut cr, mut cw) = tokio::io::split(client);
    let (mut tr, mut tw) = tokio::io::split(target);
    let act = Activity::new();
    let (stop, limits) = (CancellationToken::new(), Limits::default());
    let add_up = |n| conn.add_up(n);
    let add_down = |n| conn.add_down(n);
    let copy = async {
        if ssh_client {
            let up = pipe_ahead(&mut cr, &mut tw, add_up, &act, &stop, limits);
            both(up, pipe(&mut tr, &mut cw, add_down, &act), &stop).await
        } else {
            let down = pipe_ahead(&mut tr, &mut cw, add_down, &act, &stop, limits);
            both(down, pipe(&mut cr, &mut tw, add_up, &act), &stop).await
        }
    };
    let result = tokio::select! {
        r = copy => r,
        _ = act.idle_opt(idle) => Err(RelayError::Idle),
    };
    match result {
        Err(RelayError::Io(e)) if is_closed_err(&e) => Ok(()),
        r => r,
    }
}

/// 连接被对端或本端关闭导致的错误，不需要报告。
pub fn is_closed_err(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::BrokenPipe
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::UnexpectedEof
            | io::ErrorKind::NotConnected
    )
}

#[cfg(test)]
mod tests {
    use std::pin::Pin;
    use std::sync::atomic::AtomicUsize;
    use std::task::{Context, Poll};

    use tokio::io::{ReadBuf, duplex};

    use super::*;

    const LIMITS: Limits = Limits {
        buffer: 64 * 1024,
        stall: Duration::from_millis(500),
    };

    fn data(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i % 251) as u8).collect()
    }

    /// 先给出 data，然后报错。
    struct FailAfter(Vec<u8>);

    impl AsyncRead for FailAfter {
        fn poll_read(
            mut self: Pin<&mut Self>,
            _: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            if self.0.is_empty() {
                return Poll::Ready(Err(io::Error::other("boom")));
            }
            let n = self.0.len().min(buf.remaining());
            buf.put_slice(&self.0[..n]);
            self.0.drain(..n);
            Poll::Ready(Ok(()))
        }
    }

    #[tokio::test]
    async fn slow_reader_gets_everything() {
        const STEP: usize = 8 * 1024;
        let want = data(400 * 1024);
        let (mut src, mut r) = duplex(16 * 1024);
        let (mut w, mut dst) = duplex(1024);
        let sent = want.clone();
        tokio::spawn(async move { src.write_all(&sent).await.unwrap() });
        // 每读 8KB 停一下，总耗时超过 stall。
        let slow = async {
            let mut got = Vec::new();
            loop {
                let before = got.len();
                (&mut dst)
                    .take(STEP as u64)
                    .read_to_end(&mut got)
                    .await
                    .unwrap();
                if got.len() - before < STEP {
                    return got;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        let (act, stop) = (Activity::new(), CancellationToken::new());
        let written = AtomicUsize::new(0);
        let count = |n| {
            written.fetch_add(n as usize, Ordering::Relaxed);
        };
        let begin = Instant::now();
        let (r, got) = tokio::join!(pipe_ahead(&mut r, &mut w, count, &act, &stop, LIMITS), slow);
        r.unwrap();
        assert!(begin.elapsed() > LIMITS.stall);
        assert!(got == want, "收到 {} 字节", got.len());
        assert_eq!(written.into_inner(), want.len());
    }

    #[tokio::test]
    async fn stalled_reader_is_closed() {
        let (mut src, mut r) = duplex(1024);
        let (mut w, _dst) = duplex(1024);
        let feed = tokio::spawn(async move {
            let mut n = 0;
            while src.write_all(&[0u8; 1024]).await.is_ok() {
                n += 1024;
            }
            n
        });
        let (act, stop) = (Activity::new(), CancellationToken::new());
        let begin = Instant::now();
        let e = pipe_ahead(&mut r, &mut w, |_| {}, &act, &stop, LIMITS)
            .await
            .unwrap_err();
        assert!(matches!(e, RelayError::Stalled), "{e:?}");
        assert!(begin.elapsed() >= LIMITS.stall);
        drop(r);
        assert!(feed.await.unwrap() >= LIMITS.buffer, "关闭前应读满缓冲");
    }

    #[tokio::test]
    async fn buffered_data_delivered_before_read_error() {
        let want = data(50 * 1024);
        let (mut w, mut dst) = duplex(1024);
        let (act, stop) = (Activity::new(), CancellationToken::new());
        let mut src = FailAfter(want.clone());
        let mut got = vec![0u8; want.len()];
        let (r, n) = tokio::join!(
            pipe_ahead(&mut src, &mut w, |_| {}, &act, &stop, LIMITS),
            dst.read_exact(&mut got)
        );
        n.unwrap();
        assert!(matches!(r, Err(RelayError::Io(e)) if e.to_string() == "boom"));
        assert!(got == want);
    }

    #[tokio::test]
    async fn buffered_data_delivered_after_other_direction_fails() {
        let want = data(50 * 1024);
        let (mut src, mut r) = duplex(64 * 1024);
        src.write_all(&want).await.unwrap();
        let (mut w, mut dst) = duplex(1024);
        let (act, stop) = (Activity::new(), CancellationToken::new());
        let ahead = pipe_ahead(&mut r, &mut w, |_| {}, &act, &stop, LIMITS);
        let plain = async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            Err(io::Error::other("boom"))
        };
        let read = async {
            tokio::time::sleep(Duration::from_millis(200)).await;
            let mut got = vec![0u8; want.len()];
            dst.read_exact(&mut got).await.unwrap();
            got
        };
        // src 没有关闭，不能等到 EOF 才结束。
        let (r, got) = tokio::join!(both(ahead, plain, &stop), read);
        assert!(matches!(r, Err(RelayError::Io(e)) if e.to_string() == "boom"));
        assert!(got == want);
    }
}
