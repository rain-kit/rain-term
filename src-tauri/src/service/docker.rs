//! Docker 容器：在终端已建立的 SSH 连接上执行 docker 命令，检测能不能用、列出容器、跟随容器日志、更换镜像，
//! 以及经这个连接访问镜像仓库列出可用版本。
//! 只支持 Linux 服务器；当前用户没有权限但可以免密 sudo 时，命令都加 sudo -n。

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info};

use super::conn::ConnService;
use super::logbuf::{Batch, LogLine};
use super::pool::{Client, ClientPool};
use crate::core::docker_run::{
    self, COMPOSE_LABEL, Daemon, Input, Parser, Plan, Rollback, RunEvent, Script, Signal, Step,
};
use crate::core::registry::{self, Credential, DaemonRegistry, FetchError, ImageName, Query};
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
/// 打开日志时最多显示的最近行数。
const MAX_TAIL: u32 = 10000;
/// 访问镜像仓库时单个请求的超时，以及包括翻页、改用 http 和镜像加速在内的总超时。
const REGISTRY_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const REGISTRY_TIMEOUT: Duration = Duration::from_secs(30);
const HELPER_TIMEOUT: Duration = Duration::from_secs(10);
const COMPOSE_SERVICE_LABEL: &str = "com.docker.compose.service";
const COMPOSE_DIR_LABEL: &str = "com.docker.compose.project.working_dir";
const COMPOSE_FILES_LABEL: &str = "com.docker.compose.project.config_files";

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
    /// 内存上限，字节；没有限制时是服务器的内存总量。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mem_limit: Option<u64>,
    /// docker compose 的项目名，compose 管理的容器不能更换镜像。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compose: Option<String>,
    /// docker compose 的服务名。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compose_service: Option<String>,
    /// 执行 docker compose 时的工作目录。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compose_dir: Option<String>,
    /// docker compose 用的配置文件。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub compose_files: Vec<String>,
    /// 用 --rm 创建，停止时会被自动删除，不能更换镜像。
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub auto_remove: bool,
}

/// 服务器上的镜像；同一个镜像有多个名称时每个名称一项。
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Image {
    /// 完整的镜像 ID，如 sha256:...。
    pub id: String,
    /// 没有名称的镜像是 <none>。
    pub repository: String,
    pub tag: String,
    /// 字节；读不出时为空。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    /// 创建时间，docker 给出的原文。
    pub created: String,
    /// 用这个镜像创建的容器名，包括已停止的。
    pub containers: Vec<String>,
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

/// 镜像的可用版本。
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageTags {
    /// 服务器上已有的版本。
    pub local: Vec<String>,
    /// 镜像仓库里的全部版本；查询失败时为空。
    pub remote: Vec<String>,
    /// 查询镜像仓库失败的原因。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<Msg>,
}

/// 日志的去处，commands 层把它接到 tauri::ipc::Channel。
pub type LogSink = Box<dyn Fn(LogEvent) + Send + Sync>;

/// 更换镜像的步骤和结果的去处。
pub type RecreateSink = Box<dyn Fn(RunEvent) + Send + Sync>;

/// 更换镜像任务的进度：拉取完成前可以取消，回复 go 以后不能再取消。
const GATE_OPEN: u8 = 0;
const GATE_COMMITTED: u8 = 1;
const GATE_CANCELLED: u8 = 2;

struct RecreateTask {
    /// 连接 ID 和容器 ID，同一个容器同时只允许一个更换任务。
    key: String,
    gate: Arc<AtomicU8>,
    cancel: CancellationToken,
}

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
    recreates: Mutex<HashMap<String, RecreateTask>>,
}

