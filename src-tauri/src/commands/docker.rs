use tauri::State;
use tauri::ipc::Channel;

use crate::app::AppState;
use crate::core::docker_run::{Input, Plan, RunEvent};
use crate::error::ApiResult;
use crate::service::docker::{
    ComposeAction, ComposeInput, ComposePlan, Container, ContainerAction, DockerStatus, Image,
    ImageTags, LogEvent, LogSink, RecreateSink, TransferEvent, TransferSink,
};

type S<'a> = State<'a, AppState>;

/// 在连接已建立的 SSH 连接上检测能不能用 Docker。
#[tauri::command]
pub async fn docker_detect(s: S<'_>, conn_id: String) -> ApiResult<DockerStatus> {
    s.docker.detect(&conn_id).await
}

/// 列出全部容器；stats 为 true 时带上 CPU 和内存占用。sudo 取检测结果。
#[tauri::command]
pub async fn docker_list(
    s: S<'_>,
    conn_id: String,
    sudo: bool,
    stats: bool,
) -> ApiResult<Vec<Container>> {
    s.docker.list(&conn_id, sudo, stats).await
}

/// 列出服务器上的全部镜像，以及各自被哪些容器使用。
#[tauri::command]
pub async fn docker_images(s: S<'_>, conn_id: String, sudo: bool) -> ApiResult<Vec<Image>> {
    s.docker.images(&conn_id, sudo).await
}

/// 启动、停止或重启容器。
#[tauri::command]
pub async fn docker_action(
    s: S<'_>,
    conn_id: String,
    container: String,
    sudo: bool,
    action: ContainerAction,
) -> ApiResult<()> {
    s.docker.action(&conn_id, &container, sudo, action).await
}

/// 对 compose 项目执行启动、停止、重启、up 或 down；container 是项目里的任意一个容器。
#[tauri::command]
pub async fn docker_compose_action(
    s: S<'_>,
    conn_id: String,
    container: String,
    sudo: bool,
    action: ComposeAction,
) -> ApiResult<()> {
    s.docker
        .compose_action(&conn_id, &container, sudo, action)
        .await
}

fn transfer_sink(on_event: Channel<TransferEvent>) -> TransferSink {
    Box::new(move |ev| {
        let _ = on_event.send(ev);
    })
}

/// 在后台拉取镜像，返回任务 ID；进度和结果推到 on_event。
#[tauri::command]
pub async fn docker_pull(
    s: S<'_>,
    conn_id: String,
    image: String,
    sudo: bool,
    on_event: Channel<TransferEvent>,
) -> ApiResult<String> {
    s.docker
        .pull(&conn_id, image.trim(), sudo, transfer_sink(on_event))
}

/// 在后台把 source 推送为 target，两者不同时先打上新名称；返回任务 ID，进度和结果推到 on_event。
#[tauri::command]
pub async fn docker_push(
    s: S<'_>,
    conn_id: String,
    source: String,
    source_id: String,
    target: String,
    sudo: bool,
    on_event: Channel<TransferEvent>,
) -> ApiResult<String> {
    s.docker.push(
        &conn_id,
        source.trim(),
        &source_id,
        target.trim(),
        sudo,
        transfer_sink(on_event),
    )
}

/// 服务器上用 docker login 登录过的仓库地址，Docker Hub 写作 docker.io。
#[tauri::command]
pub async fn docker_registry_logins(
    s: S<'_>,
    conn_id: String,
    sudo: bool,
) -> ApiResult<Vec<String>> {
    s.docker.logins(&conn_id, sudo).await
}

/// 取消拉取或推送；返回任务是否还在进行。
#[tauri::command]
pub async fn docker_transfer_cancel(s: S<'_>, id: String) -> ApiResult<bool> {
    Ok(s.docker.transfer_cancel(&id))
}

/// 显示容器最近 tail 行日志并跟随新输出，返回日志会话 ID；日志推到 on_event。
#[tauri::command]
pub async fn docker_logs_open(
    s: S<'_>,
    conn_id: String,
    container: String,
    tail: u32,
    sudo: bool,
    on_event: Channel<LogEvent>,
) -> ApiResult<String> {
    let sink: LogSink = Box::new(move |ev| {
        let _ = on_event.send(ev);
    });
    s.docker.logs_open(&conn_id, &container, tail, sudo, sink)
}

#[tauri::command]
pub async fn docker_logs_close(s: S<'_>, id: String) -> ApiResult<()> {
    s.docker.logs_close(&id);
    Ok(())
}

/// 读取容器配置，还原出更换镜像用的创建参数。
#[tauri::command]
pub async fn docker_recreate_plan(
    s: S<'_>,
    conn_id: String,
    container: String,
    sudo: bool,
) -> ApiResult<Plan> {
    s.docker.recreate_plan(&conn_id, &container, sudo).await
}

/// 在后台更换容器的镜像，返回任务 ID；步骤、进度和结果推到 on_event。
#[tauri::command]
pub async fn docker_recreate_run(
    s: S<'_>,
    conn_id: String,
    sudo: bool,
    input: Input,
    on_event: Channel<RunEvent>,
) -> ApiResult<String> {
    let sink: RecreateSink = Box::new(move |ev| {
        let _ = on_event.send(ev);
    });
    s.docker.recreate_run(&conn_id, sudo, input, sink).await
}

/// 读取 compose 项目的配置文件，找到各服务的 image 那一行；container 是项目的任意一个容器。
#[tauri::command]
pub async fn docker_compose_plan(
    s: S<'_>,
    conn_id: String,
    container: String,
    sudo: bool,
) -> ApiResult<ComposePlan> {
    s.docker.compose_plan(&conn_id, &container, sudo).await
}

/// 在后台修改 compose 配置文件里的镜像并重建服务，返回任务 ID；步骤、进度和结果推到 on_event。
#[tauri::command]
pub async fn docker_compose_run(
    s: S<'_>,
    conn_id: String,
    sudo: bool,
    input: ComposeInput,
    on_event: Channel<RunEvent>,
) -> ApiResult<String> {
    let sink: RecreateSink = Box::new(move |ev| {
        let _ = on_event.send(ev);
    });
    s.docker.compose_run(&conn_id, sudo, input, sink).await
}

/// 列出镜像的可用版本：服务器上已有的和镜像仓库里的；image 是不带版本号的镜像路径。
#[tauri::command]
pub async fn docker_image_tags(
    s: S<'_>,
    conn_id: String,
    image: String,
    sudo: bool,
) -> ApiResult<ImageTags> {
    s.docker.image_tags(&conn_id, &image, sudo).await
}

/// 容器的镜像在仓库里有没有更新：image 的版本号现在指向的摘要和镜像 image_id 不同。
#[tauri::command]
pub async fn docker_image_update(
    s: S<'_>,
    conn_id: String,
    image: String,
    image_id: String,
    sudo: bool,
) -> ApiResult<bool> {
    s.docker
        .image_update(&conn_id, &image, &image_id, sudo)
        .await
}

/// 取消更换，只在拉取新镜像时有效；返回是否已取消。
#[tauri::command]
pub async fn docker_recreate_cancel(s: S<'_>, id: String) -> ApiResult<bool> {
    Ok(s.docker.recreate_cancel(&id))
}
