//! Docker 容器：在终端已建立的 SSH 连接上执行 docker 命令，检测能不能用、列出容器、跟随容器日志。
//! 只支持 Linux 服务器；当前用户没有权限但可以免密 sudo 时，命令都加 sudo -n。

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;
use tracing::debug;

use super::conn::ConnService;
use super::pool::{Client, ClientPool};
use crate::core::ssh::{Output, SshError};
use crate::error::{self, ApiResult};
use crate::i18n::Msg;
use crate::util::new_id;

const DETECT_TIMEOUT: Duration = Duration::from_secs(10);
/// 带上 docker stats 时要采样一段时间，比只列容器慢。
const LIST_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_OUTPUT: usize = 4 * 1024 * 1024;
/// 日志攒这么久推送一次，日志很多时不会频繁刷新界面。
const FLUSH_INTERVAL: Duration = Duration::from_millis(100);
/// 一批最多推送的行数，和前端最多保留的行数一致，更早的推过去也会被丢掉。
const MAX_LINES: usize = 5000;
/// 单行最长的字节数；没有换行的输出攒到这么长也先作为一行推送。
const MAX_LINE: usize = 16 * 1024;
/// 打开日志时最多显示的最近行数。
const MAX_TAIL: u32 = 10000;

/// 检测脚本，从标准输入交给 sh 执行，不受用户登录 shell（如 fish）语法的影响。
const DETECT: &str = r##"LC_ALL=C; export LC_ALL
command -v docker >/dev/null 2>&1 || { echo '#missing'; exit 0; }
f='{{.Server.Version}}'
if v=$(docker version --format "$f" 2>/dev/null); then echo "#ok $v"; exit 0; fi
if command -v sudo >/dev/null 2>&1 && v=$(sudo -n docker version --format "$f" 2>/dev/null); then echo "#sudo $v"; exit 0; fi
e=$(docker version --format "$f" 2>&1 >/dev/null)
case "$e" in
  *"ermission denied"*) echo '#denied' ;;
  *"Cannot connect to the Docker daemon"*|*"daemon running"*) echo '#stopped' ;;
  *) echo '#failed' ;;
esac
printf '%s\n' "$e" | head -n 3
"##;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum DockerStatus {
    /// 可以使用；sudo 为 true 时当前用户没有权限，要通过免密 sudo 使用。
    Ok { version: String, sudo: bool },
    /// 没有安装 docker 命令。
    Missing,
    /// 没有权限访问 Docker，sudo 也需要密码或者不可用。
    Denied,
    /// Docker 守护进程没有运行。
    Stopped,
    /// 其他错误。
    Failed,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Container {
    pub id: String,
    pub name: String,
    pub image: String,
    /// running、exited、paused、restarting、created、dead 等；旧版 docker 不提供时从 status 推断。
    pub state: String,
    /// docker 给出的状态说明，如 Up 3 hours、Exited (0) 2 days ago。
    pub status: String,
    pub ports: String,
    /// 创建时间，docker 给出的原文，如 2024-01-02 10:00:00 +0800 CST。
    pub created: String,
    /// CPU 占用，100 表示占满一个核；没有要求读取占用或容器没在运行时为空。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpu: Option<f32>,
    /// 内存占用，字节。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mem: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LogLine {
    pub text: String,
    /// 来自标准错误。
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub err: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum LogEvent {
    Lines {
        lines: Vec<LogLine>,
    },
    /// docker logs 结束了（容器停止、被删除或不存在等），code 是它的退出码；一定是最后一条。
    End {
        #[serde(skip_serializing_if = "Option::is_none")]
        code: Option<u32>,
    },
    /// SSH 连接断开或命令无法执行；一定是最后一条。
    Failed {
        error: Msg,
    },
}

/// 日志的去处，commands 层把它接到 tauri::ipc::Channel。
pub type LogSink = Box<dyn Fn(LogEvent) + Send + Sync>;

/// 借用连接池里已建立的 SSH 连接，用完自动归还。
struct Lease {
    pool: Arc<ClientPool>,
    client: Arc<Client>,
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.pool.release(&self.client);
    }
}

pub struct DockerService {
    conns: Arc<ConnService>,
    pool: Arc<ClientPool>,
    logs: Mutex<HashMap<String, CancellationToken>>,
}

impl DockerService {
    pub fn new(conns: Arc<ConnService>, pool: Arc<ClientPool>) -> Arc<Self> {
        Arc::new(DockerService {
            conns,
            pool,
            logs: Mutex::default(),
        })
    }

