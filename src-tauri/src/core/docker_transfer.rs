//! 拉取和推送镜像：生成在服务器上执行的 docker pull / docker push 命令，解析输出得到层进度和失败原因。
//! 更换镜像时的拉取也用这里的层进度。不依赖 Tauri，方便单独测试。

use std::collections::{BTreeMap, VecDeque};

use super::docker_run::{clip, push_limited};

const MAX_REASON: usize = 5;
const MAX_LINE: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Direction {
    #[default]
    Pull,
    Push,
}

/// 从输出得到的进度。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Update {
    /// 已完成的层数和总层数。
    Progress { done: u32, total: u32 },
    /// 拉取时本机已有最新的镜像。
    UpToDate,
    /// 要求停止时被服务器拒绝，命令还在运行。
    StopRefused,
}

/// 按层统计进度：出现过的层都计入总层数。拉取时 `Pull complete`、`Already exists` 算完成，
/// 推送时 `Pushed`、`Layer already exists`、`Mounted from` 算完成。
#[derive(Debug, Default)]
pub struct Layers {
    dir: Direction,
    layers: BTreeMap<String, bool>,
    last: (u32, u32),
}

impl Layers {
    pub fn new(dir: Direction) -> Self {
        Layers {
            dir,
            ..Default::default()
        }
    }

    /// 处理一行标准输出；进度有变化或已是最新时返回。
    pub fn line(&mut self, line: &str) -> Option<Update> {
        if self.dir == Direction::Pull && line.starts_with("Status: Image is up to date") {
            return Some(Update::UpToDate);
        }
        let (id, status) = line.split_once(": ")?;
        if !(12..=64).contains(&id.len()) || !id.bytes().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        // 版本号是提交哈希时，`版本: Pulling from ...` 和 `版本: digest: ...` 看起来也像一层。
        if status.starts_with("Pulling from ") || status.starts_with("digest: ") {
            return None;
        }
        let done: &[&str] = match self.dir {
            Direction::Pull => &["Pull complete", "Already exists"],
            Direction::Push => &["Pushed", "Layer already exists", "Mounted from"],
        };
        if done.iter().any(|d| status.starts_with(d)) {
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
        Some(Update::Progress {
            done: p.0,
            total: p.1,
        })
    }
}

/// 解析单独执行的拉取或推送：标准输出按行统计层进度，标准错误保留最后几行作为失败原因。
#[derive(Debug, Default)]
pub struct TransferParser {
    out: Vec<u8>,
    err: Vec<u8>,
    layers: Layers,
    reason: VecDeque<String>,
    refused: bool,
}

impl TransferParser {
    pub fn new(dir: Direction) -> Self {
        TransferParser {
            layers: Layers::new(dir),
            ..Default::default()
        }
    }

