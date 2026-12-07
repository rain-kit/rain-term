//! SFTP 上的文件日志：先显示末尾若干行，再每秒检查一次，读出新增的内容；
//! 像 tail -F 一样，文件被截断、轮转或删除后重新创建时从头接着读。只用 SFTP 请求，不依赖服务器上的命令。

use std::io::SeekFrom;
use std::sync::Arc;
use std::time::Duration;

use russh_sftp::client::SftpSession;
use russh_sftp::client::error::Error as SftpError;
use russh_sftp::client::fs::File;
use serde::Serialize;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio_util::sync::CancellationToken;

use super::logbuf::{Batch, LogLine};
use super::sftp::on_path;
use crate::core::ssh::sftp::{describe, is_not_found};
use crate::error::{self, ApiResult};
use crate::i18n::Msg;

const POLL_INTERVAL: Duration = Duration::from_secs(1);
/// 打开时往回读的第一块大小，之后每次翻倍。
const CHUNK: u64 = 64 * 1024;
/// 打开时为了数出最近若干行最多往回读这么多。
const MAX_BACK: u64 = 4 * 1024 * 1024;
/// 一次检查最多读这么多；落后更多时只读末尾 CHUNK 字节。
const MAX_READ: u64 = 8 * 1024 * 1024;
/// 打开时最多显示的最近行数，和前端最多保留的行数一致。
const MAX_TAIL: u32 = 5000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ResetReason {
    /// 文件被清空或截短。
    Truncated,
    /// 路径指向了另一个文件，通常是日志被轮转。
    Replaced,
    /// 文件被删除后又出现了。
    Recreated,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum FileLogEvent {
    Lines {
        lines: Vec<LogLine>,
    },
    /// 从文件开头重新读取。
    Reset {
        reason: ResetReason,
    },
    /// 增长太快，跳过了这么多字节。
    Skipped {
        bytes: u64,
    },
    /// 文件不存在了，继续等它重新出现。
    Missing,
    /// 读取失败或面板已关闭；一定是最后一条。
    Failed {
        error: Msg,
    },
}

/// 日志的去处，commands 层把它接到 tauri::ipc::Channel。
pub type FileLogSink = Box<dyn Fn(FileLogEvent) + Send + Sync>;

/// 跟随一个文件；打开时读出的最近若干行在 run 开始时推送。
pub struct Follower {
    sftp: Arc<SftpSession>,
    path: String,
    /// 文件不存在时为空。
    file: Option<File>,
    /// 下次从这里读。
    offset: u64,
    batch: Batch,
    /// 从行中间开始读，第一个换行之前的内容丢掉。
    mid_line: bool,
    sink: FileLogSink,
}

impl Follower {
    /// 打开文件，读出最近 tail 行；不是普通文件、不是文本或读不了时返回错误。
    pub async fn open(
        sftp: Arc<SftpSession>,
        path: &str,
        tail: u32,
        sink: FileLogSink,
    ) -> ApiResult<Follower> {
        let fail = |m: Msg| error::SFTP_FAILED.msg(m);
        let meta = sftp
            .metadata(path)
            .await
            .map_err(|e| fail(sftp_err(path, &e)))?;
        if !meta.file_type().is_file() {
            return Err(fail(on_path(
                path,
                msg!("err.sftp.notFile", "不是普通文件"),
            )));
        }
        let file = sftp
            .open(path)
            .await
            .map_err(|e| fail(sftp_err(path, &e)))?;
        let mut f = Follower {
            sftp,
            path: path.to_string(),
            file: Some(file),
            offset: 0,
            batch: Batch::default(),
            mid_line: false,
            sink,
        };
        let size = f.handle_size().await.map_err(fail)?;
        let tail = tail.clamp(1, MAX_TAIL) as usize;
        let mut start = size;
        let mut buf: Vec<u8> = Vec::new();
        let from = loop {
            if let Some(p) = tail_start(&buf, start, tail) {
                break p;
            }
            if size - start >= MAX_BACK {
                break line_after(&buf, start);
            }
            let s = start.saturating_sub((buf.len() as u64).max(CHUNK));
            let mut chunk = f.read_range(s, start - s).await.map_err(fail)?;
            if chunk.len() as u64 != start - s {
                // 读的时候文件变短了，按截断处理：从头读。
                start = 0;
                buf = f.read_range(0, MAX_BACK).await.map_err(fail)?;
                break line_after_tail(&buf, tail);
            }
            chunk.extend_from_slice(&buf);
            buf = chunk;
            start = s;
        };
        let data = &buf[(from - start) as usize..];
        if data.contains(&0) {
            return Err(fail(on_path(
                path,
                msg!("err.sftp.notTextLog", "不是文本文件，无法查看日志"),
            )));
        }
        f.batch.feed(false, data);
        f.offset = start + buf.len() as u64;
        Ok(f)
    }

    /// 推送打开时读出的内容，然后每秒检查一次，直到 cancel 或面板关闭（closed）。
    pub async fn run(mut self, cancel: &CancellationToken, closed: &CancellationToken) {
        self.flush();
        let mut tick = tokio::time::interval(POLL_INTERVAL);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        tick.tick().await;
        loop {
            let r = tokio::select! {
                biased;
                _ = cancel.cancelled() => return,
                _ = closed.cancelled() => Err(msg!("err.sftp.connectionLost", "SFTP 连接已断开")),
                _ = tick.tick() => {
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => return,
                        _ = closed.cancelled() => Err(msg!("err.sftp.connectionLost", "SFTP 连接已断开")),
                        r = self.poll() => r,
                    }
                }
            };
            self.flush();
            if let Err(error) = r {
                if !cancel.is_cancelled() {
                    (self.sink)(FileLogEvent::Failed { error });
                }
                return;
            }
        }
    }

    async fn poll(&mut self) -> Result<(), Msg> {
        let got = if self.file.is_none() {
            match self.sftp.metadata(self.path.as_str()).await {
                Err(e) if is_not_found(&e) => return Ok(()),
                Err(e) => return Err(sftp_err(&self.path, &e)),
                Ok(_) => {}
            }
            self.restart(ResetReason::Recreated).await?
        } else {
            // 先查句柄再查路径：同一个文件在两次查询之间只会变长，路径反而更短说明已经换成了另一个文件。
            let handle = self.handle_size().await?;
            let path = match self.sftp.metadata(self.path.as_str()).await {
                Ok(m) => Some(m.len()),
                Err(e) if is_not_found(&e) => None,
                Err(e) => return Err(sftp_err(&self.path, &e)),
            };
            match path.map(|p| change(self.offset, handle, p)) {
                None => {
                    self.read_to(handle).await?;
                    self.batch.finish();
                    self.close_file().await;
                    self.emit(FileLogEvent::Missing);
                    return Ok(());
                }
                Some(Change::None) => false,
                Some(Change::Grew) => self.read_to(handle).await?,
                Some(Change::Truncated) => {
                    self.batch.finish();
                    self.offset = 0;
                    self.mid_line = false;
                    self.emit(FileLogEvent::Reset {
                        reason: ResetReason::Truncated,
                    });
                    self.read_to(handle).await?
                }
                Some(Change::Replaced) => {
                    self.read_to(handle).await?;
                    self.restart(ResetReason::Replaced).await?
                }
            }
        };
        // 一段时间没有新内容时，最后没有换行的半行也显示出来。
        if !got {
            self.batch.finish();
        }
        Ok(())
    }

    /// 重新按路径打开文件并从头读；文件恰好又不存在时等它出现。返回是否读到了内容。
    async fn restart(&mut self, reason: ResetReason) -> Result<bool, Msg> {
        self.batch.finish();
        self.close_file().await;
        match self.sftp.open(self.path.as_str()).await {
            Ok(f) => self.file = Some(f),
            Err(e) if is_not_found(&e) => {
                self.emit(FileLogEvent::Missing);
                return Ok(false);
            }
            Err(e) => return Err(sftp_err(&self.path, &e)),
        }
        self.offset = 0;
        self.mid_line = false;
        self.emit(FileLogEvent::Reset { reason });
        let end = self.handle_size().await?;
        self.read_to(end).await
    }

    /// 读到 end；落后太多时跳到末尾附近。返回是否读到了内容。
    async fn read_to(&mut self, end: u64) -> Result<bool, Msg> {
        if end <= self.offset {
            return Ok(false);
        }
        let (from, skipped) = read_from(self.offset, end);
        if skipped > 0 {
            self.batch.drop_partial();
            self.mid_line = true;
            self.emit(FileLogEvent::Skipped { bytes: skipped });
        }
        let buf = self.read_range(from, end - from).await?;
        self.offset = from + buf.len() as u64;
        let data = if self.mid_line {
            match buf.iter().position(|&b| b == b'\n') {
                Some(i) => {
                    self.mid_line = false;
                    &buf[i + 1..]
                }
                None => &[][..],
            }
        } else {
            &buf[..]
        };
        self.batch.feed(false, data);
        Ok(!buf.is_empty())
    }

    async fn read_range(&mut self, offset: u64, len: u64) -> Result<Vec<u8>, Msg> {
        let path = &self.path;
        let read_err =
            |e: std::io::Error| on_path(path, msg!("err.sftp.read", "读取失败").with_cause(e));
        let Some(file) = self.file.as_mut() else {
            return Ok(Vec::new());
        };
        // 读到过结尾后句柄会一直报告结尾，seek 才会清掉这个状态。
        file.seek(SeekFrom::Start(offset)).await.map_err(read_err)?;
        let mut buf = Vec::new();
        file.take(len)
            .read_to_end(&mut buf)
            .await
            .map_err(read_err)?;
        Ok(buf)
    }

    async fn handle_size(&self) -> Result<u64, Msg> {
        match &self.file {
            Some(f) => f
                .metadata()
                .await
                .map(|m| m.len())
                .map_err(|e| sftp_err(&self.path, &e)),
            None => Ok(0),
        }
    }

    async fn close_file(&mut self) {
        if let Some(f) = self.file.take() {
            let _ = f.close().await;
        }
    }

    /// 先推送攒着的行，保证提示出现在它之前的内容后面。
    fn emit(&mut self, ev: FileLogEvent) {
        self.flush();
        (self.sink)(ev);
    }

    fn flush(&mut self) {
        let lines = self.batch.take();
        if !lines.is_empty() {
            (self.sink)(FileLogEvent::Lines { lines });
        }
    }
}

