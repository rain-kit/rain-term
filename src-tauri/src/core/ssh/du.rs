//! 用服务器上的 du 统计子目录大小：服务器本地统计，只要一次往返，比经 SFTP 逐层列目录快得多。
//! 只用 GNU du（需要 -0、-b、-x、-d），其他实现探测不通过，由调用方改用 SFTP 统计。

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use russh::ChannelMsg;
use tokio_util::sync::CancellationToken;

use super::{SshClient, SshError};

/// 一次统计的最长时间，超时后服务器上的 du 被 timeout 结束，没统计完的子目录不给结果。
pub const TIMEOUT_SECS: u64 = 30;
/// 服务器没有 timeout 命令时，本地多等这么久再关闭 channel。
const LOCAL_GRACE: Duration = Duration::from_secs(5);
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
/// 脚本先输出这个标记，之前的内容（如 .bashrc 打印的）丢弃。
const MARKER: &[u8] = b"#rt-du\0";
/// timeout 命令超时结束时的退出码。
const TIMED_OUT: u32 = 124;
const STDERR_LIMIT: usize = 64 * 1024;

/// 一个子目录的统计结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DuEntry {
    pub name: String,
    /// 其中全部文件的实际大小之和；硬链接只算一次。
    pub bytes: u64,
    /// 其中有目录没有权限读取，实际可能更大。
    pub partial: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DuEnd {
    Done,
    TimedOut,
    Cancelled,
}

/// 单引号包起来交给 sh。
fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

fn sudo_prefix(sudo: bool) -> &'static str {
    if sudo { "sudo -n -- " } else { "" }
}

/// 用要用的参数统计 /dev/null，能正常输出就说明支持。
fn probe_script(sudo: bool) -> String {
    format!(
        "LC_ALL=C; export LC_ALL\nprintf '#rt-du\\0'\nexec {}du -0 -b -x -d 0 -- /dev/null\n",
        sudo_prefix(sudo)
    )
}

/// 列出 dir 下每个子目录的合计；-x 不进入其他文件系统，挂载点（如 /proc、网络盘）不出现在结果里。
fn du_script(dir: &str, sudo: bool) -> String {
    format!(
        "LC_ALL=C; export LC_ALL\nprintf '#rt-du\\0'\n\
         if command -v timeout >/dev/null 2>&1; then t='timeout {TIMEOUT_SECS}'; else t=''; fi\n\
         exec $t {}du -0 -b -x -d 1 -- {}\n",
        sudo_prefix(sudo),
        quote(dir)
    )
}

/// 标记之后的内容；没有标记时为 None。
fn after_marker(out: &[u8]) -> Option<&[u8]> {
    let i = out.windows(MARKER.len()).position(|w| w == MARKER)?;
    Some(&out[i + MARKER.len()..])
}

/// 解析 du 的输出：标准输出每条是 `字节数\t路径\0`，标准错误里是读不了的目录。
struct Parser {
    dir: String,
    out: Vec<u8>,
    started: bool,
    err: Vec<u8>,
    err_total: usize,
    sizes: HashMap<String, u64>,
    partial: HashSet<String>,
}

impl Parser {
    fn new(dir: &str) -> Self {
        Parser {
            dir: dir.to_string(),
            out: Vec::new(),
            started: false,
            err: Vec::new(),
            err_total: 0,
            sizes: HashMap::new(),
            partial: HashSet::new(),
        }
    }

    /// path 相对 dir 的部分；就是 dir 本身或不在 dir 下时为 None。
    fn relative<'a>(&self, path: &'a str) -> Option<&'a str> {
        let rest = path.strip_prefix(self.dir.as_str())?;
        let rest = if self.dir.ends_with('/') {
            rest
        } else {
            rest.strip_prefix('/')?
        };
        (!rest.is_empty()).then_some(rest)
    }

    fn stdout(&mut self, data: &[u8], emit: &mut impl FnMut(DuEntry)) {
        self.out.extend_from_slice(data);
        if !self.started {
            let Some(rest) = after_marker(&self.out) else {
                return;
            };
            self.out = rest.to_vec();
            self.started = true;
        }
        while let Some(i) = self.out.iter().position(|&b| b == 0) {
            let record: Vec<u8> = self.out.drain(..=i).collect();
            self.record(&record[..i], emit);
        }
    }

    fn record(&mut self, record: &[u8], emit: &mut impl FnMut(DuEntry)) {
        let Ok(text) = std::str::from_utf8(record) else {
            return;
        };
        let Some((bytes, path)) = text.split_once('\t') else {
            return;
        };
        let name = self.relative(path).filter(|r| !r.contains('/'));
        let (Ok(bytes), Some(name)) = (bytes.parse::<u64>(), name) else {
            return;
        };
        let name = name.to_string();
        self.sizes.insert(name.clone(), bytes);
        emit(DuEntry {
            partial: self.partial.contains(&name),
            name,
            bytes,
        });
    }

    /// `du: cannot read directory '/a/b/c': Permission denied`，把 b 记为不完整；已经给出结果的再发一次。
    fn stderr(&mut self, data: &[u8], emit: &mut impl FnMut(DuEntry)) {
        if self.err_total >= STDERR_LIMIT {
            return;
        }
        self.err_total += data.len();
        self.err.extend_from_slice(data);
        while let Some(i) = self.err.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = self.err.drain(..=i).collect();
            let line = String::from_utf8_lossy(&line);
            let Some(path) = line.split('\'').nth(1) else {
                continue;
            };
            let Some(name) = self
                .relative(path)
                .and_then(|r| r.split('/').next())
                .map(str::to_string)
            else {
                continue;
            };
            if !self.partial.insert(name.clone()) {
                continue;
            }
            if let Some(&bytes) = self.sizes.get(&name) {
                emit(DuEntry {
                    name,
                    bytes,
                    partial: true,
                });
            }
        }
    }
}

