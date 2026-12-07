//! 容器日志和文件日志共用的行缓冲：按换行切行，攒起来批量推给前端。

use std::collections::VecDeque;

use serde::Serialize;

/// 一批最多推送的行数，和前端最多保留的行数一致，更早的推过去也会被丢掉。
pub const MAX_LINES: usize = 5000;
/// 单行最长的字节数；没有换行的输出攒到这么长也先作为一行推送。
pub const MAX_LINE: usize = 16 * 1024;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LogLine {
    pub text: String,
    /// 来自标准错误。
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub err: bool,
}

/// 还没推送的日志行，最多保留最近 MAX_LINES 行。
#[derive(Default)]
pub struct Batch {
    /// 还没有换行的半行，标准输出和标准错误分开攒。
    partial: [Vec<u8>; 2],
    lines: VecDeque<LogLine>,
}

impl Batch {
    pub fn feed(&mut self, err: bool, data: &[u8]) {
        for chunk in data.split_inclusive(|&b| b == b'\n') {
            let (mut text, end) = match chunk.strip_suffix(b"\n") {
                Some(t) => (t, true),
                None => (chunk, false),
            };
            loop {
                let buf = &mut self.partial[err as usize];
                let n = text.len().min(MAX_LINE - buf.len());
                buf.extend_from_slice(&text[..n]);
                text = &text[n..];
                if buf.len() < MAX_LINE {
                    break;
                }
                let line = std::mem::take(buf);
                self.push(err, &line);
            }
            if end {
                let line = std::mem::take(&mut self.partial[err as usize]);
                self.push(err, &line);
            }
        }
    }

    /// 输出结束：没有换行的最后半行也作为一行。
    pub fn finish(&mut self) {
        for err in [false, true] {
            let line = std::mem::take(&mut self.partial[err as usize]);
            if !line.is_empty() {
                self.push(err, &line);
            }
        }
    }

    /// 丢掉还没有换行的半行。
    pub fn drop_partial(&mut self) {
        self.partial = Default::default();
    }

    fn push(&mut self, err: bool, line: &[u8]) {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        self.lines.push_back(LogLine {
            text: String::from_utf8_lossy(line).into_owned(),
            err,
        });
        if self.lines.len() > MAX_LINES {
            self.lines.pop_front();
        }
    }

    pub fn take(&mut self) -> Vec<LogLine> {
        std::mem::take(&mut self.lines).into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batches_lines() {
        let mut b = Batch::default();
        b.feed(false, b"one\r\ntw");
        b.feed(true, b"oops\n");
        b.feed(false, b"o\n\nthree");
        assert_eq!(
            b.take(),
            vec![
                LogLine {
                    text: "one".into(),
                    err: false
                },
                LogLine {
                    text: "oops".into(),
                    err: true
                },
                LogLine {
                    text: "two".into(),
                    err: false
                },
                LogLine {
                    text: "".into(),
                    err: false
                },
            ]
        );
        b.finish();
        assert_eq!(
            b.take(),
            vec![LogLine {
                text: "three".into(),
                err: false
            }]
        );

        b.feed(false, &vec![b'x'; MAX_LINE + 10]);
        b.finish();
        let lines = b.take();
        assert_eq!(lines.len(), 2, "超长的行拆开推送");
        assert_eq!(lines[0].text.len(), MAX_LINE);

        for i in 0..MAX_LINES + 5 {
            b.feed(false, format!("{i}\n").as_bytes());
        }
        let lines = b.take();
        assert_eq!(lines.len(), MAX_LINES);
        assert_eq!(lines[0].text, "5", "只保留最近的");
    }

    #[test]
    fn multibyte_across_chunks() {
        let mut b = Batch::default();
        let text = "中文日志\n".as_bytes();
        b.feed(false, &text[..4]);
        b.feed(false, &text[4..]);
        assert_eq!(b.take()[0].text, "中文日志");

        b.feed(false, b"half");
        b.drop_partial();
        b.feed(false, b"next\n");
        assert_eq!(b.take()[0].text, "next", "丢掉的半行不再出现");
    }
}