    pub fn feed(&mut self, stderr: bool, data: &[u8]) -> Vec<Update> {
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
    pub fn finish(&mut self) -> Vec<Update> {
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

    /// 要求停止时被拒绝过，之后的失败不是取消造成的。
    pub fn stop_refused(&self) -> bool {
        self.refused
    }

    fn line(&mut self, stderr: bool, line: &str, out: &mut Vec<Update>) {
        if stderr {
            if !line.trim().is_empty() {
                push_limited(&mut self.reason, clip(line), MAX_REASON);
            }
        } else if line == STOP_REFUSED {
            self.refused = true;
            out.push(Update::StopRefused);
        } else if let Some(u) = self.layers.line(line) {
            out.push(u);
        }
    }
}

fn docker(sudo: bool) -> &'static str {
    if sudo { "sudo -n docker" } else { "docker" }
}

/// 停止被拒绝时脚本输出的一行。
const STOP_REFUSED: &str = "#rt-stop-refused";

/// 定义 shell 函数 `stop PID`，结束后台执行的 docker 命令；返回非 0 表示没有权限，命令还在运行。
/// 旧版 sudo 以 root 身份运行，当前用户不能给它发信号，它也不转发同一个进程组发来的信号，所以用 sudo 结束它下面的 docker；
/// sudo 只允许执行 docker 时退回普通的 kill，新版 sudo 接受。写在一行里并且没有单引号，可以放进 sh -c '...'。
pub(crate) fn stop_fn(sudo: bool) -> &'static str {
    if sudo {
        r#"kids() { for f in $(grep -ls "^PPid:[[:space:]]*$1\$" /proc/[0-9]*/status); do f=${f#/proc/}; echo ${f%/status}; kids ${f%/status}; done; }; stop() { sudo -n kill $(kids $1) $1 2>/dev/null || kill $1 2>/dev/null || sudo -n kill -0 $1 2>/dev/null || [ ! -d /proc/$1 ]; }; "#
    } else {
        "stop() { kill $1 2>/dev/null || [ ! -d /proc/$1 ]; }; "
    }
}

/// 在后台执行 run 并等它结束。标准输入收到一行（取消）或被关闭（连接断开、程序退出）时结束 run，不会继续留在服务器上；
/// 取消时不关闭 channel，结束被拒绝时输出 [`STOP_REFUSED`]。before 在前台先执行，失败时直接退出。
/// 用 sh -c 执行，不受用户登录 shell 语法的影响。
fn cancellable(sudo: bool, before: &str, run: &str) -> String {
    let stop = stop_fn(sudo);
    format!(
        "sh -c 'exec 3<&0; {stop}{before}{run} & p=$!; \
         {{ read -r x <&3; stop $p || echo \"{STOP_REFUSED}\"; }} & w=$!; \
         wait $p; s=$?; kill $w 2>/dev/null; exit $s'"
    )
}
/// 拉取镜像的命令。image 必须先用 [`super::docker_run::valid_image`] 检查过，
/// 里面没有引号和空格，可以直接写进单引号里的脚本。
pub fn pull_command(sudo: bool, image: &str) -> String {
    cancellable(sudo, "", &format!("{} pull -- {image}", docker(sudo)))
}

/// 仅脚本自己的校验使用此退出码。
pub const TAG_CHANGED: u32 = 73;

/// 标签在确认期间可能被重用。先核对来源，按完整 ID 打标签，推送前再核对目标（包括原名推送）。
/// 镜像名的要求同 [`pull_command`]；source_id 必须是校验过的完整镜像 ID。
pub fn push_command(sudo: bool, source: &str, source_id: &str, target: &str) -> String {
    let d = docker(sudo);
    let check = |name: &str| {
        format!(
            "id=$({d} image inspect --format \"{{{{.Id}}}}\" -- {name}) || exit $?; [ \"$id\" = {source_id} ] || exit {TAG_CHANGED}; "
        )
    };
    let mut before = String::new();
    if source != target {
        before.push_str(&check(source));
        before.push_str(&format!("{d} tag -- {source_id} {target} || exit $?; "));
    }
    before.push_str(&check(target));
    cancellable(sudo, &before, &format!("{d} push -- {target}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_pull_layers() {
        let mut p = TransferParser::new(Direction::Pull);
        let mut got = p.feed(
            false,
            b"1.27: Pulling from library/nginx\na2abf6c4d29d: Pulling fs la",
        );
        got.extend(p.feed(
            false,
            b"yer\na9edb18cadd1: Already exists\na2abf6c4d29d: Downloading 1MB\n",
        ));
        got.extend(p.feed(false, b"a2abf6c4d29d: Pull complete\nDigest: sha256:x\nStatus: Downloaded newer image for nginx:1.27\n"));
        assert_eq!(
            got,
            vec![
                Update::Progress { done: 0, total: 1 },
                Update::Progress { done: 1, total: 2 },
                Update::Progress { done: 2, total: 2 },
            ]
        );
        assert!(p.reason().is_empty());

        let mut p = TransferParser::new(Direction::Pull);
        let got = p.feed(
            false,
            b"Digest: sha256:x\r\nStatus: Image is up to date for nginx:1.27\r\n",
        );
        assert_eq!(got, vec![Update::UpToDate]);
    }

    #[test]
    fn counts_push_layers() {
        let mut p = TransferParser::new(Direction::Push);
        let got = p.feed(
            false,
            b"The push refers to repository [registry.example.com/team/app]\n\
              5f70bf18a086: Preparing\n\
              e2eb06d8af82: Preparing\n\
              5f70bf18a086: Layer already exists\n\
              e2eb06d8af82: Pushing  1.2MB/3MB\n\
              e2eb06d8af82: Pushed\n\
              v1: digest: sha256:0123456789abcdef size: 1570\n",
        );
        assert_eq!(
            got,
            vec![
                Update::Progress { done: 0, total: 1 },
                Update::Progress { done: 0, total: 2 },
                Update::Progress { done: 1, total: 2 },
                Update::Progress { done: 2, total: 2 },
            ]
        );
        let mut p = TransferParser::new(Direction::Push);
        assert!(
            p.feed(false, b"Status: Image is up to date for x\n")
                .is_empty(),
            "推送没有已是最新"
        );
        assert_eq!(
            p.feed(false, b"4f4fb700ef54: Mounted from library/alpine\n"),
            vec![Update::Progress { done: 1, total: 1 }]
        );
    }

    #[test]
    fn hex_tags_are_not_layers() {
        let mut p = TransferParser::new(Direction::Pull);
        let got = p.feed(false, b"0123456789abcdef: Pulling from team/app\na2abf6c4d29d: Pulling fs layer\na2abf6c4d29d: Pull complete\n");
        assert_eq!(
            got,
            vec![
                Update::Progress { done: 0, total: 1 },
                Update::Progress { done: 1, total: 1 }
            ]
        );

        let mut p = TransferParser::new(Direction::Push);
        let got = p.feed(
            false,
            b"5f70bf18a086: Pushed\n0123456789abcdef: digest: sha256:0123 size: 1570\n",
        );
        assert_eq!(got, vec![Update::Progress { done: 1, total: 1 }]);
    }

    #[test]
    fn reports_refused_stop() {
        let mut p = TransferParser::new(Direction::Pull);
        assert_eq!(
            p.feed(false, b"#rt-stop-refused\n"),
            vec![Update::StopRefused]
        );
        assert!(p.stop_refused());
        let mut p = TransferParser::new(Direction::Pull);
        assert!(
            p.feed(true, b"#rt-stop-refused\n").is_empty(),
            "只认标准输出"
        );
        assert!(!p.stop_refused());
    }

    #[test]
    fn keeps_last_error_lines() {
        let mut p = TransferParser::new(Direction::Pull);
        p.feed(
            true,
            b"Error response from daemon: manifest for nginx:1.99 not found: manifest unknown",
        );
        assert!(p.reason().is_empty(), "没有换行时先攒着");
        assert!(p.finish().is_empty());
        assert_eq!(
            p.reason(),
            vec!["Error response from daemon: manifest for nginx:1.99 not found: manifest unknown"]
        );

        let mut p = TransferParser::new(Direction::Push);
        let lines: String = (1..=8).map(|i| format!("line {i}\n\n")).collect();
        p.feed(true, lines.as_bytes());
        assert_eq!(
            p.reason(),
            vec!["line 4", "line 5", "line 6", "line 7", "line 8"]
        );
    }

    #[test]
    #[cfg(any(target_os = "linux", windows))]
    fn moved_tag_stops_before_push() {
        let selected = format!("sha256:{}", "a".repeat(64));
        let moved = format!("sha256:{}", "b".repeat(64));
        for target in ["app:latest", "app:release"] {
            let cmd = push_command(false, "app:latest", &selected, target);
            let body = cmd
                .strip_prefix("sh -c '")
                .unwrap()
                .strip_suffix('\'')
                .unwrap();
            // 驱动真实的校验分支，但用 shell 函数拦截所有 Docker 命令。
            let mock = format!(
                "docker() {{ case \"$1\" in image) echo {moved} ;; *) echo unexpected: \"$*\"; exit 2 ;; esac; }}\n"
            );
            let result = std::process::Command::new("sh")
                .arg("-c")
                .arg(mock + body)
                .output();
            if cfg!(windows)
                && result
                    .as_ref()
                    .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
            {
                return;
            }
            let out = result.unwrap();
            assert_eq!(out.status.code(), Some(TAG_CHANGED as i32));
            assert!(out.stdout.is_empty(), "不能执行 tag 或 push");
        }
    }

    #[test]
    fn commands() {
        let cmd = pull_command(true, "registry.example.com:5000/team/app:v1");
        assert!(cmd.starts_with("sh -c 'exec 3<&0; kids() {"));
        assert!(
            cmd.contains("sudo -n kill $(kids $1) $1 2>/dev/null"),
            "sudo 不转发信号，要结束它下面的 docker"
        );
        assert!(cmd.contains("}; sudo -n docker pull -- registry.example.com:5000/team/app:v1 &"));
        assert_eq!(cmd.matches('\'').count(), 2, "整个脚本在一对单引号里");
        let cmd = pull_command(false, "nginx");
        assert!(cmd.contains("}; docker pull -- nginx &") && !cmd.contains("sudo"));

        let id = format!("sha256:{}", "1".repeat(64));
        assert!(super::super::docker_run::valid_image_id(&id));
        assert!(!super::super::docker_run::valid_image_id("sha256:abc"));
        let cmd = push_command(false, "app:v1", &id, "registry.example.com/team/app:v1");
        let (before, after) = cmd
            .split_once(&format!(
                "docker tag -- {id} registry.example.com/team/app:v1"
            ))
            .unwrap();
        assert!(before.contains("-- app:v1)"));
        assert!(before.contains(&format!("[ \"$id\" = {id} ] || exit {TAG_CHANGED}")));
        assert!(after.contains("-- registry.example.com/team/app:v1)"));
        assert!(after.contains(&format!(
            "exit {TAG_CHANGED}; docker push -- registry.example.com/team/app:v1 &"
        )));
        assert_eq!(cmd.matches('\'').count(), 2);
        let cmd = push_command(true, "team/app:v1", &id, "team/app:v1");
        assert!(!cmd.contains(" tag "), "名称相同时不打新名称");
        assert!(cmd.contains(&format!(
            "[ \"$id\" = {id} ] || exit {TAG_CHANGED}; sudo -n docker push -- team/app:v1 &"
        )));
    }
}