impl SshClient {
    /// 能否用 du 统计目录大小；sudo 为 true 时检查能否用免密 sudo 运行。
    pub async fn du_supported(&self, sudo: bool) -> bool {
        let script = probe_script(sudo);
        let run = self.exec_output("sh", script.as_bytes(), 4096);
        match tokio::time::timeout(PROBE_TIMEOUT, run).await {
            Ok(Ok(out)) => after_marker(&out) == Some(b"0\t/dev/null\0".as_slice()),
            _ => false,
        }
    }

    /// 统计 dir 下每个子目录的大小，每统计完一个就交给 on_entry。
    /// 被取消或本地超时时关闭 channel，服务器上的 du 下次输出时就会退出。
    pub async fn du_children(
        &self,
        dir: &str,
        sudo: bool,
        cancel: &CancellationToken,
        mut on_entry: impl FnMut(DuEntry),
    ) -> Result<DuEnd, SshError> {
        let mut channel = self.handle.channel_open_session().await?;
        channel.exec(false, "sh").await?;
        channel.data(du_script(dir, sudo).as_bytes()).await?;
        channel.eof().await?;
        let mut parser = Parser::new(dir);
        let mut status = None;
        let deadline = tokio::time::sleep(Duration::from_secs(TIMEOUT_SECS) + LOCAL_GRACE);
        tokio::pin!(deadline);
        loop {
            let msg = tokio::select! {
                _ = cancel.cancelled() => {
                    let _ = channel.close().await;
                    return Ok(DuEnd::Cancelled);
                }
                _ = &mut deadline => {
                    let _ = channel.close().await;
                    return Ok(DuEnd::TimedOut);
                }
                m = channel.wait() => m,
            };
            match msg {
                Some(ChannelMsg::Data { data }) => parser.stdout(&data, &mut on_entry),
                Some(ChannelMsg::ExtendedData { data, ext: 1 }) => {
                    parser.stderr(&data, &mut on_entry)
                }
                Some(ChannelMsg::ExitStatus { exit_status }) => status = Some(exit_status),
                Some(ChannelMsg::Close) | None => break,
                _ => {}
            }
        }
        Ok(if status == Some(TIMED_OUT) {
            DuEnd::TimedOut
        } else {
            DuEnd::Done
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(dir: &str, out: &[&[u8]], err: &[&[u8]]) -> Vec<DuEntry> {
        let mut p = Parser::new(dir);
        let mut got = Vec::new();
        for chunk in out {
            p.stdout(chunk, &mut |e| got.push(e));
        }
        for chunk in err {
            p.stderr(chunk, &mut |e| got.push(e));
        }
        got
    }

    fn entry(name: &str, bytes: u64, partial: bool) -> DuEntry {
        DuEntry {
            name: name.into(),
            bytes,
            partial,
        }
    }

    #[test]
    fn parses_records_after_marker() {
        let got = run(
            "/home/u",
            &[
                b"hello from bashrc\n#rt-",
                b"du\x0012\t/home/u/a\x00",
                b"34\t/home/u/b c\x005",
                b"6\t/home/u\x00",
            ],
            &[],
        );
        assert_eq!(
            got,
            [entry("a", 12, false), entry("b c", 34, false)],
            "合计行（目录本身）不算"
        );
    }

    #[test]
    fn root_dir_paths() {
        let got = run("/", &[b"#rt-du\x007\t/usr\x00100\t/\x00"], &[]);
        assert_eq!(got, [entry("usr", 7, false)]);
    }

    #[test]
    fn ignores_garbage() {
        let got = run(
            "/d",
            &[b"#rt-du\x00x\t/d/a\x009\t/other/b\x008\t/d/x/y\x00\xff\t/d/z\x003\t/dz\x00"],
            &[],
        );
        assert!(got.is_empty(), "{got:?}");
        assert!(
            run("/d", &[b"1\t/d/a\x00"], &[]).is_empty(),
            "没有标记时不解析"
        );
    }

    #[test]
    fn stderr_marks_partial() {
        let got = run(
            "/srv",
            &[b"#rt-du\x0010\t/srv/a\x00"],
            &[
                b"du: cannot read directory '/srv/a/deep/x': Permission denied\n",
                b"du: cannot read directory '/srv/a/other': Permission denied\ndu: cannot read directory '/srv/b'",
                b": Permission denied\n",
            ],
        );
        assert_eq!(
            got,
            [entry("a", 10, false), entry("a", 10, true)],
            "已经给出的结果再发一次，只发一次"
        );

        let mut p = Parser::new("/srv");
        let mut got = Vec::new();
        p.stderr(
            b"du: cannot read directory '/srv/b/x': Permission denied\n",
            &mut |e| got.push(e),
        );
        p.stdout(b"#rt-du\x005\t/srv/b\x00", &mut |e| got.push(e));
        assert_eq!(got, [entry("b", 5, true)], "错误先到时结果直接带上不完整");
    }

    #[test]
    fn scripts_quote_dir() {
        let s = du_script("/data/it's", true);
        assert!(
            s.contains(r"sudo -n -- du -0 -b -x -d 1 -- '/data/it'\''s'"),
            "{s}"
        );
        assert!(s.contains("timeout 30"));
        assert!(!du_script("/x", false).contains("sudo"));
        assert!(probe_script(false).contains("du -0 -b -x -d 0 -- /dev/null"));
    }
}
