//! 拉取镜像：生成在服务器上执行的 docker pull 命令，解析它的输出得到层进度和失败原因。
//! 更换镜像时的拉取也用这里的层进度。不依赖 Tauri，方便单独测试。

use std::collections::{BTreeMap, VecDeque};

use super::docker_run::{clip, push_limited};

const MAX_REASON: usize = 5;
const MAX_LINE: usize = 64 * 1024;

/// 从 docker pull 的输出得到的进度。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PullUpdate {
    /// 已完成的层数和总层数。
    Progress { done: u32, total: u32 },
    /// 本机已有最新的镜像。
    UpToDate,
}

/// 按层统计 docker pull 的进度：`<层ID>: Pulling fs layer` 和 `Already exists` 计入总层数，
/// `Pull complete` 和 `Already exists` 计入已完成的层数。
#[derive(Debug, Default)]
pub struct Layers {
    layers: BTreeMap<String, bool>,
    last: (u32, u32),
}

impl Layers {
    /// 处理一行标准输出；进度有变化或已是最新时返回。
    pub fn line(&mut self, line: &str) -> Option<PullUpdate> {
        if line.starts_with("Status: Image is up to date") {
            return Some(PullUpdate::UpToDate);
        }
        let (id, status) = line.split_once(": ")?;
        if !(12..=64).contains(&id.len()) || !id.bytes().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        if status.starts_with("Pull complete") || status.starts_with("Already exists") {
            self.layers.insert(id.to_string(), true);
        } else {
            self.layers.entry(id.to_string()).or_insert(false);
        }
        let done = self.layers.values().filter(|&&d| d).count() as u32;
        let p = (done, self.layers.len() as u32);
        if p == self.last {
            return None;
        }
        self.last = p;
        Some(PullUpdate::Progress {
            done: p.0,
            total: p.1,
        })
    }
}

/// 解析单独执行的 docker pull：标准输出按行统计层进度，标准错误保留最后几行作为失败原因。
#[derive(Debug, Default)]
pub struct PullParser {
    out: Vec<u8>,
    err: Vec<u8>,
    layers: Layers,
    reason: VecDeque<String>,
}

impl PullParser {
    pub fn feed(&mut self, stderr: bool, data: &[u8]) -> Vec<PullUpdate> {
        let mut out = Vec::new();
        let mut buf = std::mem::take(if stderr { &mut self.err } else { &mut self.out });
        buf.extend_from_slice(data);
        let mut start = 0;
        while let Some(n) = buf[start..].iter().position(|&b| b == b'\n') {
            let line = String::from_utf8_lossy(&buf[start..start + n]).into_owned();
            self.line(stderr, line.trim_end_matches('\r'), &mut out);
            start += n + 1;
        }
        buf.drain(..start);
        if buf.len() > MAX_LINE {
            let line = String::from_utf8_lossy(&buf).into_owned();
            buf.clear();
            self.line(stderr, &line, &mut out);
        }
        *(if stderr { &mut self.err } else { &mut self.out }) = buf;
        out
    }

    /// 输出结束后处理最后一行没有换行的内容。
    pub fn finish(&mut self) -> Vec<PullUpdate> {
        let mut out = Vec::new();
        for stderr in [false, true] {
            let rest = std::mem::take(if stderr { &mut self.err } else { &mut self.out });
            if !rest.is_empty() {
                let line = String::from_utf8_lossy(&rest).into_owned();
                self.line(stderr, line.trim_end_matches('\r'), &mut out);
            }
        }
        out
    }

    /// 失败原因：标准错误的最后几行。
    pub fn reason(&self) -> Vec<String> {
        self.reason.iter().cloned().collect()
    }

    fn line(&mut self, stderr: bool, line: &str, out: &mut Vec<PullUpdate>) {
        if stderr {
            if !line.trim().is_empty() {
                push_limited(&mut self.reason, clip(line), MAX_REASON);
            }
        } else if let Some(u) = self.layers.line(line) {
            out.push(u);
        }
    }
}

/// 拉取镜像的命令。标准输入在 channel 关闭时被服务器关闭，后台的 cat 读到结尾就结束 docker pull，
/// 取消或连接断开后拉取不会继续留在服务器上。image 必须先用 [`super::docker_run::valid_image`] 检查过，
/// 里面没有引号和空格，可以直接写进单引号里的脚本。用 sh -c 执行，不受用户登录 shell 语法的影响。
pub fn pull_command(sudo: bool, image: &str) -> String {
    let d = if sudo { "sudo -n docker" } else { "docker" };
    format!(
        "sh -c 'exec 3<&0; {d} pull -- {image} & p=$!; \
         {{ cat <&3 >/dev/null 2>&1; kill $p 2>/dev/null; }} & w=$!; \
         wait $p; s=$?; kill $w 2>/dev/null; exit $s'"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_layers() {
        let mut p = PullParser::default();
        let mut got = p.feed(false, b"1.27: Pulling from library/nginx\na2abf6c4d29d: Pulling fs la");
        got.extend(p.feed(false, b"yer\na9edb18cadd1: Already exists\na2abf6c4d29d: Downloading 1MB\n"));
        got.extend(p.feed(false, b"a2abf6c4d29d: Pull complete\nDigest: sha256:x\nStatus: Downloaded newer image for nginx:1.27\n"));
        assert_eq!(
            got,
            vec![
                PullUpdate::Progress { done: 0, total: 1 },
                PullUpdate::Progress { done: 1, total: 2 },
                PullUpdate::Progress { done: 2, total: 2 },
            ]
        );
        assert!(p.reason().is_empty());

        let mut p = PullParser::default();
        let got = p.feed(false, b"Digest: sha256:x\r\nStatus: Image is up to date for nginx:1.27\r\n");
        assert_eq!(got, vec![PullUpdate::UpToDate]);
    }

    #[test]
    fn keeps_last_error_lines() {
        let mut p = PullParser::default();
        p.feed(true, b"Error response from daemon: manifest for nginx:1.99 not found: manifest unknown");
        assert!(p.reason().is_empty(), "没有换行时先攒着");
        assert!(p.finish().is_empty());
        assert_eq!(p.reason(), vec!["Error response from daemon: manifest for nginx:1.99 not found: manifest unknown"]);

        let mut p = PullParser::default();
        let lines: String = (1..=8).map(|i| format!("line {i}\n\n")).collect();
        p.feed(true, lines.as_bytes());
        assert_eq!(p.reason(), vec!["line 4", "line 5", "line 6", "line 7", "line 8"]);
    }

    #[test]
    fn command() {
        let cmd = pull_command(true, "registry.example.com:5000/team/app:v1");
        assert!(cmd.contains("sudo -n docker pull -- registry.example.com:5000/team/app:v1 &"));
        assert_eq!(cmd.matches('\'').count(), 2, "整个脚本在一对单引号里");
        assert!(pull_command(false, "nginx").contains("exec 3<&0; docker pull -- nginx &"));
    }
}