    /// 取得连接已建立的 SSH 连接；连接没有建立时不会新建，直接报错。返回值的第二项是连接名。
    fn lease(&self, conn_id: &str) -> ApiResult<(Lease, String)> {
        let conn = self.conns.resolve(conn_id)?;
        conn.ssh_params().map_err(|m| error::CONN_INVALID.msg(m))?;
        let client = self
            .pool
            .existing(&conn.id)
            .ok_or_else(|| error::DOCKER_NOT_CONNECTED.err())?;
        let lease = Lease {
            pool: self.pool.clone(),
            client,
        };
        Ok((lease, conn.name))
    }

    /// 检测服务器上能不能用 Docker。
    pub async fn detect(&self, conn_id: &str) -> ApiResult<DockerStatus> {
        let (lease, name) = self.lease(conn_id)?;
        let out = exec(&lease.client, DETECT, DETECT_TIMEOUT).await?;
        let (status, detail) = parse_detect(&out);
        debug!(conn = %name, status = ?status, detail, "检测 Docker");
        Ok(status)
    }

    /// 列出全部容器；stats 为 true 时同时读取运行中容器的 CPU 和内存占用。
    pub async fn list(&self, conn_id: &str, sudo: bool, stats: bool) -> ApiResult<Vec<Container>> {
        let (lease, _) = self.lease(conn_id)?;
        let out = exec(&lease.client, &list_script(sudo, stats), LIST_TIMEOUT).await?;
        parse_list(&out).map_err(|e| match e {
            Bad::Docker(cause) if !cause.is_empty() => error::DOCKER_FAILED.cause(cause),
            _ => error::DOCKER_FAILED.err(),
        })
    }

    /// 显示容器最近 tail 行日志并跟随新输出，返回日志会话 ID；日志推到 sink。
    pub fn logs_open(
        self: &Arc<Self>,
        conn_id: &str,
        container: &str,
        tail: u32,
        sudo: bool,
        sink: LogSink,
    ) -> ApiResult<String> {
        if !valid_name(container) {
            return Err(error::DOCKER_BAD_NAME.err());
        }
        let (lease, name) = self.lease(conn_id)?;
        let command = logs_command(sudo, container, tail.clamp(1, MAX_TAIL));
        let id = new_id();
        let cancel = CancellationToken::new();
        self.logs.lock().unwrap().insert(id.clone(), cancel.clone());
        debug!(conn = %name, container, logs = %id, "开始跟随容器日志");

        let (svc, lid, container) = (self.clone(), id.clone(), container.to_string());
        tokio::spawn(async move {
            follow(&lease.client, &command, &sink, &cancel).await;
            svc.logs.lock().unwrap().remove(&lid);
            drop(lease);
            debug!(conn = %name, container, logs = %lid, "停止跟随容器日志");
        });
        Ok(id)
    }

    /// 停止跟随日志；不再推送任何消息。
    pub fn logs_close(&self, id: &str) {
        if let Some(c) = self.logs.lock().unwrap().remove(id) {
            c.cancel();
        }
    }

    /// 停止全部日志：程序退出、前端页面重新加载时调用，之后应再关闭连接池。
    pub fn close_all(&self) {
        for c in std::mem::take(&mut *self.logs.lock().unwrap()).values() {
            c.cancel();
        }
    }
}

/// 把脚本从标准输入交给 sh 执行，返回标准输出。
async fn exec(client: &Client, script: &str, timeout: Duration) -> ApiResult<String> {
    let run = client.ssh.exec_output("sh", script.as_bytes(), MAX_OUTPUT);
    let r = tokio::select! {
        _ = client.dead.cancelled() => return Err(error::DOCKER_NOT_CONNECTED.err()),
        r = tokio::time::timeout(timeout, run) => r,
    };
    match r {
        Err(_) => Err(error::DOCKER_FAILED.msg(msg!("err.docker.timeout", "服务器响应超时"))),
        Ok(Err(e)) => Err(error::DOCKER_FAILED.msg(e.msg())),
        Ok(Ok(out)) => Ok(String::from_utf8_lossy(&out).into_owned()),
    }
}