impl DockerService {
    pub fn new(conns: Arc<ConnService>, pool: Arc<ClientPool>) -> Arc<Self> {
        Arc::new(DockerService {
            conns,
            pool,
            logs: Mutex::default(),
            recreates: Mutex::default(),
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

    /// 列出服务器上的全部镜像，以及各自被哪些容器使用。
    pub async fn images(&self, conn_id: &str, sudo: bool) -> ApiResult<Vec<Image>> {
        let (lease, _) = self.lease(conn_id)?;
        let out = exec(&lease.client, &images_script(sudo), LIST_TIMEOUT).await?;
        parse_images(&out).map_err(|e| match e {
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

    /// 读取容器和它当前镜像的配置，还原出创建参数。
    pub async fn recreate_plan(&self, conn_id: &str, container: &str, sudo: bool) -> ApiResult<Plan> {
        if !valid_name(container) {
            return Err(error::DOCKER_BAD_NAME.err());
        }
        let (lease, _) = self.lease(conn_id)?;
        read_plan(&lease.client, sudo, container).await
    }

    /// 重新读取原容器确认没有被改过，检查参数后在后台更换镜像，返回任务 ID；步骤、进度和结果推到 sink。
    pub async fn recreate_run(
        self: &Arc<Self>,
        conn_id: &str,
        sudo: bool,
        input: Input,
        sink: RecreateSink,
    ) -> ApiResult<String> {
        if !valid_name(&input.container) {
            return Err(error::DOCKER_BAD_NAME.err());
        }
        docker_run::validate(&input).map_err(|m| error::DOCKER_RECREATE_INVALID.msg(m))?;
        let (lease, conn_name) = self.lease(conn_id)?;
        let plan = read_plan(&lease.client, sudo, &input.container).await?;
        if let Some(m) = unsupported(&plan) {
            return Err(error::DOCKER_RECREATE_UNSUPPORTED.msg(m));
        }
        if plan.id != input.id || plan.image_id != input.image_id || plan.state != input.state {
            return Err(error::DOCKER_RECREATE_CHANGED.err());
        }

        let id = new_id();
        let gate = Arc::new(AtomicU8::new(GATE_OPEN));
        let cancel = CancellationToken::new();
        {
            let key = format!("{conn_id}/{}", plan.id);
            let mut tasks = self.recreates.lock().unwrap();
            if tasks.values().any(|t| t.key == key) {
                return Err(error::DOCKER_RECREATE_BUSY.err());
            }
            tasks.insert(
                id.clone(),
                RecreateTask {
                    key,
                    gate: gate.clone(),
                    cancel: cancel.clone(),
                },
            );
        }

        let marker = format!("#rt-{}", &new_id()[..8]);
        let backup = format!(
            "{}_old_{}",
            plan.name,
            chrono::Local::now().format("%Y%m%d%H%M%S")
        );
        let script = Script {
            marker: &marker,
            sudo,
            id: &plan.id,
            name: &plan.name,
            backup: &backup,
            state: plan.state,
            input: &input,
        }
        .render();
        // 脚本编码后交给 sh 执行，不受登录 shell 引号规则的影响；标准输入留给脚本接收 go 和感知取消。
        let encoded = base64::engine::general_purpose::STANDARD.encode(script);
        let command = format!("sh -c 'eval \"$(printf %s {encoded} | base64 -d)\"'");
        info!(conn = %conn_name, container = %plan.name, from = %plan.image, to = %input.image, task = %id, "开始更换容器镜像");

        let (svc, tid, networks) = (self.clone(), id.clone(), input.networks.len() as u32);
        tokio::spawn(async move {
            let client = &lease.client;
            let (tx, rx) = mpsc::unbounded_channel();
            let mut parser = Parser::new(&marker, networks);
            let result = {
                let run = client.ssh.exec_stream_input(&command, &cancel, rx, |out, data| {
                    for s in parser.feed(out == Output::Stderr, data) {
                        match s {
                            Signal::Event(e) => sink(e),
                            Signal::Ready => {
                                if gate
                                    .compare_exchange(GATE_OPEN, GATE_COMMITTED, Ordering::SeqCst, Ordering::SeqCst)
                                    .is_ok()
                                {
                                    let _ = tx.send(b"go\n".to_vec());
                                }
                            }
                        }
                    }
                });
                tokio::select! {
                    r = run => Some(r),
                    _ = client.dead.cancelled() => None,
                }
            };
            let gate = gate.load(Ordering::SeqCst);
            let ev = match parser.finish(&backup) {
                Some(ev) => ev,
                None if gate == GATE_CANCELLED => RunEvent::Cancelled,
                None if matches!(result, None | Some(Err(_))) || client.dead.is_cancelled() => {
                    RunEvent::Disconnected {
                        changed: gate == GATE_COMMITTED,
                    }
                }
                None => RunEvent::Failed {
                    step: parser.step().unwrap_or(Step::Pull),
                    reason: parser.reason(),
                    state: None,
                    logs: None,
                    rollback: if gate == GATE_COMMITTED {
                        Rollback::Unknown
                    } else {
                        Rollback::None
                    },
                    backup: backup.clone(),
                },
            };
            info!(conn = %conn_name, task = %tid, result = ?ev, "更换容器镜像结束");
            sink(ev);
            svc.recreates.lock().unwrap().remove(&tid);
        });
        Ok(id)
    }

    /// 取消更换：只在拉取新镜像时有效，这时旧容器还没动过；返回是否已取消。
    pub fn recreate_cancel(&self, id: &str) -> bool {
        let tasks = self.recreates.lock().unwrap();
        let Some(t) = tasks.get(id) else {
            return false;
        };
        let ok = t
            .gate
            .compare_exchange(GATE_OPEN, GATE_CANCELLED, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok();
        if ok {
            t.cancel.cancel();
        }
        ok
    }

    /// 列出镜像的可用版本：服务器上已有的，以及经这个连接从服务器访问镜像仓库查到的全部版本。
    /// 仓库需要登录时使用服务器上 docker login 保存的凭据，凭据只在这次查询中使用。
    pub async fn image_tags(&self, conn_id: &str, image: &str, sudo: bool) -> ApiResult<ImageTags> {
        let name = ImageName::parse(image).ok_or_else(|| {
            error::DOCKER_RECREATE_INVALID.msg(msg!(
                "err.dockerRecreate.image",
                "镜像名称格式不对：{image}",
                image
            ))
        })?;
        let (lease, conn_name) = self.lease(conn_id)?;
        let client = &lease.client;
        let out = exec(client, &tags_script(sudo, &name.repo), LIST_TIMEOUT).await?;
        let (local, daemon, lookup) = {
            let s = parse_tags_output(&out);
            let lookup = registry::find_credential(s.config, &name.registry);
            (s.local, DaemonRegistry::parse(s.registry), lookup)
        };
        drop(out);

        let mut helper_error = None;
        let mut cred = None;
        if let Some(helper) = &lookup.helper {
            match read_helper(client, sudo, helper, &registry::helper_key(&name.registry)).await {
                Ok(c) => cred = c,
                Err(m) => helper_error = Some(m),
            }
        }
        let cred = cred.or(lookup.stored);
        let (remote, error) =
            match remote_tags(client, &conn_name, &name, &daemon, cred.as_ref()).await {
                Ok(tags) => (tags, None),
                // 凭据助手失败后匿名访问也被拒绝时，说明凭据助手的问题更有用。
                Err((FetchError::NeedLogin, _)) if helper_error.is_some() => {
                    (Vec::new(), helper_error)
                }
                Err((_, m)) => (Vec::new(), Some(m)),
            };
        debug!(
            conn = %conn_name,
            registry = %name.registry,
            path = %name.path,
            authed = cred.is_some(),
            local = local.len(),
            remote = remote.len(),
            error = error.as_ref().map(|m| m.text()),
            "列出镜像版本"
        );
        Ok(ImageTags {
            local,
            remote,
            error,
        })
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

/// 读取容器、它当前镜像和守护进程默认设置的脚本；读不到容器时输出 #error 和报错原文。
fn plan_script(sudo: bool, container: &str) -> String {
    let d = docker(sudo);
    let c = docker_run::quote(container);
    format!(
        r##"LC_ALL=C; export LC_ALL
if ! o=$({d} inspect --type container -- {c} 2>&1); then echo '#error'; printf '%s\n' "$o" | head -n 5; exit 0; fi
echo '#container'; printf '%s\n' "$o"
i=$({d} inspect --type container --format '{{{{.Image}}}}' -- {c} 2>/dev/null)
echo '#image'; [ -n "$i" ] && {d} image inspect -- "$i" 2>/dev/null
echo '#info'; {d} info --format '{{{{.LoggingDriver}}}} {{{{.CgroupVersion}}}}' 2>/dev/null || {d} info --format '{{{{.LoggingDriver}}}}' 2>/dev/null
"##
    )
}

async fn read_plan(client: &Client, sudo: bool, container: &str) -> ApiResult<Plan> {
    let out = exec(client, &plan_script(sudo, container), LIST_TIMEOUT).await?;
    parse_plan(&out).map_err(|e| match e {
        Bad::Docker(cause) if !cause.is_empty() => error::DOCKER_FAILED.cause(cause),
        _ => error::DOCKER_FAILED.err(),
    })
}

fn parse_plan(text: &str) -> Result<Plan, Bad> {
    let mut sections: HashMap<&str, String> = HashMap::new();
    let mut section = "";
    for line in text.lines() {
        if let m @ ("#error" | "#container" | "#image" | "#info") = line.trim_end() {
            section = m;
            sections.entry(m).or_default();
            continue;
        }
        if let Some(s) = sections.get_mut(section) {
            s.push_str(line);
            s.push('\n');
        }
    }
    if let Some(e) = sections.get("#error") {
        return Err(Bad::Docker(e.trim().to_string()));
    }
    let first = |key: &str| -> Option<Value> {
        let v: Value = serde_json::from_str(sections.get(key)?).ok()?;
        v.as_array()?.first().cloned()
    };
    let container = first("#container").ok_or(Bad::Invalid)?;
    let image = first("#image");
    let mut info = sections.get("#info").map(|s| s.split_whitespace()).into_iter().flatten();
    let daemon = Daemon {
        log_driver: info.next().unwrap_or_default().to_string(),
        cgroup: info.next().unwrap_or_default().to_string(),
    };
    docker_run::plan(&container, image.as_ref(), &daemon).ok_or(Bad::Invalid)
}

/// 读取服务器上已有的版本、守护进程的仓库设置和 docker login 保存凭据的 config.json。
/// 用 sudo 时 config.json 也以 root 身份读，和 sudo docker pull 用的是同一份。
fn tags_script(sudo: bool, repo: &str) -> String {
    let d = docker(sudo);
    let r = docker_run::quote(repo);
    let cat = r#"cat "${DOCKER_CONFIG:-$HOME/.docker}/config.json" 2>/dev/null"#;
    let config = if sudo {
        format!("sudo -n sh -c '{cat}'")
    } else {
        cat.to_string()
    };
    format!(
        r##"LC_ALL=C; export LC_ALL
echo '#local'
{d} image ls --format '{{{{.Tag}}}}' -- {r} 2>/dev/null
echo '#registry'
{d} info --format '{{{{json .RegistryConfig}}}}' 2>/dev/null
echo '#config'
{config}
"##
    )
}

struct TagsOutput<'a> {
    local: Vec<String>,
    registry: &'a str,
    config: &'a str,
}

fn parse_tags_output(text: &str) -> TagsOutput<'_> {
    let mut starts: Vec<(&str, usize, usize)> = Vec::new();
    let mut pos = 0;
    for line in text.split_inclusive('\n') {
        if let m @ ("#local" | "#registry" | "#config") = line.trim_end() {
            starts.push((m, pos, pos + line.len()));
        }
        pos += line.len();
    }
    let section = |name: &str| -> &str {
        let Some(i) = starts.iter().position(|s| s.0 == name) else {
            return "";
        };
        let end = starts.get(i + 1).map_or(text.len(), |s| s.1);
        &text[starts[i].2..end]
    };
    let mut local: Vec<String> = Vec::new();
    for tag in section("#local").lines().map(str::trim) {
        if !tag.is_empty() && tag != "<none>" && !local.iter().any(|t| t == tag) {
            local.push(tag.to_string());
        }
    }
    TagsOutput {
        local,
        registry: section("#registry"),
        config: section("#config"),
    }
}

fn helper_script(sudo: bool, helper: &str, key: &str) -> String {
    let s = if sudo { "sudo -n " } else { "" };
    let key = docker_run::quote(key);
    format!(
        "LC_ALL=C; export LC_ALL\nout=$(printf '%s' {key} | {s}docker-credential-{helper} get 2>&1); echo \"#exit $?\"; printf '%s\\n' \"$out\"\n"
    )
}

/// 用凭据助手取凭据：取不到时返回 None，助手出错时返回原因。
async fn read_helper(
    client: &Client,
    sudo: bool,
    helper: &str,
    key: &str,
) -> Result<Option<Credential>, Msg> {
    let fail = |reason: &str| {
        msg!(
            "err.registry.credHelper",
            "读取登录凭据失败（docker-credential-{helper}）: {reason}",
            helper,
            reason
        )
    };
    let out = exec(client, &helper_script(sudo, helper, key), HELPER_TIMEOUT)
        .await
        .map_err(|e| fail(e.msg.text()))?;
    let (first, rest) = out.split_once('\n').unwrap_or((&out, ""));
    match first.trim().strip_prefix("#exit ") {
        Some("0") => Ok(registry::parse_helper_output(rest)),
        _ if rest.contains("credentials not found") => Ok(None),
        _ => {
            let reason = rest.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default();
            Err(fail(&reason.chars().take(200).collect::<String>()))
        }
    }
}

/// 经这个连接从服务器访问镜像仓库，请求和域名解析都在服务器上进行。
async fn remote_tags(
    client: &Client,
    conn_name: &str,
    name: &ImageName,
    daemon: &DaemonRegistry,
    cred: Option<&Credential>,
) -> Result<Vec<String>, (FetchError, Msg)> {
    let registry = name.registry.as_str();
    let unreachable = |reason: String| {
        let m = FetchError::Network(reason.clone()).msg(registry);
        (FetchError::Network(reason), m)
    };
    let endpoint = name
        .endpoint()
        .ok_or_else(|| unreachable(registry.to_string()))?;
    let proxy = client
        .ssh
        .socks5_proxy(conn_name)
        .await
        .map_err(|e| unreachable(e.to_string()))?;
    let insecure = daemon.insecure(registry);
    let http = reqwest::Client::builder()
        .user_agent(concat!("rain-term/", env!("CARGO_PKG_VERSION")))
        .timeout(REGISTRY_REQUEST_TIMEOUT)
        .tls_danger_accept_invalid_certs(insecure)
        .proxy(reqwest::Proxy::all(proxy.url()).map_err(|e| unreachable(e.to_string()))?)
        .build()
        .map_err(|e| unreachable(e.to_string()))?;
    let mirrors = if name.is_hub() {
        daemon.mirrors.clone()
    } else {
        Vec::new()
    };
    let q = Query {
        http: &http,
        path: &name.path,
        endpoint,
        plain_fallback: insecure,
        mirrors: &mirrors,
        cred,
    };
    let r = tokio::select! {
        r = tokio::time::timeout(REGISTRY_TIMEOUT, registry::list_tags(&q)) => r,
        _ = client.dead.cancelled() => {
            let reason = client.reason().unwrap_or_else(|| msg!("err.ssh.connectionLost", "连接断开"));
            return Err((FetchError::Network(reason.text().to_string()), reason));
        }
    };
    match r {
        Err(_) => {
            let m = msg!("err.registry.timeout", "访问镜像仓库 {registry} 超时", registry);
            Err((FetchError::Network(String::new()), m))
        }
        Ok(Ok(tags)) => Ok(tags),
        // 服务器连不上目标地址时，代理记下的原因比 reqwest 的报错具体。
        Ok(Err(FetchError::Network(reason))) => match proxy.last_error() {
            Some(m) => {
                let m = msg!(
                    "err.registry.unreachable",
                    "无法从服务器访问镜像仓库 {registry}: {reason}",
                    registry,
                    reason = m
                );
                Err((FetchError::Network(reason), m))
            }
            None => Err(unreachable(reason)),
        },
        Ok(Err(e)) => {
            let m = e.msg(registry);
            Err((e, m))
        }
    }
}

/// 不支持更换镜像的原因。
fn unsupported(p: &Plan) -> Option<Msg> {
    if let Some(project) = &p.compose {
        Some(msg!(
            "err.dockerRecreate.compose",
            "这个容器由 docker compose（项目 {project}）管理，请修改 compose 文件里的镜像后执行 docker compose up -d",
            project
        ))
    } else if p.auto_remove {
        Some(msg!(
            "err.dockerRecreate.autoRemove",
            "这个容器用 --rm 创建，停止时会被自动删除，无法备份和回滚"
        ))
    } else {
        None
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
    // docker ps 没有 --rm 的信息，标签又用逗号拼在一起（compose 的配置文件之间也用逗号分隔），另外读一次。
    s.push_str(&format!(
        "echo '#inspect'; ids=$({d} ps -aq --no-trunc 2>/dev/null); [ -z \"$ids\" ] || {d} inspect --type container --format '{{{{.Id}}}} {{{{.HostConfig.AutoRemove}}}} {{{{json .Config.Labels}}}}' $ids 2>/dev/null\n"
    ));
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
    /// 逗号分隔的 key=value。
    labels: String,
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
    let mut auto_remove: HashSet<&str> = HashSet::new();
    let mut labels: HashMap<&str, HashMap<String, String>> = HashMap::new();
    for line in text.lines() {
        if let m @ ("#ps" | "#stats" | "#inspect" | "#error") = line.trim_end() {
            section = m;
            continue;
        }
        match section {
            "#error" if !line.trim().is_empty() => error.push(line.trim()),
            "#inspect" => {
                let mut parts = line.trim().splitn(3, ' ');
                let (Some(id), Some(rm)) = (parts.next(), parts.next()) else {
                    continue;
                };
                if rm == "true" {
                    auto_remove.insert(id);
                }
                if let Some(Ok(Some(map))) = parts.next().map(serde_json::from_str) {
                    labels.insert(id, map);
                }
            }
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
        c.auto_remove = auto_remove.contains(c.id.as_str());
        if let Some(l) = labels.get(c.id.as_str()) {
            let get = |k: &str| l.get(k).filter(|v| !v.is_empty()).cloned();
            c.compose = get(COMPOSE_LABEL);
            if c.compose.is_some() {
                c.compose_service = get(COMPOSE_SERVICE_LABEL);
                c.compose_dir = get(COMPOSE_DIR_LABEL);
                c.compose_files = get(COMPOSE_FILES_LABEL)
                    .map(|v| v.split(',').map(String::from).collect())
                    .unwrap_or_default();
            }
        }
        if let Some(s) = stats
            .iter()
            .find(|s| s.name == c.name || (!s.id.is_empty() && c.id.starts_with(&s.id)))
        {
            c.cpu = s.cpu.trim().trim_end_matches('%').parse().ok();
            let mut mem = s.mem.split('/');
            c.mem = mem.next().and_then(parse_size);
            c.mem_limit = mem.next().and_then(parse_size).filter(|&n| n > 0);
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
    // 读不到 docker inspect 时的后备，值里含逗号的标签（如配置文件）在这里拆不对。
    let label = |key: &str| {
        p.labels.split(',').find_map(|kv| {
            kv.strip_prefix(key)
                .and_then(|v| v.strip_prefix('='))
                .filter(|v| !v.is_empty())
                .map(String::from)
        })
    };
    let compose = label(COMPOSE_LABEL);
    let compose_service = compose.as_ref().and_then(|_| label(COMPOSE_SERVICE_LABEL));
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
        mem_limit: None,
        compose,
        compose_service,
        compose_dir: None,
        compose_files: Vec::new(),
        auto_remove: false,
    }
}

/// 列镜像的脚本，另外读出每个容器用的镜像 ID；docker image ls 失败时输出 #error 和报错原文。
fn images_script(sudo: bool) -> String {
    let d = docker(sudo);
    format!(
        r##"LC_ALL=C; export LC_ALL
if ! out=$({d} image ls --no-trunc --format '{{{{json .}}}}' 2>&1); then echo '#error'; printf '%s\n' "$out" | head -n 5; exit 0; fi
echo '#images'; printf '%s\n' "$out"
echo '#used'; ids=$({d} ps -aq --no-trunc 2>/dev/null); [ -z "$ids" ] || {d} inspect --type container --format '{{{{.Image}}}} {{{{.Name}}}}' $ids 2>/dev/null
"##
    )
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
struct ImageLine {
    #[serde(rename = "ID")]
    id: String,
    repository: String,
    tag: String,
    size: String,
    created_at: String,
}

fn parse_images(text: &str) -> Result<Vec<Image>, Bad> {
    let mut section = "";
    let mut list = Vec::new();
    let mut error: Vec<&str> = Vec::new();
    let mut used: HashMap<&str, Vec<String>> = HashMap::new();
    for line in text.lines() {
        if let m @ ("#images" | "#used" | "#error") = line.trim_end() {
            section = m;
            continue;
        }
        match section {
            "#error" if !line.trim().is_empty() => error.push(line.trim()),
            "#images" => {
                if let Ok(i) = serde_json::from_str::<ImageLine>(line)
                    && !i.id.is_empty()
                {
                    list.push(Image {
                        id: i.id,
                        repository: i.repository,
                        tag: i.tag,
                        size: parse_size(&i.size),
                        created: i.created_at,
                        containers: Vec::new(),
                    });
                }
            }
            "#used" => {
                if let Some((id, name)) = line.trim().split_once(' ') {
                    used.entry(id)
                        .or_default()
                        .push(name.trim_start_matches('/').to_string());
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
    for i in &mut list {
        if let Some(names) = used.get(i.id.as_str()) {
            i.containers = names.clone();
        }
    }
    Ok(list)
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
        assert_eq!(list[0].mem_limit, Some((7.6 * 1024.0 * 1024.0 * 1024.0) as u64));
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
    fn parses_images() {
        let text = concat!(
            "#images\n",
            r#"{"Containers":"N/A","CreatedAt":"2024-01-02 10:00:00 +0800 CST","ID":"sha256:aaa","Repository":"nginx","Size":"187MB","Tag":"1.25"}"#,
            "\n",
            r#"{"CreatedAt":"2024-01-01 09:00:00 +0800 CST","ID":"sha256:aaa","Repository":"nginx","Size":"187MB","Tag":"latest"}"#,
            "\n",
            r#"{"ID":"sha256:bbb","Repository":"<none>","Size":"1.5GB","Tag":"<none>"}"#,
            "\nnot json\n#used\nsha256:aaa /web\nsha256:aaa /web2\nsha256:ccc /gone\n",
        );
        let list = parse_images(text).unwrap();
        assert_eq!(list.len(), 3);
        assert_eq!(list[0].repository, "nginx");
        assert_eq!(list[0].tag, "1.25");
        assert_eq!(list[0].size, Some(187_000_000));
        assert_eq!(list[0].containers, vec!["web", "web2"]);
        assert_eq!(list[1].containers, vec!["web", "web2"], "同一个镜像的每个名称都算");
        assert_eq!(list[2].repository, "<none>");
        assert!(list[2].containers.is_empty());

        assert_eq!(parse_images("#images\n#used\n").unwrap(), vec![], "没有镜像");
        assert_eq!(parse_images("").unwrap_err(), Bad::Invalid);
        assert_eq!(
            parse_images("#error\npermission denied\n").unwrap_err(),
            Bad::Docker("permission denied".into())
        );
        let s = images_script(true);
        assert!(s.contains("sudo -n docker image ls --no-trunc --format '{{json .}}'"));
        assert!(s.contains("--format '{{.Image}} {{.Name}}' $ids"));
    }

    #[test]
    fn parses_compose_and_auto_remove() {
        let text = concat!(
            "#ps\n",
            r#"{"ID":"aaa111","Names":"web","Labels":"com.docker.compose.service=web,com.docker.compose.project=site"}"#,
            "\n",
            r#"{"ID":"bbb222","Names":"tmp","Labels":"a=b"}"#,
            "\n#inspect\naaa111 false null\nbbb222 true {\"a\":\"b\"}\n",
        );
        let list = parse_list(text).unwrap();
        assert_eq!(list[0].compose.as_deref(), Some("site"));
        assert_eq!(list[0].compose_service.as_deref(), Some("web"), "读不到 inspect 的标签时用 docker ps 的");
        assert!(list[0].compose_files.is_empty());
        assert!(!list[0].auto_remove);
        assert_eq!(list[1].compose, None);
        assert!(list[1].auto_remove);

        let text = concat!(
            "#ps\n",
            r#"{"ID":"aaa111","Names":"app-web-1","Labels":"com.docker.compose.project=app"}"#,
            "\n#inspect\n",
            r#"aaa111 false {"com.docker.compose.project":"app","com.docker.compose.service":"web","com.docker.compose.project.working_dir":"/srv/app","com.docker.compose.project.config_files":"/srv/app/compose.yaml,/srv/app/compose.prod.yaml"}"#,
            "\n",
        );
        let c = &parse_list(text).unwrap()[0];
        assert_eq!(c.compose.as_deref(), Some("app"));
        assert_eq!(c.compose_service.as_deref(), Some("web"));
        assert_eq!(c.compose_dir.as_deref(), Some("/srv/app"));
        assert_eq!(c.compose_files, vec!["/srv/app/compose.yaml", "/srv/app/compose.prod.yaml"]);
        assert!(list_script(false, false).contains("{{.HostConfig.AutoRemove}} {{json .Config.Labels}}' $ids"));
    }

    #[test]
    fn parses_plan_output() {
        let text = concat!(
            "#container\n[\n  {\n",
            r#"    "Id": "abc123", "Name": "/web", "Image": "sha256:aaaa","#,
            "\n",
            r#"    "State": { "Running": true }, "Config": { "Image": "nginx:1.25", "Env": ["A=1"] }, "HostConfig": {}"#,
            "\n  }\n]\n#image\n[]\n#info\njson-file 2\n",
        );
        let p = parse_plan(text).unwrap();
        assert_eq!(p.name, "web");
        assert_eq!(p.image, "nginx:1.25");
        assert_eq!(p.options, vec![vec!["-e".to_string(), "A=1".to_string()]]);
        assert_eq!(p.unsupported[0].i18n, "docker.recreate.lost.noImage", "读不到镜像配置");
        assert!(unsupported(&p).is_none());

        assert_eq!(
            parse_plan("#error\nError: No such container: x\n").unwrap_err(),
            Bad::Docker("Error: No such container: x".into())
        );
        assert_eq!(parse_plan("#container\nnot json\n").unwrap_err(), Bad::Invalid);
        let script = plan_script(true, "web");
        assert!(script.contains("sudo -n docker inspect --type container -- 'web'"));
        assert!(script.contains("--format '{{.Image}}'"));
    }

    #[test]
    fn image_tags_scripts() {
        let s = tags_script(true, "harbor.local:5000/team/app");
        assert!(s.contains("sudo -n docker image ls --format '{{.Tag}}' -- 'harbor.local:5000/team/app'"));
        assert!(s.contains("sudo -n docker info --format '{{json .RegistryConfig}}'"));
        assert!(s.contains(r#"sudo -n sh -c 'cat "${DOCKER_CONFIG:-$HOME/.docker}/config.json" 2>/dev/null'"#));
        assert!(tags_script(false, "redis").contains("\ncat \"${DOCKER_CONFIG"));

        let h = helper_script(true, "pass", "https://index.docker.io/v1/");
        assert!(h.contains("printf '%s' 'https://index.docker.io/v1/' | sudo -n docker-credential-pass get 2>&1"));

        let out = parse_tags_output(concat!(
            "#local\n7.4\n<none>\n7.2\n7.4\n",
            "#registry\n{\"Mirrors\":[]}\n",
            "#config\n{\n  \"auths\": {}\n}\n",
        ));
        assert_eq!(out.local, vec!["7.4", "7.2"]);
        assert_eq!(out.registry.trim(), "{\"Mirrors\":[]}");
        assert_eq!(out.config, "{\n  \"auths\": {}\n}\n");
        let empty = parse_tags_output("#local\n#registry\n#config\n");
        assert!(empty.local.is_empty() && empty.registry.is_empty() && empty.config.is_empty());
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
