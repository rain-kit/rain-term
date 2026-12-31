//! Docker 容器：在终端已建立的 SSH 连接上执行 docker 命令，检测能不能用、列出容器、启动停止重启、跟随容器日志、拉取和更换镜像，
//! 以及经这个连接访问镜像仓库列出可用版本。
//! 只支持 Linux 服务器；当前用户没有权限但可以免密 sudo 时，命令都加 sudo -n。

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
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
use crate::core::compose::{self, Found, Project, Tool};
use crate::core::docker_run::{
    self, COMPOSE_LABEL, Daemon, Input, Parser, Plan, Rollback, RunEvent, RunState, Script, Signal,
    Step,
};
use crate::core::docker_transfer::{self, Direction, TransferParser, Update};
use crate::core::registry::{
    self, Credential, DaemonRegistry, FetchError, HttpReply, ImageName, Lookup, Query, RegistryHttp,
};
use crate::core::ssh::{Output, SshError};
use crate::error::{self, ApiResult};
use crate::i18n::Msg;
use crate::util::new_id;
use reqwest::header::HeaderMap;
use reqwest::{Method, Url};

const DETECT_TIMEOUT: Duration = Duration::from_secs(10);
/// 带上 docker stats 时要采样一段时间，比只列容器慢。
const LIST_TIMEOUT: Duration = Duration::from_secs(20);
/// docker stop / restart 默认最多等 10 秒再强制结束，加上启动时间。
const ACTION_TIMEOUT: Duration = Duration::from_secs(45);
/// 整个 compose 项目的启动、停止、up、down 可能比单个容器慢。
const COMPOSE_ACTION_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_OUTPUT: usize = 4 * 1024 * 1024;
/// 日志攒这么久推送一次，日志很多时不会频繁刷新界面。
const FLUSH_INTERVAL: Duration = Duration::from_millis(100);
/// 打开日志时最多显示的最近行数。
const MAX_TAIL: u32 = 10000;
/// 访问镜像仓库时单个请求的超时，以及包括翻页、改用 http 和镜像加速在内的总超时。
const REGISTRY_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const REGISTRY_TIMEOUT: Duration = Duration::from_secs(30);
const HELPER_TIMEOUT: Duration = Duration::from_secs(20);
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

/// 对容器执行的操作。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ContainerAction {
    Start,
    Stop,
    Restart,
}

impl ContainerAction {
    fn cmd(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Stop => "stop",
            Self::Restart => "restart",
        }
    }
}

/// 对整个 compose 项目执行的操作。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ComposeAction {
    Start,
    Stop,
    Restart,
    Up,
    Down,
}

impl ComposeAction {
    fn cmd(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Stop => "stop",
            Self::Restart => "restart",
            Self::Up => "up -d",
            Self::Down => "down",
        }
    }

    fn needs_files(self) -> bool {
        matches!(self, Self::Up | Self::Down)
    }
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

/// compose 服务的一个容器。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ServiceContainer {
    pub id: String,
    pub name: String,
    pub state: String,
}

/// compose 项目里的一个服务。
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServicePlan {
    pub service: String,
    /// 写着 image 的配置文件、行号（从 1 开始）、镜像，以及镜像前后的内容，前端用来显示改动。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    pub line: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    pub prefix: String,
    pub suffix: String,
    /// 容器正在用的镜像；配置文件改过但没有 up 时和 image 不同。
    pub running: String,
    #[serde(skip)]
    image_id: String,
    pub containers: Vec<ServiceContainer>,
    /// 有一个容器在运行就算运行中，更换后启动并检查；都没在运行时只重建不启动。
    pub state: RunState,
    /// 重建时要用 --scale 保持的容器数；按配置文件重建就能得到现在的数量时为空。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scale: Option<u32>,
    /// 这个服务不能更换的原因。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blocked: Option<Msg>,
}

/// 更换 compose 项目里服务镜像的确认信息。
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ComposePlan {
    pub project: String,
    pub revision: String,
    pub dir: String,
    pub files: Vec<String>,
    /// compose 命令的开头，不含 sudo 和 up 的参数；读不到 compose 命令时为空。
    pub command: Vec<String>,
    /// 有容器的服务，按名称排序。
    pub services: Vec<ServicePlan>,
    /// 配置文件里用到的变量没有设置时的提醒，不影响更换。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<Msg>,
    /// 整个项目都不能更换的原因。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blocked: Option<Msg>,
}

/// 一个服务要换的镜像：from 和 file 是打开弹窗时看到的，后端重新读取后比对。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComposeChange {
    pub service: String,
    pub file: String,
    pub from: String,
    pub image: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComposeInput {
    /// 项目的任意一个容器，后端用它重新读取项目信息。
    pub container: String,
    pub revision: String,
    pub changes: Vec<ComposeChange>,
}

/// 拉取或推送镜像的进度和结果；done、failed、cancelled、disconnected 一定是最后一条。
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum TransferEvent {
    /// 已完成的层数和总层数。
    Progress {
        done: u32,
        total: u32,
    },
    /// 拉取时本机已有最新的镜像。
    UpToDate,
    /// 取消时服务器拒绝停止命令，传输还在继续，之后仍会有结束的事件。
    CancelRefused {
        hint: Msg,
    },
    Done,
    /// docker 命令失败，reason 是它报错的最后几行。
    Failed {
        reason: Vec<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<Msg>,
    },
    Cancelled,
    /// SSH 连接断开或命令无法执行。
    Disconnected {
        error: Msg,
    },
}

impl From<Update> for TransferEvent {
    fn from(u: Update) -> Self {
        match u {
            Update::Progress { done, total } => TransferEvent::Progress { done, total },
            Update::UpToDate => TransferEvent::UpToDate,
            Update::StopRefused => TransferEvent::CancelRefused {
                hint: msg!(
                    "docker.transfer.cancelRefused",
                    "没有权限停止服务器上的 docker 命令，无法取消，仍在继续传输"
                ),
            },
        }
    }
}

/// 日志的去处，commands 层把它接到 tauri::ipc::Channel。
pub type LogSink = Box<dyn Fn(LogEvent) + Send + Sync>;

/// 拉取或推送镜像的进度和结果的去处。
pub type TransferSink = Box<dyn Fn(TransferEvent) + Send + Sync>;

struct TransferTask {
    /// 连接 ID、方向和镜像，同一个镜像同时只允许一个拉取任务和一个推送任务。
    key: String,
    /// 直接关闭 channel，用在程序退出时。
    cancel: CancellationToken,
    /// 命令的标准输入，用户取消时写一行让它停止，等它结束后才知道有没有停下来。
    stop: mpsc::UnboundedSender<Vec<u8>>,
    asked: Arc<AtomicBool>,
}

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
    transfers: Mutex<HashMap<String, TransferTask>>,
}