fn sftp_err(path: &str, e: &SftpError) -> Msg {
    on_path(path, describe(e))
}

/// buf 是文件 [start, 文件末尾) 的内容。返回最近 tail 行在文件里的起点；换行不够、还要往前读时返回 None。
fn tail_start(buf: &[u8], start: u64, tail: usize) -> Option<u64> {
    let body = buf.strip_suffix(b"\n").unwrap_or(buf);
    let mut count = 0;
    for (i, &b) in body.iter().enumerate().rev() {
        if b == b'\n' {
            count += 1;
            if count == tail {
                return Some(start + i as u64 + 1);
            }
        }
    }
    (start == 0).then_some(0)
}

/// 往回读到上限也没数够行数时，从 buf 里第一个完整的行开始。
fn line_after(buf: &[u8], start: u64) -> u64 {
    buf.iter()
        .position(|&b| b == b'\n')
        .map_or(start, |i| start + i as u64 + 1)
}

/// buf 是从文件开头读的内容，返回其中最近 tail 行的起点。
fn line_after_tail(buf: &[u8], tail: usize) -> u64 {
    tail_start(buf, 0, tail).unwrap_or(0)
}

#[derive(Debug, PartialEq, Eq)]
enum Change {
    None,
    Grew,
    Truncated,
    Replaced,
}