/// 解析检测脚本的输出，返回结果和 docker 的报错原文（只用于日志）。
fn parse_detect(text: &str) -> (DockerStatus, &str) {
    let (first, rest) = text.split_once('\n').unwrap_or((text, ""));
    let version = |v: &str| v.trim().chars().take(64).collect::<String>();
    let status = match first
        .trim_end()
        .split_once(' ')
        .unwrap_or((first.trim_end(), ""))
    {
        ("#ok", v) if !v.trim().is_empty() => DockerStatus::Ok {
            version: version(v),
            sudo: false,
        },
        ("#sudo", v) if !v.trim().is_empty() => DockerStatus::Ok {
            version: version(v),
            sudo: true,
        },
        ("#missing", _) => DockerStatus::Missing,
        ("#denied", _) => DockerStatus::Denied,
        ("#stopped", _) => DockerStatus::Stopped,
        _ => DockerStatus::Failed,
    };
    (status, rest.trim())
}

fn docker(sudo: bool) -> &'static str {
    if sudo { "sudo -n docker" } else { "docker" }
}

/// 列容器的脚本；docker ps 失败时输出 #error 和报错原文。
fn list_script(sudo: bool, stats: bool) -> String {
    let d = docker(sudo);
    let mut s = format!(
        r##"LC_ALL=C; export LC_ALL
if ! out=$({d} ps -a --no-trunc --format '{{{{json .}}}}' 2>&1); then echo '#error'; printf '%s\n' "$out" | head -n 5; exit 0; fi
echo '#ps'; printf '%s\n' "$out"
"##
    );
    if stats {
        s.push_str(&format!(
            "echo '#stats'; {d} stats --no-stream --no-trunc --format '{{{{json .}}}}' 2>/dev/null\n"
        ));
    }
    s
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
struct PsLine {
    #[serde(rename = "ID")]
    id: String,
    names: String,
    image: String,
    state: String,
    status: String,
    ports: String,
    created_at: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct StatsLine {
    #[serde(rename = "ID")]
    id: String,
    #[serde(rename = "Name")]
    name: String,
    #[serde(rename = "CPUPerc")]
    cpu: String,
    #[serde(rename = "MemUsage")]
    mem: String,
}

#[derive(Debug, PartialEq, Eq)]
enum Bad {
    /// docker ps 失败，附带报错原文。
    Docker(String),
    Invalid,
}

fn parse_list(text: &str) -> Result<Vec<Container>, Bad> {
    let mut section = "";
    let mut list = Vec::new();
    let mut stats: Vec<StatsLine> = Vec::new();
    let mut error: Vec<&str> = Vec::new();
    for line in text.lines() {
        if let m @ ("#ps" | "#stats" | "#error") = line.trim_end() {
            section = m;
            continue;
        }
        match section {
            "#error" if !line.trim().is_empty() => error.push(line.trim()),
            "#ps" => {
                if let Ok(p) = serde_json::from_str::<PsLine>(line)
                    && !p.id.is_empty()
                {
                    list.push(container(p));
                }
            }
            "#stats" => {
                if let Ok(s) = serde_json::from_str::<StatsLine>(line) {
                    stats.push(s);
                }
            }
            _ => {}
        }
    }
    if !error.is_empty() || section == "#error" {
        return Err(Bad::Docker(error.join("\n")));
    }
    if section.is_empty() {
        return Err(Bad::Invalid);
    }
    for c in &mut list {
        if let Some(s) = stats
            .iter()
            .find(|s| s.name == c.name || (!s.id.is_empty() && c.id.starts_with(&s.id)))
        {
            c.cpu = s.cpu.trim().trim_end_matches('%').parse().ok();
            c.mem = s.mem.split('/').next().and_then(parse_size);
        }
    }
    Ok(list)
}

fn container(p: PsLine) -> Container {
    let state = if p.state.is_empty() {
        state_of(&p.status).to_string()
    } else {
        p.state.to_ascii_lowercase()
    };
    Container {
        // 用过旧版 --link 时 Names 里会有多个名字，第一个是容器自己的。
        name: p.names.split(',').next().unwrap_or_default().to_string(),
        id: p.id,
        image: p.image,
        state,
        status: p.status,
        ports: p.ports,
        created: p.created_at,
        cpu: None,
        mem: None,
    }
}

/// 旧版 docker ps 没有 State，从 Status 推断。
fn state_of(status: &str) -> &'static str {
    let s = status.to_ascii_lowercase();
    if s.starts_with("up") {
        if s.contains("(paused)") {
            "paused"
        } else {
            "running"
        }
    } else if s.starts_with("restarting") {
        "restarting"
    } else if s.starts_with("exited") {
        "exited"
    } else if s.starts_with("created") {
        "created"
    } else if s.starts_with("removal") {
        "removing"
    } else if s.starts_with("dead") {
        "dead"
    } else {
        ""
    }
}

/// docker stats 的大小：12.5MiB、1.2GB、512B。
fn parse_size(s: &str) -> Option<u64> {
    let s = s.trim();
    let end = s
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(s.len());
    let n: f64 = s[..end].parse().ok()?;
    let unit: f64 = match s[end..].trim() {
        "" | "B" => 1.0,
        "KiB" => 1024.0,
        "MiB" => 1024.0 * 1024.0,
        "GiB" => 1024.0 * 1024.0 * 1024.0,
        "TiB" => 1024.0 * 1024.0 * 1024.0 * 1024.0,
        "kB" | "KB" => 1e3,
        "MB" => 1e6,
        "GB" => 1e9,
        "TB" => 1e12,
        _ => return None,
    };
    Some((n * unit) as u64)
}

/// 容器 ID 或名称会拼进 shell 命令，只允许 docker 自己允许的字符。
fn valid_name(s: &str) -> bool {
    s.len() <= 128
        && s.starts_with(|c: char| c.is_ascii_alphanumeric())
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

/// 跟随日志的命令。标准输入在 channel 关闭时被服务器关闭，后台的 cat 读到结尾就结束 docker logs，
/// 容器长时间没有输出时 docker logs 也不会一直留在服务器上。用 sh -c 执行，不受用户登录 shell 语法的影响。
fn logs_command(sudo: bool, container: &str, tail: u32) -> String {
    let d = docker(sudo);
    format!(
        "sh -c 'exec 3<&0; {d} logs --tail {tail} -t -f -- {container} & p=$!; \
         {{ cat <&3 >/dev/null 2>&1; kill $p 2>/dev/null; }} & w=$!; \
         wait $p; s=$?; kill $w 2>/dev/null; exit $s'"
    )
}

/// 跟随日志，按行攒起来定时推送，直到被关闭、命令结束或 SSH 连接断开。
async fn follow(client: &Client, command: &str, sink: &LogSink, cancel: &CancellationToken) {
    let batch = Mutex::new(Batch::default());
    let flush = || {
        let lines = batch.lock().unwrap().take();
        if !lines.is_empty() && !cancel.is_cancelled() {
            sink(LogEvent::Lines { lines });
        }
    };
    let run = client.ssh.exec_stream(command, cancel, |out, data| {
        batch.lock().unwrap().feed(out == Output::Stderr, data)
    });
    tokio::pin!(run);
    let mut tick = tokio::time::interval(FLUSH_INTERVAL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let r = loop {
        tokio::select! {
            r = &mut run => break Some(r),
            _ = tick.tick() => flush(),
            _ = client.dead.cancelled() => break None,
        }
    };
    batch.lock().unwrap().finish();
    flush();
    if cancel.is_cancelled() {
        return;
    }
    let ev = match r {
        None => LogEvent::Failed {
            error: client
                .reason()
                .unwrap_or_else(|| msg!("err.ssh.connectionLost", "连接断开")),
        },
        Some(Ok(code)) => LogEvent::End { code },
        Some(Err(SshError::Cancelled)) => return,
        Some(Err(e)) => LogEvent::Failed { error: e.msg() },
    };
    sink(ev);
}

/// 还没推送的日志行，最多保留最近 MAX_LINES 行。
#[derive(Default)]
struct Batch {
    /// 还没有换行的半行，标准输出和标准错误分开攒。
    partial: [Vec<u8>; 2],
    lines: VecDeque<LogLine>,
}

impl Batch {
    fn feed(&mut self, err: bool, data: &[u8]) {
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

    /// 命令结束：没有换行的最后半行也作为一行。
    fn finish(&mut self) {
        for err in [false, true] {
            let line = std::mem::take(&mut self.partial[err as usize]);
            if !line.is_empty() {
                self.push(err, &line);
            }
        }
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

    fn take(&mut self) -> Vec<LogLine> {
        std::mem::take(&mut self.lines).into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_results() {
        let ok = |version: &str, sudo| DockerStatus::Ok {
            version: version.into(),
            sudo,
        };
        assert_eq!(parse_detect("#ok 24.0.7\n").0, ok("24.0.7", false));
        assert_eq!(parse_detect("#sudo 27.1.1\n").0, ok("27.1.1", true));
        assert_eq!(parse_detect("#missing\n").0, DockerStatus::Missing);
        let (s, detail) = parse_detect(
            "#denied\npermission denied while trying to connect to the Docker daemon socket\n",
        );
        assert_eq!(s, DockerStatus::Denied);
        assert!(detail.starts_with("permission denied"));
        assert_eq!(
            parse_detect("#stopped\nCannot connect\n").0,
            DockerStatus::Stopped
        );
        assert_eq!(parse_detect("#ok \n").0, DockerStatus::Failed, "没有版本号");
        assert_eq!(parse_detect("").0, DockerStatus::Failed);
        assert_eq!(parse_detect("bash: sh: not found").0, DockerStatus::Failed);
    }

    #[test]
    fn status_json() {
        assert_eq!(
            serde_json::to_value(DockerStatus::Ok {
                version: "24.0.7".into(),
                sudo: true
            })
            .unwrap(),
            serde_json::json!({ "state": "ok", "version": "24.0.7", "sudo": true })
        );
        assert_eq!(
            serde_json::to_value(DockerStatus::Missing).unwrap(),
            serde_json::json!({ "state": "missing" })
        );
    }

    const PS: &str = concat!(
        r#"{"Command":"\"/docker-entrypoint.…\"","CreatedAt":"2024-01-02 10:00:00 +0800 CST","ID":"aaa111","Image":"nginx:1.25","Labels":"","Names":"web","Ports":"0.0.0.0:80->80/tcp","State":"running","Status":"Up 3 hours"}"#,
        "\n",
        r#"{"CreatedAt":"2024-01-01 09:00:00 +0800 CST","ID":"bbb222","Image":"redis","Names":"cache,web/cache","Ports":"","Status":"Exited (0) 2 days ago"}"#,
        "\n",
    );

    #[test]
    fn parses_containers() {
        let text = format!(
            "#ps\n{PS}WARNING: something\n#stats\n\
             {{\"ID\":\"aaa111\",\"Name\":\"web\",\"CPUPerc\":\"12.50%\",\"MemUsage\":\"12.5MiB / 7.6GiB\"}}\n"
        );
        let list = parse_list(&text).unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].name, "web");
        assert_eq!(list[0].state, "running");
        assert_eq!(list[0].ports, "0.0.0.0:80->80/tcp");
        assert_eq!(list[0].cpu, Some(12.5));
        assert_eq!(list[0].mem, Some((12.5 * 1024.0 * 1024.0) as u64));
        assert_eq!(list[1].name, "cache", "只取第一个名字");
        assert_eq!(list[1].state, "exited", "没有 State 时从 Status 推断");
        assert_eq!(list[1].cpu, None);

        assert_eq!(parse_list("#ps\n").unwrap(), vec![], "没有容器");
        assert_eq!(parse_list("").unwrap_err(), Bad::Invalid);
        assert_eq!(
            parse_list("#error\npermission denied\n").unwrap_err(),
            Bad::Docker("permission denied".into())
        );
    }

    #[test]
    fn states_and_sizes() {
        assert_eq!(state_of("Up 5 minutes (Paused)"), "paused");
        assert_eq!(state_of("Up 2 hours (healthy)"), "running");
        assert_eq!(state_of("Restarting (1) 3 seconds ago"), "restarting");
        assert_eq!(state_of("Created"), "created");
        assert_eq!(parse_size("512B"), Some(512));
        assert_eq!(parse_size("1.5KiB"), Some(1536));
        assert_eq!(parse_size(" 2GB "), Some(2_000_000_000));
        assert_eq!(parse_size("--"), None);
    }

    #[test]
    fn container_names() {
        assert!(valid_name("web"));
        assert!(valid_name("my_app.1-x"));
        assert!(valid_name(&"a".repeat(64)));
        assert!(!valid_name(""));
        assert!(!valid_name("-f"));
        assert!(!valid_name("a;rm -rf /"));
        assert!(!valid_name("a'b"));
        assert!(!valid_name("a$(id)"));
        let cmd = logs_command(true, "web", 500);
        assert!(cmd.contains("sudo -n docker logs --tail 500 -t -f -- web &"));
        assert_eq!(cmd.matches('\'').count(), 2, "整个脚本在一对单引号里");
    }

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
    fn event_json() {
        let ev = LogEvent::Lines {
            lines: vec![
                LogLine {
                    text: "a".into(),
                    err: false,
                },
                LogLine {
                    text: "b".into(),
                    err: true,
                },
            ],
        };
        assert_eq!(
            serde_json::to_value(&ev).unwrap(),
            serde_json::json!({ "type": "lines", "lines": [{ "text": "a" }, { "text": "b", "err": true }] })
        );
        assert_eq!(
            serde_json::to_value(LogEvent::End { code: Some(0) }).unwrap(),
            serde_json::json!({ "type": "end", "code": 0 })
        );
    }
}