impl DockerService {
    pub fn new(conns: Arc<ConnService>, pool: Arc<ClientPool>) -> Arc<Self> {
        Arc::new(DockerService {
            conns,
            pool,
            logs: Mutex::default(),
            recreates: Mutex::default(),
            transfers: Mutex::default(),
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

    /// 启动、停止或重启容器。正在更换这个容器的镜像时拒绝操作。
    pub async fn action(
        &self,
        conn_id: &str,
        container: &str,
        sudo: bool,
        action: ContainerAction,
    ) -> ApiResult<()> {
        if !valid_name(container) {
            return Err(error::DOCKER_BAD_NAME.err());
        }
        {
            let tasks = self.recreates.lock().unwrap();
            let key = format!("{conn_id}/{container}");
            if tasks.values().any(|t| t.key == key) {
                return Err(error::DOCKER_RECREATE_BUSY.err());
            }
        }
        let (lease, name) = self.lease(conn_id)?;
        let out = exec(
            &lease.client,
            &action_script(sudo, action, container),
            ACTION_TIMEOUT,
        )
        .await?;
        parse_action(&out).map_err(|e| match e {
            Bad::Docker(cause) if !cause.is_empty() => error::DOCKER_ACTION_FAILED.cause(cause),
            _ => error::DOCKER_ACTION_FAILED.err(),
        })?;
        info!(conn = %name, container, action = action.cmd(), "操作容器");
        Ok(())
    }

    /// 对 compose 项目执行启动、停止、重启、up 或 down。container 是项目里的任意一个容器。
    pub async fn compose_action(
        &self,
        conn_id: &str,
        container: &str,
        sudo: bool,
        action: ComposeAction,
    ) -> ApiResult<()> {
        if !valid_name(container) {
            return Err(error::DOCKER_BAD_NAME.err());
        }
        let (lease, conn_name) = self.lease(conn_id)?;
        let project = read_compose_ref(&lease.client, sudo, container).await?;
        {
            let tasks = self.recreates.lock().unwrap();
            let key = format!("{conn_id}/compose/{}", project.name);
            if tasks.values().any(|t| t.key == key) {
                return Err(error::DOCKER_RECREATE_BUSY.err());
            }
        }
        if action.needs_files() && (project.dir.is_empty() || project.files.is_empty()) {
            return Err(error::DOCKER_COMPOSE_ACTION_FAILED.msg(msg!(
                "err.composeRecreate.noFiles",
                "容器上没有记录这个项目的工作目录和配置文件，无法确定要修改哪个文件"
            )));
        }
        let script = if project.dir.is_empty() || project.files.is_empty() {
            compose_containers_script(sudo, action, &project.name)
        } else {
            compose_action_script(sudo, action, &project)
        };
        let out = exec(&lease.client, &script, COMPOSE_ACTION_TIMEOUT).await?;
        parse_action(&out).map_err(|e| match e {
            Bad::Docker(cause) if !cause.is_empty() => {
                error::DOCKER_COMPOSE_ACTION_FAILED.cause(cause)
            }
            _ => error::DOCKER_COMPOSE_ACTION_FAILED.err(),
        })?;
        info!(conn = %conn_name, project = %project.name, action = action.cmd(), "操作 compose 项目");
        Ok(())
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
    pub async fn recreate_plan(
        &self,
        conn_id: &str,
        container: &str,
        sudo: bool,
    ) -> ApiResult<Plan> {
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
        if !input.matches(&plan) {
            return Err(error::DOCKER_RECREATE_CHANGED.err());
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
        info!(conn = %conn_name, container = %plan.name, from = %plan.image, to = %input.image, "开始更换容器镜像");
        let key = format!("{conn_id}/{}", plan.id);
        let networks = input.networks.len() as u32;
        self.spawn_run(
            lease, conn_name, key, &script, marker, backup, networks, sink,
        )
    }

    /// 读取 compose 项目的配置文件，找到各服务的 image 那一行；不能更换时 blocked 是原因。
    pub async fn compose_plan(
        &self,
        conn_id: &str,
        container: &str,
        sudo: bool,
    ) -> ApiResult<ComposePlan> {
        if !valid_name(container) {
            return Err(error::DOCKER_BAD_NAME.err());
        }
        let (lease, _) = self.lease(conn_id)?;
        Ok(read_compose(&lease.client, sudo, container).await?.plan)
    }

    /// 重新读取配置文件确认没有被改过，在后台改配置文件并重建服务，返回任务 ID；步骤、进度和结果推到 sink。
    pub async fn compose_run(
        self: &Arc<Self>,
        conn_id: &str,
        sudo: bool,
        input: ComposeInput,
        sink: RecreateSink,
    ) -> ApiResult<String> {
        if !valid_name(&input.container) {
            return Err(error::DOCKER_BAD_NAME.err());
        }
        let changes: Vec<&ComposeChange> =
            input.changes.iter().filter(|c| c.image != c.from).collect();
        if changes.is_empty() {
            return Err(error::DOCKER_RECREATE_INVALID.err());
        }
        for c in &changes {
            if !docker_run::valid_image(&c.image) {
                let image = &c.image;
                return Err(error::DOCKER_RECREATE_INVALID.msg(msg!(
                    "err.dockerRecreate.image",
                    "镜像名称格式不对：{image}",
                    image
                )));
            }
        }
        let (lease, conn_name) = self.lease(conn_id)?;
        let read = read_compose(&lease.client, sudo, &input.container).await?;
        if let Some(m) = read.plan.blocked {
            return Err(error::DOCKER_RECREATE_UNSUPPORTED.msg(m));
        }
        let Some(project) = read.project else {
            return Err(error::DOCKER_RECREATE_UNSUPPORTED.err());
        };
        let changed = || {
            error::DOCKER_RECREATE_CHANGED.msg(msg!(
                "err.composeRecreate.changed",
                "配置或容器在打开弹窗后有变化，请重新打开“更换镜像”"
            ))
        };

        if read.plan.revision != input.revision {
            return Err(changed());
        }
        let config_before = compose::config_revision(&read.config, &[]).ok_or_else(changed)?;
        let mut targets = Vec::new();
        // 按配置文件分组：同一个文件里的几行一起改，一个文件只备份一次。
        let mut running = Vec::new();
        let mut stopped = Vec::new();
        let mut scales = Vec::new();
        let mut by_file: Vec<(&str, Vec<(&compose::ImageLine, &str)>)> = Vec::new();
        let mut images: Vec<&str> = Vec::new();
        for c in &changes {
            // nginx、nginx:latest、docker.io/library/nginx:latest 是同一可变标签。
            // 也不能拉取另一个待修改服务的旧标签，否则可能先破坏它的回滚基准。
            if changes.iter().any(|old| same_tag(&old.from, &c.image)) {
                return Err(error::DOCKER_RECREATE_UNSUPPORTED.msg(msg!(
                    "err.composeRecreate.tagConflict",
                    "目标镜像 {image} 会覆盖回滚所需的标签，请使用其他版本或摘要",
                    image = c.image
                )));
            }
            let svc = read
                .plan
                .services
                .iter()
                .find(|s| s.service == c.service)
                .ok_or_else(changed)?;
            if let Some(m) = &svc.blocked {
                return Err(error::DOCKER_RECREATE_UNSUPPORTED.msg(m.clone()));
            }
            let line = read.lines.get(&c.service).ok_or_else(changed)?;
            if svc.file.as_deref() != Some(c.file.as_str()) || line.value != c.from {
                return Err(changed());
            }
            if running.contains(&c.service.as_str()) || stopped.contains(&c.service.as_str()) {
                return Err(error::DOCKER_RECREATE_INVALID.err());
            }
            if svc.state == RunState::Stopped {
                stopped.push(c.service.as_str());
            } else {
                running.push(c.service.as_str());
            }
            scales.extend(svc.scale.map(|n| (c.service.as_str(), n)));
            targets.push(compose::Target {
                service: &c.service,
                old_ref: &c.from,
                old_id: &svc.image_id,
                new_ref: &c.image,
                count: svc.containers.len(),
            });
            if !images.contains(&c.image.as_str()) {
                images.push(&c.image);
            }
            match by_file.iter_mut().find(|(f, _)| *f == c.file) {
                Some((_, lines)) => lines.push((line, &c.image)),
                None => by_file.push((&c.file, vec![(line, &c.image)])),
            }
        }
        let config_after = compose::config_revision(
            &read.config,
            &targets
                .iter()
                .map(|t| (t.service, t.new_ref))
                .collect::<Vec<_>>(),
        )
        .ok_or_else(|| {
            error::DOCKER_RECREATE_UNSUPPORTED.msg(msg!(
                "err.composeRecreate.configMismatch",
                "无法确认合并后的 Compose 配置与预期一致，已停止自动部署"
            ))
        })?;
        let stamp = format!(
            "{}.{}",
            chrono::Local::now().format("%Y%m%d%H%M%S"),
            &new_id()[..8]
        );
        let backups: Vec<String> = by_file
            .iter()
            .map(|(f, _)| format!("{f}.{stamp}.bak"))
            .collect();
        let edits: Vec<compose::FileEdit> = by_file
            .into_iter()
            .zip(&backups)
            .map(|((file, lines), backup)| compose::FileEdit {
                file,
                backup,
                lines,
            })
            .collect();

        let marker = format!("#rt-{}", &new_id()[..8]);
        let script = compose::Script {
            marker: &marker,
            sudo,
            project: &project,
            targets: &targets,
            config_before: &config_before,
            config_after: &config_after,
            images: &images,
            edits: &edits,
            running: &running,
            stopped: &stopped,
            scales: &scales,
        }
        .render();
        let summary: Vec<String> = changes
            .iter()
            .map(|c| format!("{}: {} -> {}", c.service, c.from, c.image))
            .collect();
        info!(conn = %conn_name, project = %project.name, changes = ?summary, "开始更换 compose 服务的镜像");
        let key = format!("{conn_id}/compose/{}", project.name);
        self.spawn_run(
            lease,
            conn_name,
            key,
            &script,
            marker,
            String::new(),
            0,
            sink,
        )
    }

    /// 在后台执行更换镜像的脚本，返回任务 ID；key 相同的任务同时只允许一个。
    #[allow(clippy::too_many_arguments)]
    fn spawn_run(
        self: &Arc<Self>,
        lease: Lease,
        conn_name: String,
        key: String,
        script: &str,
        marker: String,
        backup: String,
        networks: u32,
        sink: RecreateSink,
    ) -> ApiResult<String> {
        let id = new_id();
        let gate = Arc::new(AtomicU8::new(GATE_OPEN));
        let cancel = CancellationToken::new();
        {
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
        // 脚本编码后交给 sh 执行，不受登录 shell 引号规则的影响；标准输入留给脚本接收 go 和感知取消。
        let encoded = base64::engine::general_purpose::STANDARD.encode(script);
        let command = format!("sh -c 'eval \"$(printf %s {encoded} | base64 -d)\"'");
        debug!(conn = %conn_name, task = %id, "更换镜像的任务开始执行");

        let (svc, tid) = (self.clone(), id.clone());
        tokio::spawn(async move {
            let client = &lease.client;
            let (tx, rx) = mpsc::unbounded_channel();
            let mut parser = Parser::new(&marker, networks);
            let result = {
                let run = client
                    .ssh
                    .exec_stream_input(&command, &cancel, rx, |out, data| {
                        for s in parser.feed(out == Output::Stderr, data) {
                            match s {
                                Signal::Event(e) => sink(e),
                                Signal::Ready => {
                                    if gate
                                        .compare_exchange(
                                            GATE_OPEN,
                                            GATE_COMMITTED,
                                            Ordering::SeqCst,
                                            Ordering::SeqCst,
                                        )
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
                    issues: Vec::new(),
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
            .compare_exchange(
                GATE_OPEN,
                GATE_CANCELLED,
                Ordering::SeqCst,
                Ordering::SeqCst,
            )
            .is_ok();
        if ok {
            t.cancel.cancel();
        }
        ok
    }

    /// 列出镜像的可用版本：服务器上已有的，以及经这个连接从服务器访问镜像仓库查到的全部版本。
    /// 仓库需要登录时使用服务器上 docker login 或凭据助手保存的凭据，凭据只在这次查询中使用。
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

        let (cred, helper_error) = credential(client, sudo, &name.registry, lookup).await;
        let remote = remote_call(client, &conn_name, &name, &daemon, cred.as_ref(), |q| {
            Box::pin(registry::list_tags(q))
        });
        let (remote, error) = match remote.await {
            Ok(tags) => (tags, None),
            // 凭据助手失败后匿名访问也被拒绝时，说明凭据助手的问题更有用。
            Err((FetchError::NeedLogin, _)) if helper_error.is_some() => (Vec::new(), helper_error),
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

    /// 容器的镜像在仓库里有没有更新：image 的版本号现在指向的摘要，和容器所用镜像（image_id）的摘要不同。
    /// 镜像不是从这个仓库拉取的（如自己构建的），或者查询仓库失败时当作没有更新。
    pub async fn image_update(
        &self,
        conn_id: &str,
        image: &str,
        image_id: &str,
        sudo: bool,
    ) -> ApiResult<bool> {
        let Some(name) = ImageName::parse(image) else {
            return Ok(false);
        };
        let tag = tag_of(image).to_string();
        let (lease, conn_name) = self.lease(conn_id)?;
        let client = &lease.client;
        let out = exec(client, &digests_script(sudo, image_id), LIST_TIMEOUT).await?;
        let (local, daemon, lookup) = {
            let s = parse_tags_output(&out);
            let lookup = registry::find_credential(s.config, &name.registry);
            (
                repo_digests(&s.local, &name),
                DaemonRegistry::parse(s.registry),
                lookup,
            )
        };
        drop(out);
        if local.is_empty() {
            return Ok(false);
        }
        let (cred, _) = credential(client, sudo, &name.registry, lookup).await;
        let remote = remote_call(
            client,
            &conn_name,
            &name,
            &daemon,
            cred.as_ref(),
            move |q| {
                let tag = tag.clone();
                Box::pin(async move { registry::manifest_digest(q, &tag).await })
            },
        )
        .await;
        debug!(
            conn = %conn_name,
            image,
            local = ?local,
            remote = ?remote.as_ref().map_err(|(_, m)| m.text()),
            "检查镜像更新"
        );
        Ok(remote.is_ok_and(|d| !local.contains(&d)))
    }

    /// 服务器上用 docker login 登录过的仓库地址，Docker Hub 写作 docker.io；只读地址，不读凭据。
    pub async fn logins(&self, conn_id: &str, sudo: bool) -> ApiResult<Vec<String>> {
        let (lease, _) = self.lease(conn_id)?;
        let script = format!("LC_ALL=C; export LC_ALL\n{}\n", config_script(sudo));
        let out = exec(&lease.client, &script, HELPER_TIMEOUT).await?;
        Ok(registry::logged_in(&out))
    }

    /// 在后台拉取镜像，返回任务 ID；进度和结果推到 sink。
    pub fn pull(
        self: &Arc<Self>,
        conn_id: &str,
        image: &str,
        sudo: bool,
        sink: TransferSink,
    ) -> ApiResult<String> {
        check_image(image)?;
        let command = docker_transfer::pull_command(sudo, image);
        self.spawn_transfer(conn_id, Direction::Pull, image, command, sink)
    }

    /// 在后台推送镜像，返回任务 ID；target 和 source 不同时先用 docker tag 打上新名称。进度和结果推到 sink。
    pub fn push(
        self: &Arc<Self>,
        conn_id: &str,
        source: &str,
        source_id: &str,
        target: &str,
        sudo: bool,
        sink: TransferSink,
    ) -> ApiResult<String> {
        check_image(source)?;
        check_image(target)?;
        if !docker_run::valid_image_id(source_id) {
            return Err(error::DOCKER_IMAGE_INVALID.err());
        }
        let command = docker_transfer::push_command(sudo, source, source_id, target);
        self.spawn_transfer(conn_id, Direction::Push, target, command, sink)
    }

    /// 在后台执行拉取或推送的命令，返回任务 ID；同一个连接上同一个镜像的同一种任务同时只允许一个。
    fn spawn_transfer(
        self: &Arc<Self>,
        conn_id: &str,
        dir: Direction,
        image: &str,
        command: String,
        sink: TransferSink,
    ) -> ApiResult<String> {
        let (lease, conn_name) = self.lease(conn_id)?;
        let id = new_id();
        let cancel = CancellationToken::new();
        let (stop, rx) = mpsc::unbounded_channel();
        let asked = Arc::new(AtomicBool::new(false));
        {
            let key = format!("{conn_id}/{dir:?}/{image}");
            let mut tasks = self.transfers.lock().unwrap();
            if tasks.values().any(|t| t.key == key) {
                return Err(match dir {
                    Direction::Pull => error::DOCKER_PULL_BUSY.err(),
                    Direction::Push => error::DOCKER_PUSH_BUSY.err(),
                });
            }
            tasks.insert(
                id.clone(),
                TransferTask {
                    key,
                    cancel: cancel.clone(),
                    stop,
                    asked: asked.clone(),
                },
            );
        }
        info!(conn = %conn_name, ?dir, image, task = %id, "开始传输镜像");

        let (svc, tid, image) = (self.clone(), id.clone(), image.to_string());
        tokio::spawn(async move {
            let client = &lease.client;
            let mut parser = TransferParser::new(dir);
            let result = {
                let run = client
                    .ssh
                    .exec_stream_input(&command, &cancel, rx, |out, data| {
                        for u in parser.feed(out == Output::Stderr, data) {
                            sink(u.into());
                        }
                    });
                tokio::select! {
                    r = run => Some(r),
                    _ = client.dead.cancelled() => None,
                }
            };
            for u in parser.finish() {
                sink(u.into());
            }
            let lost = || {
                client
                    .reason()
                    .unwrap_or_else(|| msg!("err.ssh.connectionLost", "连接断开"))
            };
            let ev = match result {
                Some(Err(SshError::Cancelled)) => TransferEvent::Cancelled,
                None => TransferEvent::Disconnected { error: lost() },
                Some(Err(e)) => TransferEvent::Disconnected { error: e.msg() },
                Some(Ok(_)) if client.dead.is_cancelled() => {
                    TransferEvent::Disconnected { error: lost() }
                }
                Some(Ok(Some(0))) => TransferEvent::Done,
                Some(Ok(_)) if asked.load(Ordering::SeqCst) && !parser.stop_refused() => {
                    TransferEvent::Cancelled
                }
                Some(Ok(code)) => TransferEvent::Failed {
                    reason: parser.reason(),
                    error: (dir == Direction::Push && code == Some(docker_transfer::TAG_CHANGED))
                        .then(|| {
                            msg!(
                                "err.docker.tagChanged",
                                "镜像标签已指向另一镜像，已停止推送。请刷新列表后重新确认"
                            )
                        }),
                },
            };
            info!(conn = %conn_name, ?dir, image, task = %tid, result = ?ev, "传输镜像结束");
            sink(ev);
            svc.transfers.lock().unwrap().remove(&tid);
        });
        Ok(id)
    }

    /// 取消拉取或推送，返回任务是否还在进行；命令真正结束后才推送结果，停止被拒绝时推送 CancelRefused。
    pub fn transfer_cancel(&self, id: &str) -> bool {
        match self.transfers.lock().unwrap().get(id) {
            Some(t) => {
                if !t.asked.swap(true, Ordering::SeqCst) {
                    let _ = t.stop.send(b"stop\n".to_vec());
                }
                true
            }
            None => false,
        }
    }

    /// 停止全部日志、拉取和推送：程序退出、前端页面重新加载时调用，之后应再关闭连接池。
    pub fn close_all(&self) {
        for c in std::mem::take(&mut *self.logs.lock().unwrap()).values() {
            c.cancel();
        }
        for t in self.transfers.lock().unwrap().values() {
            t.cancel.cancel();
        }
    }
}

/// 拉取和推送的镜像名会写进命令，要符合 Docker 的格式。
fn check_image(image: &str) -> ApiResult<()> {
    if docker_run::valid_image(image) {
        return Ok(());
    }
    Err(error::DOCKER_IMAGE_INVALID.msg(msg!(
        "err.dockerRecreate.image",
        "镜像名称格式不对：{image}",
        image
    )))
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
/// docker 成功时也可能在标准错误输出警告（如读不了 config.json），不能和 JSON 混在一起，失败时才再执行一次取报错。
fn plan_script(sudo: bool, container: &str) -> String {
    let d = docker(sudo);
    let c = docker_run::quote(container);
    format!(
        r##"LC_ALL=C; export LC_ALL
if ! o=$({d} inspect --type container -- {c} 2>/dev/null); then echo '#error'; {d} inspect --type container -- {c} 2>&1 >/dev/null | head -n 5; exit 0; fi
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

/// 读取到的 compose 项目：确认信息，能更换时要执行的项目，以及各服务要改的那一行。
struct ComposeRead {
    plan: ComposePlan,
    config: String,
    project: Option<Project>,
    lines: HashMap<String, compose::ImageLine>,
}

fn labels_script(sudo: bool, container: &str) -> String {
    let d = docker(sudo);
    let c = docker_run::quote(container);
    format!(
        r##"LC_ALL=C; export LC_ALL
if ! o=$({d} inspect --type container --format '{{{{json .Config.Labels}}}}' -- {c} 2>/dev/null); then echo '#error'; {d} inspect --type container -- {c} 2>&1 >/dev/null | head -n 5; exit 0; fi
echo '#labels'; printf '%s\n' "$o"
"##
    )
}

/// 检测 compose 命令、列出项目的容器和各自的服务、读取配置文件，并用 compose config 得到合并后的配置（warn 是它的标准错误）；
/// 各段内容前后用随机的 tag 分隔，不会和内容混淆。compose config 失败时不影响其他内容。
fn compose_probe_script(
    sudo: bool,
    tag: &str,
    project: &str,
    dir: &str,
    files: &[String],
    env_files: &[String],
) -> String {
    let d = docker(sudo);
    let s = if sudo { "sudo -n " } else { "" };
    let filter =
        |k: &str, v: &str| format!("--filter {}", docker_run::quote(&format!("label={k}={v}")));
    let mut out = format!(
        r##"LC_ALL=C; export LC_ALL
echo '{tag} tool'
t=; if {d} compose version >/dev/null 2>&1; then t=v2; elif command -v docker-compose >/dev/null 2>&1; then t=v1; fi; echo "$t"
echo '{tag} containers'
ids=$({d} ps -aq --no-trunc {} {}) || exit 1
if [ -n "$ids" ]; then
  rows=$({d} inspect --type container --format '{{{{.Id}}}} {{{{.Name}}}} {{{{.State.Status}}}} {{{{.Config.Image}}}} {{{{index .Config.Labels "{}"}}}} {{{{.Image}}}}' -- $ids) || exit 1
  printf '%s\n' "$rows" | while read -r id name state image service actual; do
    local_id=$({d} image inspect --format '{{{{.Id}}}}' -- "$image" 2>/dev/null) || local_id=-
    printf '%s %s %s %s %s %s %s\n' "$id" "$name" "$state" "$image" "$service" "$actual" "$local_id"
  done
fi
"##,
        filter(compose::PROJECT_LABEL, project),
        filter(compose::ONEOFF_LABEL, "False"),
        compose::SERVICE_LABEL,
    );
    for f in files {
        let f = docker_run::quote(f);
        out.push_str(&format!(
            "if o=$({s}cat -- {f} 2>&1); then echo '{tag} file'; printf '%s\\n' \"$o\"; else echo '{tag} error'; printf '%s\\n' \"$o\" | head -n 3; fi\n"
        ));
    }
    let args = compose::global_args(project, dir, files, env_files);
    let args = args
        .iter()
        .map(|a| docker_run::quote(a))
        .collect::<Vec<_>>()
        .join(" ");
    out.push_str(&format!(
        r##"cfg() {{ case "$t" in v2) {d} compose {args} config ;; v1) {s}docker-compose {args} config ;; esac; }}
echo '{tag} config'
{{ e=$(cfg </dev/null 2>&1 >&3 3>&-); }} 3>&1 && echo '{tag} verified'
echo '{tag} warn'; printf '%s\n' "$e"
"##
    ));
    out
}

/// 配置文件的内容，或读取失败的原因。
type FileText = Result<String, String>;

#[derive(Serialize)]
struct ProbeContainer {
    container: ServiceContainer,
    image: String,
    service: String,
    image_id: String,
    local_id: String,
}

struct Probe {
    tool: Option<Tool>,
    verified: bool,
    containers: Vec<ProbeContainer>,
    files: Vec<FileText>,
    /// compose config 的标准输出和标准错误。
    config: String,
    warn: String,
}

fn parse_probe(text: &str, tag: &str) -> Probe {
    let mut p = Probe {
        tool: None,
        verified: false,
        containers: Vec::new(),
        files: Vec::new(),
        config: String::new(),
        warn: String::new(),
    };
    let mut section = "";
    let mut buf = String::new();
    let flush = |section: &str, buf: &mut String, p: &mut Probe| {
        let s = std::mem::take(buf);
        match section {
            "file" => p.files.push(Ok(s)),
            "error" => p.files.push(Err(s.trim().to_string())),
            "config" => p.config = s,
            "verified" => p.verified = true,
            "warn" => p.warn = s,
            _ => {}
        }
    };
    for line in text.split_inclusive('\n') {
        if let Some(
            name @ ("tool" | "containers" | "file" | "error" | "config" | "verified" | "warn"),
        ) = line
            .trim_end()
            .strip_prefix(tag)
            .and_then(|r| r.strip_prefix(' '))
        {
            flush(section, &mut buf, &mut p);
            section = name;
            continue;
        }
        match section {
            "tool" => match line.trim() {
                "v2" => p.tool = Some(Tool::V2),
                "v1" => p.tool = Some(Tool::V1),
                _ => {}
            },
            "containers" => {
                let fields: Vec<_> = line.split_whitespace().collect();
                if let &[id, name, state, image, service, image_id, local_id] = fields.as_slice() {
                    p.containers.push(ProbeContainer {
                        container: ServiceContainer {
                            id: id.to_string(),
                            name: name.trim_start_matches('/').to_string(),
                            state: state.to_string(),
                        },
                        image: image.to_string(),
                        service: service.to_string(),
                        image_id: image_id.to_string(),
                        local_id: local_id.to_string(),
                    });
                }
            }
            "file" | "error" | "config" | "warn" => buf.push_str(line),
            _ => {}
        }
    }
    flush(section, &mut buf, &mut p);
    p
}

/// compose 的项目名会作为 -p 的参数，不能以 - 开头。
fn valid_project(s: &str) -> bool {
    !s.is_empty() && s.len() <= 255 && !s.starts_with('-') && !s.chars().any(char::is_control)
}

fn label_list(labels: &serde_json::Map<String, Value>, key: &str, dir: &str) -> Vec<String> {
    let v = labels.get(key).and_then(Value::as_str).unwrap_or_default();
    v.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| compose::absolute(s, dir))
        .collect()
}

async fn read_compose(client: &Client, sudo: bool, container: &str) -> ApiResult<ComposeRead> {
    let out = exec(client, &labels_script(sudo, container), LIST_TIMEOUT).await?;
    let labels = match out.split_once('\n') {
        Some(("#labels", rest)) => serde_json::from_str::<Value>(rest.trim()).ok(),
        Some(("#error", rest)) if !rest.trim().is_empty() => {
            return Err(error::DOCKER_FAILED.cause(rest.trim().to_string()));
        }
        _ => None,
    };
    let labels = labels
        .and_then(|v| v.as_object().cloned())
        .ok_or_else(|| error::DOCKER_FAILED.err())?;
    let label = |k: &str| {
        labels
            .get(k)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let (name, dir) = (label(compose::PROJECT_LABEL), label(compose::DIR_LABEL));
    if name.is_empty() {
        return Err(error::DOCKER_RECREATE_UNSUPPORTED.msg(msg!(
            "err.composeRecreate.notCompose",
            "这个容器不是由 docker compose 创建的"
        )));
    }
    let files = label_list(&labels, compose::FILES_LABEL, &dir);
    let env_files = label_list(&labels, compose::ENV_FILES_LABEL, &dir);

    let mut read = ComposeRead {
        plan: ComposePlan {
            project: name.clone(),
            revision: String::new(),
            dir: dir.clone(),
            files: files.clone(),
            command: Vec::new(),
            services: Vec::new(),
            warning: None,
            blocked: None,
        },
        project: None,
        config: String::new(),
        lines: HashMap::new(),
    };
    if !valid_project(&name) {
        read.plan.blocked = Some(msg!(
            "err.composeRecreate.name",
            "项目名含有不支持的字符：{project}",
            project = name
        ));
        return Ok(read);
    }
    if dir.is_empty() || files.is_empty() {
        read.plan.blocked = Some(msg!(
            "err.composeRecreate.noFiles",
            "容器上没有记录这个项目的工作目录和配置文件，无法确定要修改哪个文件"
        ));
        return Ok(read);
    }

    let tag = format!("#rc-{}", &new_id()[..8]);
    let out = exec(
        client,
        &compose_probe_script(sudo, &tag, &name, &dir, &files, &env_files),
        LIST_TIMEOUT,
    )
    .await?;
    let mut probe = parse_probe(&out, &tag);
    probe
        .containers
        .sort_by(|a, b| a.container.id.cmp(&b.container.id));
    read.plan.revision = docker_run::revision(
        serde_json::to_vec(&(
            &name,
            &dir,
            &files,
            &env_files,
            &probe.files,
            &probe.config,
            &probe.containers,
        ))
        .map_err(|_| error::DOCKER_FAILED.err())?,
    );
    let resolved = compose::parse_config(&probe.config);
    read.config = probe.config;
    let unset = compose::unset_variables(&probe.warn);
    if !unset.is_empty() {
        read.plan.warning = Some(msg!(
            "docker.composeRecreate.unset",
            "配置文件里用到的变量 {names} 没有设置，重建后会变成空值。如果当初是在终端里临时设置的，请先取消，把它们写进工作目录的 .env 文件再更换",
            names = unset.join(", ")
        ));
    }

    // 按服务分组，服务按名称排序。
    let mut groups: Vec<(String, Vec<ProbeContainer>)> = Vec::new();
    for c in probe.containers {
        match groups.iter_mut().find(|g| g.0 == c.service) {
            Some(g) => g.1.push(c),
            None => groups.push((c.service.clone(), vec![c])),
        }
    }
    groups.sort_by(|a, b| a.0.cmp(&b.0));

    let mut texts = Vec::new();
    let mut read_error = None;
    for (i, f) in files.iter().enumerate() {
        match probe.files.get(i) {
            Some(Ok(t)) => texts.push(t.as_str()),
            r => {
                let reason = match r {
                    Some(Err(e)) => e.lines().last().unwrap_or_default().to_string(),
                    _ => String::new(),
                };
                read_error = Some(msg!(
                    "err.composeRecreate.readFailed",
                    "读取配置文件 {file} 失败：{reason}",
                    file = f,
                    reason
                ));
                break;
            }
        }
    }

    for (service, containers) in groups {
        let resolved = resolved.get(&service);
        let count = containers.len() as u32;
        let mut s = ServicePlan {
            service: service.clone(),
            file: None,
            line: 0,
            image: None,
            prefix: String::new(),
            suffix: String::new(),
            running: containers[0].image.clone(),
            image_id: containers[0].image_id.clone(),
            state: if containers.iter().any(|c| {
                matches!(
                    c.container.state.as_str(),
                    "running" | "restarting" | "paused"
                )
            }) {
                RunState::Running
            } else {
                RunState::Stopped
            },
            containers: Vec::new(),
            scale: compose::keep_scale(count, resolved),
            blocked: None,
        };
        if read_error.is_none() {
            let effective = resolved.and_then(|r| r.image.as_deref());
            match find_service_image(&texts, &files, &service, effective) {
                Ok((i, line)) => {
                    s.blocked = baseline_error(&containers, &line.value);
                    s.file = Some(files[i].clone());
                    s.line = line.index + 1;
                    s.image = Some(line.value.clone());
                    s.prefix = line.prefix.clone();
                    s.suffix = line.suffix.clone();
                    read.lines.insert(service, line);
                }
                Err(m) => s.blocked = Some(m),
            }
        }
        s.containers = containers.into_iter().map(|c| c.container).collect();
        read.plan.services.push(s);
    }

    if let Some(m) = read_error {
        read.plan.blocked = Some(m);
        return Ok(read);
    }
    let Some(tool) = probe.tool else {
        read.plan.blocked = Some(msg!(
            "err.composeRecreate.noTool",
            "服务器上找不到 docker compose 或 docker-compose 命令"
        ));
        return Ok(read);
    };
    if tool == Tool::V1 {
        read.plan.blocked = Some(msg!(
            "err.composeRecreate.v2",
            "自动更换镜像需要支持 --pull never 的 Docker Compose V2 插件，请升级或手动部署"
        ));
    } else if !probe.verified || resolved.is_empty() {
        read.plan.blocked = Some(msg!(
            "err.composeRecreate.configMismatch",
            "无法确认合并后的 Compose 配置与预期一致，已停止自动部署"
        ));
    }
    let project = Project {
        tool,
        name,
        dir,
        files,
        env_files,
    };
    read.plan.command = project.base();
    read.project = Some(project);
    Ok(read)
}

/// Compose up 只能按服务统一启动或停止；混合状态、标签漂移等无法安全自动回滚。
fn baseline_error(containers: &[ProbeContainer], image: &str) -> Option<Msg> {
    let first = containers.first()?;
    for c in containers {
        if c.image != image {
            return Some(msg!(
                "composeRecreate.drift",
                "容器使用 {running}，配置指定 {image}。请先手动统一镜像，再更换",
                running = c.image,
                image
            ));
        }
        if !docker_run::valid_image_id(&c.image_id)
            || c.image_id != first.image_id
            || c.image_id != c.local_id
            || !matches!(c.container.state.as_str(), "running" | "created" | "exited")
            || (c.container.state == "running") != (first.container.state == "running")
        {
            return Some(msg!(
                "err.composeRecreate.serviceMismatch",
                "服务 {service} 的镜像标签、镜像 ID、容器数或状态与预期不符，或无法核实",
                service = c.service
            ));
        }
    }
    None
}

/// 在配置文件里找服务的 image 那一行，返回所在文件的序号；不能更换时返回原因。
/// effective 是 compose 合并后实际使用的镜像，和找到的那一行不同时改了也不会生效，不能更换。
fn find_service_image(
    texts: &[&str],
    files: &[String],
    service: &str,
    effective: Option<&str>,
) -> Result<(usize, compose::ImageLine), Msg> {
    if !compose::valid_service(service) {
        return Err(msg!(
            "err.composeRecreate.serviceName",
            "服务名 {service} 含有不支持的字符",
            service
        ));
    }
    let (i, found) = compose::find_in_files(texts, service);
    let file = &files[i];
    match found {
        Found::Image(line) => match effective {
            None => Err(msg!(
                "err.composeRecreate.configMismatch",
                "无法确认合并后的 Compose 配置与预期一致，已停止自动部署"
            )),
            Some(effective) if effective == line.value => Ok((i, line)),
            Some(effective) => Err(msg!(
                "err.composeRecreate.overridden",
                "服务 {service} 实际使用的镜像是 {effective}，不是 {file} 里写的 {image}，可能被其他配置覆盖，请手动编辑",
                service,
                effective,
                file,
                image = line.value
            )),
        },
        Found::Variable(image) => Err(msg!(
            "err.composeRecreate.variable",
            "配置文件 {file} 里的镜像写成了变量（{image}），请修改变量的值后手动执行 docker compose up -d",
            file,
            image
        )),
        Found::Unsupported => Err(msg!(
            "err.composeRecreate.unsupported",
            "配置文件 {file} 里服务 {service} 的 image 写法无法自动修改，请手动编辑",
            file,
            service
        )),
        Found::Build => Err(msg!(
            "err.composeRecreate.build",
            "服务 {service} 用 build 从源码构建，配置文件里没有可以更换的镜像",
            service
        )),
        Found::Service | Found::Absent => Err(msg!(
            "err.composeRecreate.notFound",
            "在配置文件里找不到服务 {service} 的 image",
            service
        )),
    }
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
    let mut info = sections
        .get("#info")
        .map(|s| s.split_whitespace())
        .into_iter()
        .flatten();
    let daemon = Daemon {
        log_driver: info.next().unwrap_or_default().to_string(),
        cgroup: info.next().unwrap_or_default().to_string(),
    };
    docker_run::plan(&container, image.as_ref(), &daemon).ok_or(Bad::Invalid)
}

/// 读取服务器上已有的版本、守护进程的仓库设置和 docker login 保存凭据的 config.json。
/// 用 sudo 时 config.json 也以 root 身份读，和 sudo docker pull 用的是同一份。
fn tags_script(sudo: bool, repo: &str) -> String {
    let local = format!(
        "{} image ls --format '{{{{.Tag}}}}' -- {}",
        docker(sudo),
        docker_run::quote(repo)
    );
    registry_script(sudo, &local)
}

/// 和 tags_script 一样，只是 #local 一节换成镜像拉取时记下的摘要（名称@sha256:...），每行一个。
fn digests_script(sudo: bool, image_id: &str) -> String {
    let local = format!(
        "{} image inspect --format '{{{{range .RepoDigests}}}}{{{{println .}}}}{{{{end}}}}' -- {}",
        docker(sudo),
        docker_run::quote(image_id)
    );
    registry_script(sudo, &local)
}

fn registry_script(sudo: bool, local: &str) -> String {
    let d = docker(sudo);
    let config = config_script(sudo);
    format!(
        r##"LC_ALL=C; export LC_ALL
echo '#local'
{local} 2>/dev/null
echo '#registry'
{d} info --format '{{{{json .RegistryConfig}}}}' 2>/dev/null
echo '#config'
{config}
"##
    )
}

/// 输出 docker login 保存凭据的 config.json；用 sudo 时以 root 身份读，和 sudo docker 用的是同一份。
fn config_script(sudo: bool) -> String {
    let cat = r#"cat "${DOCKER_CONFIG:-$HOME/.docker}/config.json" 2>/dev/null"#;
    if sudo {
        format!("sudo -n sh -c '{cat}'")
    } else {
        cat.to_string()
    }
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
    let key = docker_run::quote(key);
    let bin = format!("docker-credential-{helper}");
    let run = if sudo {
        format!("sudo -n env PATH=\"$PATH:/usr/local/bin:/usr/bin:/bin\" {bin}")
    } else {
        bin
    };
    format!(
        "LC_ALL=C; export LC_ALL\n\
         PATH=\"$PATH:/usr/local/bin:/usr/bin:/bin\"\n\
         d=$(command -v docker 2>/dev/null || true)\n\
         [ -n \"$d\" ] && PATH=\"$(dirname \"$d\"):$PATH\"\n\
         export PATH\n\
         err=$(mktemp 2>/dev/null || echo /tmp/rain-term-helper-$$)\n\
         out=$(printf '%s' {key} | {run} get 2>\"$err\")\n\
         code=$?\n\
         echo \"#exit $code\"\n\
         printf '%s\\n' \"$out\"\n\
         if [ \"$code\" -ne 0 ]; then cat \"$err\"; fi\n\
         rm -f \"$err\"\n"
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
            let reason = rest
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .unwrap_or_default();
            Err(fail(&reason.chars().take(200).collect::<String>()))
        }
    }
}

/// 访问仓库用的凭据：先问凭据助手，取不到时用 config.json 里保存的；第二项是凭据助手出错的原因。
async fn credential(
    client: &Client,
    sudo: bool,
    registry: &str,
    lookup: Lookup,
) -> (Option<Credential>, Option<Msg>) {
    let mut helper_error = None;
    let mut cred = None;
    if let Some(helper) = &lookup.helper {
        match read_helper(client, sudo, helper, &registry::helper_key(registry)).await {
            Ok(c) => cred = c,
            Err(m) => helper_error = Some(m),
        }
    }
    (cred.or(lookup.stored), helper_error)
}

/// 镜像名里的版本号，没写时是 latest。
fn tag_of(image: &str) -> &str {
    match image.rfind(':') {
        Some(i) if !image[i + 1..].contains('/') => &image[i + 1..],
        _ => "latest",
    }
}

fn same_tag(a: &str, b: &str) -> bool {
    match (ImageName::parse(a), ImageName::parse(b)) {
        (Some(x), Some(y)) => {
            x.registry == y.registry && x.path == y.path && tag_of(a) == tag_of(b)
        }
        _ => false,
    }
}

/// RepoDigests 里属于 name 这个仓库的摘要；同一个镜像也可能是从别的仓库拉取或推送过的。
fn repo_digests(lines: &[String], name: &ImageName) -> Vec<String> {
    lines
        .iter()
        .filter_map(|l| {
            let (repo, digest) = l.split_once('@')?;
            let n = ImageName::parse(repo)?;
            (n.registry == name.registry && n.path == name.path)
                .then(|| digest.to_ascii_lowercase())
        })
        .collect()
}

type BoxFuture<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

const REGISTRY_UA: &str = concat!("rain-term/", env!("CARGO_PKG_VERSION"));

/// 在 SSH 服务器上用 curl 访问镜像仓库，和 docker pull 走同一条网络。
struct SshHttp<'a> {
    client: &'a Client,
    insecure: bool,
}

impl RegistryHttp for SshHttp<'_> {
    fn send<'a>(
        &'a self,
        method: Method,
        url: &'a Url,
        headers: HeaderMap,
        body: Option<Vec<u8>>,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<HttpReply, FetchError>> + Send + 'a>,
    > {
        Box::pin(async move {
            let pairs: Vec<(String, String)> = headers
                .iter()
                .filter_map(|(k, v)| Some((k.as_str().to_string(), v.to_str().ok()?.to_string())))
                .collect();
            let body = match body {
                Some(b) => Some(String::from_utf8(b).map_err(|e| FetchError::Bad(e.to_string()))?),
                None => None,
            };
            let script = registry::curl_script(
                method.as_str(),
                url.as_str(),
                &pairs,
                body.as_deref(),
                self.insecure,
                REGISTRY_REQUEST_TIMEOUT.as_secs(),
                REGISTRY_UA,
            );
            let timeout = REGISTRY_REQUEST_TIMEOUT + Duration::from_secs(5);
            let out = exec(self.client, &script, timeout)
                .await
                .map_err(|e| FetchError::Network(e.msg.text().to_string()))?;
            registry::parse_curl_output(&out)
        })
    }
}

async fn query_registry<T>(
    client: &Client,
    http: &dyn RegistryHttp,
    name: &ImageName,
    daemon: &DaemonRegistry,
    cred: Option<&Credential>,
    call: &(dyn for<'q> Fn(&'q Query<'q>) -> BoxFuture<'q, Result<T, FetchError>> + Sync),
) -> Result<T, (FetchError, Msg)> {
    let registry = name.registry.as_str();
    let unreachable = |reason: String| {
        let m = FetchError::Network(reason.clone()).msg(registry);
        (FetchError::Network(reason), m)
    };
    let endpoint = name
        .endpoint()
        .ok_or_else(|| unreachable(registry.to_string()))?;
    let insecure = daemon.insecure(registry);
    let mirrors = if name.is_hub() {
        daemon.mirrors.clone()
    } else {
        Vec::new()
    };
    let q = Query {
        http,
        path: &name.path,
        endpoint,
        plain_fallback: insecure,
        mirrors: &mirrors,
        cred,
    };
    let r = tokio::select! {
        r = tokio::time::timeout(REGISTRY_TIMEOUT, call(&q)) => r,
        _ = client.dead.cancelled() => {
            let reason = client.reason().unwrap_or_else(|| msg!("err.ssh.connectionLost", "连接断开"));
            return Err((FetchError::Network(reason.text().to_string()), reason));
        }
    };
    match r {
        Err(_) => {
            let m = msg!(
                "err.registry.timeout",
                "访问镜像仓库 {registry} 超时",
                registry
            );
            Err((FetchError::Network(String::new()), m))
        }
        Ok(Ok(v)) => Ok(v),
        Ok(Err(e)) => {
            let m = e.msg(registry);
            Err((e, m))
        }
    }
}

/// 经这个连接从服务器访问镜像仓库，请求和域名解析都在服务器上进行；call 是要做的查询。
/// 先经 SSH 端口转发访问；转发不可用或连不上时，改在服务器上用 curl 发出同样的请求。
async fn remote_call<T>(
    client: &Client,
    conn_name: &str,
    name: &ImageName,
    daemon: &DaemonRegistry,
    cred: Option<&Credential>,
    call: impl for<'q> Fn(&'q Query<'q>) -> BoxFuture<'q, Result<T, FetchError>> + Sync,
) -> Result<T, (FetchError, Msg)> {
    let registry = name.registry.as_str();
    let unreachable = |reason: String| {
        let m = FetchError::Network(reason.clone()).msg(registry);
        (FetchError::Network(reason), m)
    };
    let insecure = daemon.insecure(registry);
    let socks = async {
        let proxy = client
            .ssh
            .socks5_proxy(conn_name)
            .await
            .map_err(|e| unreachable(e.to_string()))?;
        let http = reqwest::Client::builder()
            .user_agent(REGISTRY_UA)
            .timeout(REGISTRY_REQUEST_TIMEOUT)
            .tls_danger_accept_invalid_certs(insecure)
            .proxy(reqwest::Proxy::all(proxy.url()).map_err(|e| unreachable(e.to_string()))?)
            .build()
            .map_err(|e| unreachable(e.to_string()))?;
        match query_registry(client, &http, name, daemon, cred, &call).await {
            Ok(v) => Ok(v),
            Err((e, m))
                if m.i18n == "err.registry.timeout" || m.i18n == "err.ssh.connectionLost" =>
            {
                Err((e, m))
            }
            // 服务器连不上目标地址时，代理记下的原因比 reqwest 的报错具体。
            Err((FetchError::Network(reason), _)) => match proxy.last_error() {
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
            Err(e) => Err(e),
        }
    };
    match socks.await {
        Ok(v) => Ok(v),
        Err((e, m)) if !matches!(e, FetchError::Network(_)) => Err((e, m)),
        Err(socks_err) => {
            let http = SshHttp { client, insecure };
            match query_registry(client, &http, name, daemon, cred, &call).await {
                Ok(v) => Ok(v),
                Err((FetchError::Network(reason), _)) if reason.contains("curl not found") => {
                    Err(socks_err)
                }
                Err(e) => Err(e),
            }
        }
    }
}

/// 不支持更换镜像的原因。
fn unsupported(p: &Plan) -> Option<Msg> {
    if let Some(project) = &p.compose {
        Some(msg!(
            "err.dockerRecreate.compose",
            "这个容器由 docker compose（项目 {project}）管理，请在容器管理窗口的 Compose 页更换镜像",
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

/// 从容器标签读出的 compose 项目位置。
struct ComposeRef {
    name: String,
    dir: String,
    files: Vec<String>,
    env_files: Vec<String>,
}

async fn read_compose_ref(client: &Client, sudo: bool, container: &str) -> ApiResult<ComposeRef> {
    let out = exec(client, &labels_script(sudo, container), LIST_TIMEOUT).await?;
    let labels = match out.split_once('\n') {
        Some(("#labels", rest)) => serde_json::from_str::<Value>(rest.trim()).ok(),
        Some(("#error", rest)) if !rest.trim().is_empty() => {
            return Err(error::DOCKER_FAILED.cause(rest.trim().to_string()));
        }
        _ => None,
    };
    let labels = labels
        .and_then(|v| v.as_object().cloned())
        .ok_or_else(|| error::DOCKER_FAILED.err())?;
    let label = |k: &str| {
        labels
            .get(k)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let name = label(compose::PROJECT_LABEL);
    if name.is_empty() {
        return Err(error::DOCKER_COMPOSE_ACTION_FAILED.msg(msg!(
            "err.composeRecreate.notCompose",
            "这个容器不是由 docker compose 创建的"
        )));
    }
    if !valid_project(&name) {
        return Err(error::DOCKER_COMPOSE_ACTION_FAILED.msg(msg!(
            "err.composeRecreate.name",
            "项目名含有不支持的字符：{project}",
            project = name
        )));
    }
    let dir = label(compose::DIR_LABEL);
    if !dir.is_empty() && !valid_path(&dir) {
        return Err(error::DOCKER_COMPOSE_ACTION_FAILED.err());
    }
    let files = label_list(&labels, compose::FILES_LABEL, &dir);
    let env_files = label_list(&labels, compose::ENV_FILES_LABEL, &dir);
    if files.iter().chain(&env_files).any(|p| !valid_path(p)) {
        return Err(error::DOCKER_COMPOSE_ACTION_FAILED.err());
    }
    Ok(ComposeRef {
        name,
        dir,
        files,
        env_files,
    })
}

fn valid_path(s: &str) -> bool {
    !s.is_empty() && s.len() <= 4096 && !s.chars().any(char::is_control)
}

/// 用 docker compose 对整个项目执行操作；失败时输出 #error 和报错原文。
fn compose_action_script(sudo: bool, action: ComposeAction, project: &ComposeRef) -> String {
    let d = docker(sudo);
    let s = if sudo { "sudo -n " } else { "" };
    let args = compose::global_args(
        &project.name,
        &project.dir,
        &project.files,
        &project.env_files,
    )
    .iter()
    .map(|a| docker_run::quote(a))
    .collect::<Vec<_>>()
    .join(" ");
    let dir = docker_run::quote(&project.dir);
    let op = action.cmd();
    format!(
        r##"LC_ALL=C; export LC_ALL
if {d} compose version >/dev/null 2>&1; then compose() {{ {d} compose "$@"; }}
elif command -v docker-compose >/dev/null 2>&1; then compose() {{ {s} docker-compose "$@"; }}
else echo '#error'; echo 'docker compose not found'; exit 0; fi
cd -- {dir} || {{ echo '#error'; echo "cannot cd to project directory"; exit 0; }}
if ! out=$(compose {args} {op} 2>&1); then echo '#error'; printf '%s\n' "$out" | head -n 5; exit 0; fi
"##
    )
}

/// 没有工作目录或配置文件时，按项目标签启动、停止或重启现有容器。
fn compose_containers_script(sudo: bool, action: ComposeAction, project: &str) -> String {
    let d = docker(sudo);
    let filter = docker_run::quote(&format!("label={}={project}", compose::PROJECT_LABEL));
    let op = action.cmd();
    format!(
        r##"LC_ALL=C; export LC_ALL
ids=$({d} ps -aq --filter {filter} 2>/dev/null)
if [ -z "$ids" ]; then echo '#error'; echo 'no containers in this compose project'; exit 0; fi
if ! out=$({d} {op} -- $ids 2>&1); then echo '#error'; printf '%s\n' "$out" | head -n 5; exit 0; fi
"##
    )
}

/// 启动、停止或重启容器的脚本；失败时输出 #error 和报错原文。
fn action_script(sudo: bool, action: ContainerAction, container: &str) -> String {
    let d = docker(sudo);
    let c = docker_run::quote(container);
    let op = action.cmd();
    format!(
        r##"LC_ALL=C; export LC_ALL
if ! out=$({d} {op} -- {c} 2>&1); then echo '#error'; printf '%s\n' "$out" | head -n 5; exit 0; fi
"##
    )
}

/// 成功时 docker 把容器名写到标准输出；失败时脚本输出 #error。
fn parse_action(text: &str) -> Result<(), Bad> {
    let text = text.trim();
    if text == "#error" {
        return Err(Bad::Invalid);
    }
    if let Some(rest) = text.strip_prefix("#error") {
        let cause = rest.trim();
        return Err(if cause.is_empty() {
            Bad::Invalid
        } else {
            Bad::Docker(cause.to_string())
        });
    }
    Ok(())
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
    let stop = docker_transfer::stop_fn(sudo);
    format!(
        "sh -c 'exec 3<&0; {stop}{d} logs --tail {tail} -t -f -- {container} & p=$!; \
         {{ cat <&3 >/dev/null 2>&1; stop $p; }} & w=$!; \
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
        assert_eq!(
            list[0].mem_limit,
            Some((7.6 * 1024.0 * 1024.0 * 1024.0) as u64)
        );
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
    fn parses_compose_probe() {
        let tag = "#rc-1";
        let s = compose_probe_script(
            true,
            tag,
            "site",
            "/srv",
            &["/srv/a b.yml".into()],
            &["/srv/.env".into()],
        );
        assert!(s.contains("--filter 'label=com.docker.compose.project=site'"));
        assert!(s.contains("{{index .Config.Labels \"com.docker.compose.service\"}} {{.Image}}"));
        assert!(s.contains("if o=$(sudo -n cat -- '/srv/a b.yml' 2>&1); then echo '#rc-1 file'"));
        let args = "'-p' 'site' '--project-directory' '/srv' '-f' '/srv/a b.yml' '--env-file' '/srv/.env' config ;;";
        assert!(
            s.contains(&format!(
                "v2) sudo -n docker compose {args} v1) sudo -n docker-compose {args}"
            )),
            "参数和 up 相同"
        );

        let out = "#rc-1 tool\nv2\n#rc-1 containers\nabc /site-web-1 running nginx:1.25 web old new\ndef /site-db-1 exited postgres:16 db pg pg\nxyz no-service running x \n\
#rc-1 file\nservices:\n  web:\n    image: nginx:1.25\r\n#rc-1 file\n#rc-1 file x\n#rc-1 error\ncat: x: Permission denied\n#rc-1 config\nservices: {}\n#rc-1 verified\n#rc-1 warn\nWARNING: x\n";
        let p = parse_probe(out, tag);
        assert!(p.verified);
        assert_eq!(p.containers[0].image_id, "old");
        assert_eq!(p.containers[0].local_id, "new");
        assert_eq!(p.tool, Some(Tool::V2));
        assert_eq!(p.containers.len(), 2, "没有服务标签的容器不算");
        let db = &p.containers[1];
        assert_eq!(
            (
                db.container.name.as_str(),
                db.container.state.as_str(),
                db.service.as_str()
            ),
            ("site-db-1", "exited", "db")
        );
        assert_eq!(p.containers[0].image, "nginx:1.25");
        assert_eq!(p.files.len(), 3);
        assert_eq!(
            p.files[0],
            Ok("services:\n  web:\n    image: nginx:1.25\r\n".to_string())
        );
        assert_eq!(
            p.files[1],
            Ok("#rc-1 file x\n".to_string()),
            "内容里不是单独一行的标记照常保留"
        );
        assert_eq!(p.files[2], Err("cat: x: Permission denied".to_string()));
        assert_eq!(
            (p.config.as_str(), p.warn.as_str()),
            ("services: {}\n", "WARNING: x\n")
        );
        assert!(valid_project("my_site-1"));
        assert!(!valid_project("-f"));
    }

    #[test]
    fn refuses_overridden_image() {
        let text = "services:\n  web:\n    image: nginx:1.25\n";
        let files = ["/srv/compose.yaml".to_string()];
        let find = |effective| find_service_image(&[text], &files, "web", effective);
        assert!(find(None).is_err(), "读不到合并后的配置时不能自动更换");
        assert!(find(Some("nginx:1.25")).is_ok());
        assert_eq!(
            find(Some("nginx:1.26")).unwrap_err().i18n,
            "err.composeRecreate.overridden"
        );
    }

    #[test]
    fn compose_requires_a_reproducible_baseline() {
        let id = format!("sha256:{}", "a".repeat(64));
        let mut p = parse_probe(
            &format!(
                "#r containers\na a running nginx web {id} {id}\nb b running nginx web {id} {id}\n"
            ),
            "#r",
        );
        let c = &mut p.containers;
        assert_eq!(c.len(), 2);
        assert!(baseline_error(c, "nginx").is_none());
        assert_eq!(
            baseline_error(c, "nginx:1.26").unwrap().i18n,
            "composeRecreate.drift"
        );
        c[1].local_id = format!("sha256:{}", "b".repeat(64));
        assert!(baseline_error(c, "nginx").is_some(), "标签移动");
        c[1].image_id = c[1].local_id.clone();
        assert!(baseline_error(c, "nginx").is_some(), "副本镜像不一致");
        c[1].image_id = id.clone();
        c[1].local_id = id;
        for state in ["exited", "paused", "dead", "restarting"] {
            c[1].container.state = state.into();
            assert!(baseline_error(c, "nginx").is_some(), "{state}");
        }
        assert!(same_tag("nginx", "docker.io/library/nginx:latest"));
        assert!(!same_tag("nginx", "nginx:1.26"));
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
        assert_eq!(
            list[1].containers,
            vec!["web", "web2"],
            "同一个镜像的每个名称都算"
        );
        assert_eq!(list[2].repository, "<none>");
        assert!(list[2].containers.is_empty());

        assert_eq!(
            parse_images("#images\n#used\n").unwrap(),
            vec![],
            "没有镜像"
        );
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
        assert_eq!(
            list[0].compose_service.as_deref(),
            Some("web"),
            "读不到 inspect 的标签时用 docker ps 的"
        );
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
        assert_eq!(
            c.compose_files,
            vec!["/srv/app/compose.yaml", "/srv/app/compose.prod.yaml"]
        );
        assert!(
            list_script(false, false)
                .contains("{{.HostConfig.AutoRemove}} {{json .Config.Labels}}' $ids")
        );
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
        assert_eq!(
            p.unsupported[0].i18n, "docker.recreate.lost.noImage",
            "读不到镜像配置"
        );
        assert!(unsupported(&p).is_none());

        assert_eq!(
            parse_plan("#error\nError: No such container: x\n").unwrap_err(),
            Bad::Docker("Error: No such container: x".into())
        );
        assert_eq!(
            parse_plan("#container\nnot json\n").unwrap_err(),
            Bad::Invalid
        );
        let script = plan_script(true, "web");
        assert!(script.contains("sudo -n docker inspect --type container -- 'web'"));
        assert!(script.contains("--format '{{.Image}}'"));
        assert!(
            script.contains("-- 'web' 2>/dev/null); then echo '#error'"),
            "警告不混进 JSON"
        );
        let script = labels_script(false, "web");
        assert!(
            script.contains("{{json .Config.Labels}}' -- 'web' 2>/dev/null); then echo '#error'")
        );
    }

    #[test]
    fn image_tags_scripts() {
        let s = tags_script(true, "harbor.local:5000/team/app");
        assert!(s.contains(
            "sudo -n docker image ls --format '{{.Tag}}' -- 'harbor.local:5000/team/app'"
        ));
        assert!(s.contains("sudo -n docker info --format '{{json .RegistryConfig}}'"));
        assert!(s.contains(
            r#"sudo -n sh -c 'cat "${DOCKER_CONFIG:-$HOME/.docker}/config.json" 2>/dev/null'"#
        ));
        assert!(tags_script(false, "redis").contains("\ncat \"${DOCKER_CONFIG"));

        let h = helper_script(true, "pass", "https://index.docker.io/v1/");
        assert!(h.contains("/usr/local/bin"));
        assert!(h.contains(
            "printf '%s' 'https://index.docker.io/v1/' | sudo -n env PATH=\"$PATH:/usr/local/bin:/usr/bin:/bin\" docker-credential-pass get"
        ));
        assert!(h.contains("2>\"$err\""));
        assert!(!h.contains("2>&1"));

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

        let d = digests_script(false, "sha256:aaaa");
        assert!(d.contains("docker image inspect --format '{{range .RepoDigests}}{{println .}}{{end}}' -- 'sha256:aaaa' 2>/dev/null"));
        assert!(d.contains("echo '#config'"));
    }

    #[test]
    fn image_update_digests() {
        assert_eq!(tag_of("redis"), "latest");
        assert_eq!(tag_of("redis:7.4"), "7.4");
        assert_eq!(tag_of("harbor.local:5000/app"), "latest");
        assert_eq!(tag_of("harbor.local:5000/app:v2"), "v2");

        let lines: Vec<String> = [
            "nginx@sha256:AAAA",
            "docker.io/library/nginx@sha256:bbbb",
            "ghcr.io/me/nginx@sha256:cccc",
            "broken",
        ]
        .map(String::from)
        .to_vec();
        let name = ImageName::parse("nginx:latest").unwrap();
        assert_eq!(
            repo_digests(&lines, &name),
            vec!["sha256:aaaa", "sha256:bbbb"]
        );
        let ghcr = ImageName::parse("ghcr.io/me/nginx:1").unwrap();
        assert_eq!(repo_digests(&lines, &ghcr), vec!["sha256:cccc"]);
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
        let start = action_script(false, ContainerAction::Start, "web");
        assert!(start.contains("docker start -- 'web'"));
        let stop = action_script(true, ContainerAction::Stop, "web");
        assert!(stop.contains("sudo -n docker stop -- 'web'"));
        assert!(
            action_script(false, ContainerAction::Restart, "web")
                .contains("docker restart -- 'web'")
        );
        assert_eq!(parse_action("web\n"), Ok(()));
        assert_eq!(
            parse_action("#error\nError: No such container: web\n").unwrap_err(),
            Bad::Docker("Error: No such container: web".into())
        );
        assert_eq!(parse_action("#error\n").unwrap_err(), Bad::Invalid);
        let project = ComposeRef {
            name: "shop".into(),
            dir: "/srv/shop".into(),
            files: vec!["/srv/shop/compose.yaml".into()],
            env_files: vec!["/srv/shop/.env".into()],
        };
        let up = compose_action_script(false, ComposeAction::Up, &project);
        assert!(up.contains("compose '-p' 'shop' '--project-directory' '/srv/shop' '-f' '/srv/shop/compose.yaml' '--env-file' '/srv/shop/.env' up -d"));
        assert!(up.contains("cd -- '/srv/shop'"));
        let down = compose_action_script(true, ComposeAction::Down, &project);
        assert!(down.contains("sudo -n docker compose"));
        assert!(down.contains(" down"));
        assert!(
            compose_containers_script(false, ComposeAction::Start, "shop")
                .contains("docker start -- $ids")
        );
        let cmd = logs_command(true, "web", 500);
        assert!(cmd.contains("sudo -n docker logs --tail 500 -t -f -- web &"));
        assert!(cmd.contains("stop() { sudo -n kill $(kids $1) $1") && cmd.contains("stop $p; }"));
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
        assert_eq!(
            serde_json::to_value(TransferEvent::from(Update::Progress { done: 1, total: 3 }))
                .unwrap(),
            serde_json::json!({ "type": "progress", "done": 1, "total": 3 })
        );
        assert_eq!(
            serde_json::to_value(TransferEvent::Failed {
                error: None,
                reason: vec!["x".into()]
            })
            .unwrap(),
            serde_json::json!({ "type": "failed", "reason": ["x"] })
        );
        assert_eq!(
            serde_json::to_value(TransferEvent::UpToDate).unwrap(),
            serde_json::json!({ "type": "upToDate" })
        );
        let refused = serde_json::to_value(TransferEvent::from(Update::StopRefused)).unwrap();
        assert_eq!(refused["type"], "cancelRefused");
        assert_eq!(refused["hint"]["i18n"], "docker.transfer.cancelRefused");
        assert!(check_image("registry.example.com/team/app:v1").is_ok());
        assert_eq!(
            check_image("app;id").unwrap_err().code,
            error::DOCKER_IMAGE_INVALID.0
        );
    }
}