/// handle 是已打开的句柄当前的大小，path 是随后按路径查到的大小，offset 是已经读到的位置。
fn change(offset: u64, handle: u64, path: u64) -> Change {
    if path < handle {
        Change::Replaced
    } else if handle < offset {
        Change::Truncated
    } else if handle > offset {
        Change::Grew
    } else {
        Change::None
    }
}

/// 从 offset 读到 end 时实际的起点和跳过的字节数。
fn read_from(offset: u64, end: u64) -> (u64, u64) {
    if end - offset > MAX_READ {
        let from = end - CHUNK;
        (from, from - offset)
    } else {
        (offset, 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_tail_start() {
        let text = b"a\nbb\nccc\n";
        assert_eq!(tail_start(text, 0, 1), Some(5), "最后一行");
        assert_eq!(tail_start(text, 0, 2), Some(2));
        assert_eq!(tail_start(text, 0, 3), Some(0), "不足时从开头");
        assert_eq!(tail_start(text, 0, 10), Some(0));
        assert_eq!(tail_start(b"a\nbb\nccc", 0, 1), Some(5), "末尾没有换行");
        assert_eq!(tail_start(b"a\nbb\nccc", 0, 2), Some(2));
        assert_eq!(
            tail_start(b"bb\nccc\n", 100, 1),
            Some(103),
            "加上块在文件里的起点"
        );
        assert_eq!(tail_start(b"bb\nccc\n", 100, 2), None, "还要往前读");
        assert_eq!(tail_start(b"", 0, 5), Some(0), "空文件");
        assert_eq!(tail_start(b"", 10, 5), None);
    }

    #[test]
    fn skips_partial_first_line() {
        assert_eq!(line_after(b"xx\nyy\n", 100), 103);
        assert_eq!(line_after(b"no newline", 100), 100);
        assert_eq!(line_after_tail(b"a\nb\nc\n", 2), 2);
    }

    #[test]
    fn detects_changes() {
        assert_eq!(change(100, 100, 100), Change::None);
        assert_eq!(change(100, 150, 150), Change::Grew);
        assert_eq!(change(100, 150, 180), Change::Grew, "两次查询之间又写入了");
        assert_eq!(change(100, 20, 20), Change::Truncated);
        assert_eq!(change(100, 0, 0), Change::Truncated, "被清空");
        assert_eq!(change(100, 120, 10), Change::Replaced, "轮转后新文件更小");
        assert_eq!(change(100, 100, 0), Change::Replaced);
    }

    #[test]
    fn skips_when_far_behind() {
        assert_eq!(read_from(0, MAX_READ), (0, 0));
        let end = MAX_READ * 2;
        assert_eq!(read_from(10, end), (end - CHUNK, end - CHUNK - 10));
    }

    #[test]
    fn event_json() {
        assert_eq!(
            serde_json::to_value(FileLogEvent::Reset {
                reason: ResetReason::Truncated
            })
            .unwrap(),
            serde_json::json!({ "type": "reset", "reason": "truncated" })
        );
        assert_eq!(
            serde_json::to_value(FileLogEvent::Missing).unwrap(),
            serde_json::json!({ "type": "missing" })
        );
        assert_eq!(
            serde_json::to_value(FileLogEvent::Skipped { bytes: 5 }).unwrap(),
            serde_json::json!({ "type": "skipped", "bytes": 5 })
        );
    }
}
