//! SFTP 文件管理：每个面板在连接池的 SSH 连接上开一个 sftp channel；传输任务按面板排队，一次执行一个。

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use russh_sftp::client::SftpSession;
use russh_sftp::client::error::Error as SftpError;
use russh_sftp::client::fs::File as RemoteFile;
use russh_sftp::protocol::{FileAttributes, FileType, OpenFlags};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{OnceCell, Semaphore, SemaphorePermit, mpsc, oneshot};
use tokio::task::{JoinError, JoinSet};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use tracing::{debug, info, warn};

use super::conn::ConnService;
use super::pool::{Client, ClientPool};
use super::sftp_log::{FileLogSink, Follower};
use crate::core::ssh::archive::{ArchiveError, Format, Job as ArchiveJob, Tools};
use crate::core::ssh::du::DuEnd;
use crate::core::ssh::sftp::{SudoError, describe, is_not_found};
use crate::core::ssh::{SshClient, SshError};
use crate::error::{self, ApiError, ApiResult};
use crate::i18n::Msg;
use crate::model::{AuthType, SshParams};
use crate::util::new_id;

const BUF_SIZE: usize = 256 * 1024;
/// 传输进度最多每隔这么久推送一次。
pub const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);
/// 关闭面板时等服务器确认关闭 sftp channel 的最长时间。
const CLOSE_TIMEOUT: Duration = Duration::from_secs(1);
/// 预览最多读取文件开头的这么多字节。
pub const PREVIEW_LIMIT: usize = 1024 * 1024;
/// 同时在途的目录读取、文件信息查询和删除请求数。高延迟链路上逐个等回复太慢。
const META_CONCURRENCY: usize = 16;
/// 一个传输任务里同时传的文件数；大量小文件时时间主要花在 open、close 的往返上。
const FILE_CONCURRENCY: usize = 4;
/// 在途数据按这么大一份计数。
const FLIGHT_UNIT: u64 = 64 * 1024;
/// 一个传输任务里几个文件合计最多同时在途 2MB。在途数据太多时，慢速链路上排在后面的请求等不到回复就超时了。
/// SSH channel 的窗口也是 2MB，再多也不会更快。
const FLIGHT_LIMIT: u32 = 32;
/// 单个文件最多同时在途多少份，和 core/ssh/sftp.rs 里打开会话时的并发设置对应：写 16 × 64KB，读 8 × 256KB。
const UPLOAD_FLIGHT: u32 = 16;
const DOWNLOAD_FLIGHT: u32 = 32;
/// 传输中断后，等已发出的打开请求有结果、等删除没写完的文件，各自最多等这么久；连接没有响应时不会一直卡住。
const CLEANUP_TIMEOUT: Duration = Duration::from_secs(30);
/// 保存失败后恢复原来内容的最长时间。
const RESTORE_TIMEOUT: Duration = Duration::from_secs(10);
const BOM: &[u8] = "\u{feff}".as_bytes();

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum FileKind {
    Dir,
    File,
    Symlink,
    Other,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FileEntry {
    pub name: String,
    pub path: String,
    pub kind: FileKind,
    /// 符号链接指向的是目录。
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub link_dir: bool,
    pub size: u64,
    /// 修改时间，Unix 秒。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mtime: Option<u32>,
    /// 如 drwxr-xr-x；服务器没给权限时为空。
    pub perm: String,
}

impl FileEntry {
    fn is_dir_like(&self) -> bool {
        self.kind == FileKind::Dir || self.link_dir
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Listing {
    /// 规范化后的绝对路径。
    pub path: String,
    /// 目录在前，再按名称排序。
    pub entries: Vec<FileEntry>,
}

/// 文本文件的预览内容。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Preview {
    pub text: String,
    /// 文件大小。
    pub size: u64,
    /// 文件超过 PREVIEW_LIMIT，text 只是开头部分。
    pub truncated: bool,
    /// 不是 UTF-8，text 里有替换字符，不能修改后存回去。
    pub lossy: bool,
    /// 文件开头有 UTF-8 BOM；text 里不带，保存时由前端加回去。
    pub bom: bool,
    /// 修改时间，Unix 秒；保存时用它和 size 判断文件在打开后有没有被改过。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mtime: Option<u32>,
}

/// 保存后文件的大小和修改时间，下次保存时用来比较。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Saved {
    pub size: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mtime: Option<u32>,
}

/// 每次保存都核对完整原文；只有保存中断后才允许识别自己写了一半的内容。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveRetry {
    /// 打开时或上次保存成功时的内容。
    pub base: String,
    /// 之后保存中断过的内容。
    pub tried: Vec<String>,
}

/// 目录的总大小。符号链接不跟随，不计入。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DirSize {
    /// 其中全部文件的大小之和。
    pub bytes: u64,
    /// 文件数；用 du 统计时不知道。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub files: Option<u64>,
    /// 有子目录读取失败（通常是没有权限），实际大小可能更大。
    pub partial: bool,
}

/// 自动统计出的一个子目录的大小。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SizedDir {
    pub path: String,
    pub size: DirSize,
}

/// 自动统计子目录大小的结束原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum AutoSizeEnd {
    Done,
    /// 超时，没统计完的子目录没有结果。
    TimedOut,
    Cancelled,
    /// 服务器上没有可用的 GNU du，或者用 sudo 打开时 sudo 需要密码。
    Unsupported,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Opened {
    pub id: String,
    /// 编辑器断线重连时核对目标，防止同一连接的地址或登录身份已经改变。
    pub target: String,
    /// 初始目录：连接设置了登录后初始目录时用它，否则是用户主目录。
    pub path: String,
    /// 是否用 sudo 以 root 身份打开。
    pub sudo: bool,
}

/// 打开面板时的选项。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct OpenOptions {
    pub expected_target: Option<String>,
    /// 是否用 sudo 以 root 身份打开；为 None 时按设置。
    pub sudo: Option<bool>,
    /// 用户输入的 sudo 密码，只用于这一次打开。
    pub sudo_password: Option<String>,
}

/// 任务类型；压缩和解压在服务器上执行，不进传输队列，但和传输任务一样显示和取消。
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
    Upload,
    Download,
    Compress,
    Extract,
}

/// 已加入队列的传输任务。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Transfer {
    pub id: String,
    pub direction: Direction,
    pub name: String,
    pub src: String,
    pub dst: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum SftpEvent {
    /// 下载时实际使用的防重名路径。
    Destination {
        id: String,
        dst: String,
    },
    /// 任务开始执行，total 为总字节数（目录为其中全部文件之和）。
    Started {
        id: String,
        total: u64,
    },
    Progress {
        id: String,
        done: u64,
        total: u64,
    },
    Done {
        id: String,
    },
    Failed {
        id: String,
        error: Msg,
    },
    Cancelled {
        id: String,
    },
    /// SSH 连接断开，面板已不可用；一定是最后一条。用户主动关闭面板时不发。
    Closed {
        error: Msg,
    },
}

/// 面板事件的去处，commands 层把它接到 tauri::ipc::Channel。
pub type SftpSink = Box<dyn Fn(SftpEvent) + Send + Sync>;

/// 面板关闭后不再推送任何事件。
struct Sink {
    f: SftpSink,
    finished: AtomicBool,
}

impl Sink {
    fn send(&self, ev: SftpEvent) {
        if !self.finished.load(Ordering::SeqCst) {
            (self.f)(ev);
        }
    }

    fn finish(&self, last: Option<SftpEvent>) {
        if !self.finished.swap(true, Ordering::SeqCst)
            && let Some(ev) = last
        {
            (self.f)(ev);
        }
    }
}

struct Job {
    id: String,
    direction: Direction,
    src: String,
    dst: String,
    replace: Replace,
    cancel: CancellationToken,
}

enum Replace {
    Never,
    Upload,
    Download(LocalVersion),
}

/// 确认覆盖只对这次选中的普通文件有效。入队后本地文件发生变化时改为保留两份。
pub struct DownloadConflict {
    panel: String,
    src: String,
    dst: PathBuf,
    version: LocalVersion,
}

impl DownloadConflict {
    pub fn path(&self) -> &Path {
        &self.dst
    }
}

#[derive(PartialEq, Eq)]
struct LocalVersion {
    size: u64,
    modified: std::time::SystemTime,
}

async fn local_version(path: &Path) -> Option<LocalVersion> {
    let m = tokio::fs::symlink_metadata(path).await.ok()?;
    if !m.is_file() {
        return None;
    }
    Some(LocalVersion {
        size: m.len(),
        modified: m.modified().ok()?,
    })
}

/// 断线时不能立即删除的临时文件，下次用同一身份连接同一目标时再清理。
type PendingCleanup = Arc<Mutex<HashMap<String, Vec<String>>>>;

struct Panel {
    conn_name: String,
    target: String,
    cleanup: PendingCleanup,
    client: Arc<Client>,
    sftp: Arc<SftpSession>,
    /// 是否用 sudo 以 root 身份打开；用 du 统计、压缩和解压时也要用 sudo。
    sudo: bool,
    /// 打开时 sudo 用的密码，压缩和解压时再用；免密 sudo 时为 None。只放在内存里。
    sudo_password: Option<String>,
    /// 服务器能否用 du 统计，第一次用到时检查。
    du: OnceCell<bool>,
    /// 服务器上能用的压缩格式，第一次用到时检查，打开压缩、解压弹窗时重新检查。
    archive: tokio::sync::Mutex<Option<Tools>>,
    sink: Arc<Sink>,
    jobs: mpsc::UnboundedSender<Job>,
    /// 排队中和执行中的任务。
    tasks: Mutex<HashMap<String, CancellationToken>>,
    /// 取消正在进行的目录大小计算，取消或面板关闭时取消，取消后换成新的。
    sizing: Mutex<CancellationToken>,
    closed: CancellationToken,
}

pub struct SftpService {
    conns: Arc<ConnService>,
    pool: Arc<ClientPool>,
    panels: Mutex<HashMap<String, Arc<Panel>>>,
    cleanup: PendingCleanup,
    /// 正在跟随的文件日志。
    logs: Mutex<HashMap<String, CancellationToken>>,
}

impl SftpService {
    pub fn new(conns: Arc<ConnService>, pool: Arc<ClientPool>) -> Arc<Self> {
        Arc::new(SftpService {
            conns,
            pool,
            panels: Mutex::default(),
            cleanup: Default::default(),
            logs: Mutex::default(),
        })
    }

    /// 打开 SFTP 面板；传输进度和断开通知从 sink 推出。
    /// sudo 为 None 时按连接的设置，连接没有单独设置时按 global_sudo（设置里的 SFTP 设置）。
    pub async fn open(
        self: &Arc<Self>,
        conn_id: &str,
        opts: OpenOptions,
        global_sudo: bool,
        sink: SftpSink,
    ) -> ApiResult<Opened> {
        let conn = self.conns.resolve(conn_id)?;
        let p = conn.ssh_params().map_err(|m| error::CONN_INVALID.msg(m))?;
        let sudo = opts
            .sudo
            .unwrap_or_else(|| p.sftp_sudo.enabled(global_sudo));
        let target =
            serde_json::to_string(&(conn_id, &p.host, p.port, &p.user, &p.jump_id, p.proxy, sudo))
                .expect("连接目标只包含字符串和数字、布尔值");
        if opts
            .expected_target
            .is_some_and(|expected| expected != target)
        {
            return Err(error::SFTP_OPEN_FAILED.msg(msg!(
                "err.sftp.targetChanged",
                "连接目标或登录身份已变更，无法重新连接原文件"
            )));
        }

        // 复用的连接可能刚断开、还没被发现，这时重新连接再试一次。
        let mut retry = true;
        let (client, sftp, sudo_password) = loop {
            let (client, reused) = self.pool.acquire(&conn, p).await?;
            let r = if sudo {
                open_sudo(&client.ssh, p, opts.sudo_password.as_deref()).await
            } else {
                client
                    .ssh
                    .open_sftp()
                    .await
                    .map(|s| (s, None))
                    .map_err(|e| error::SFTP_OPEN_FAILED.msg(e.msg()))
            };
            match r {
                Ok((s, pw)) => break (client, s, pw),
                Err(e) => {
                    self.pool.release(&client);
                    if reused && retry && !client.alive() {
                        retry = false;
                        continue;
                    }
                    if e.code == error::SFTP_OPEN_FAILED.0 {
                        warn!(conn = %conn.name, sudo, err = %e.msg.text(), "打开 SFTP 失败");
                    }
                    return Err(e);
                }
            }
        };
        let sftp = Arc::new(sftp);
        let pending = self
            .cleanup
            .lock()
            .unwrap()
            .remove(&target)
            .unwrap_or_default();
        for path in pending {
            remove_temp(&sftp, &self.cleanup, &target, path).await;
        }
        let path = start_dir(&sftp, &p.init_dir).await;

        let id = new_id();
        let (jobs, rx) = mpsc::unbounded_channel();
        let panel = Arc::new(Panel {
            conn_name: conn.name.clone(),
            target: target.clone(),
            cleanup: self.cleanup.clone(),
            client,
            sftp,
            sudo,
            sudo_password,
            du: OnceCell::new(),
            archive: Default::default(),
            sink: Arc::new(Sink {
                f: sink,
                finished: AtomicBool::new(false),
            }),
            jobs,
            tasks: Mutex::default(),
            sizing: Mutex::default(),
            closed: CancellationToken::new(),
        });
        self.panels
            .lock()
            .unwrap()
            .insert(id.clone(), panel.clone());
        info!(conn = %conn.name, panel = %id, path = %path, sudo, "SFTP 已打开");

        tokio::spawn(worker(panel.clone(), rx, self.pool.clone()));
        let (svc, pid) = (self.clone(), id.clone());
        tokio::spawn(async move {
            tokio::select! {
                _ = panel.closed.cancelled() => {}
                _ = panel.client.dead.cancelled() => {
                    if svc.take(&pid).is_some() {
                        let error = panel.client.reason().unwrap_or_else(|| msg!("err.ssh.connectionLost", "连接断开"));
                        warn!(conn = %panel.conn_name, panel = %pid, err = %error.text(), "SFTP 连接断开");
                        panel.sink.finish(Some(SftpEvent::Closed { error }));
                    }
                }
            }
        });
        Ok(Opened {
            id,
            path,
            sudo,
            target,
        })
    }

    fn panel(&self, id: &str) -> ApiResult<Arc<Panel>> {
        self.panels
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .ok_or_else(|| error::SFTP_NOT_FOUND.err())
    }

    /// 从列表移除并停止全部任务；SSH 连接在传输任务收尾后由 worker 释放。
    fn take(&self, id: &str) -> Option<Arc<Panel>> {
        let p = self.panels.lock().unwrap().remove(id)?;
        p.closed.cancel();
        p.sizing.lock().unwrap().cancel();
        for t in p.tasks.lock().unwrap().values() {
            t.cancel();
        }
        Some(p)
    }

    /// 列出目录；path 可以是相对路径或带 ..，返回规范化后的路径。
    pub async fn list(&self, id: &str, path: &str) -> ApiResult<Listing> {
        let p = self.panel(id)?;
        let path = p
            .sftp
            .canonicalize(path)
            .await
            .map_err(|e| failed(path, &e))?;
        let mut entries: Vec<FileEntry> = p
            .sftp
            .read_dir(path.as_str())
            .await
            .map_err(|e| failed(&path, &e))?
            .map(|e| {
                let meta = e.metadata();
                FileEntry {
                    name: e.file_name(),
                    path: e.path(),
                    kind: kind_of(&meta),
                    link_dir: false,
                    size: meta.len(),
                    mtime: meta.mtime,
                    perm: perm_string(&meta),
                }
            })
            .collect();
        // /usr/bin 这类目录里有大量符号链接，逐个查询它是否指向目录太慢。
        let links: Vec<_> = entries
            .iter()
            .enumerate()
            .filter(|(_, e)| e.kind == FileKind::Symlink)
            .map(|(i, e)| {
                let (sftp, full) = (p.sftp.clone(), e.path.clone());
                async move {
                    (
                        i,
                        sftp.metadata(full)
                            .await
                            .is_ok_and(|m| m.file_type().is_dir()),
                    )
                }
            })
            .collect();
        for (i, dir) in concurrent(links, META_CONCURRENCY).await {
            entries[i].link_dir = dir;
        }
        entries.sort_by_cached_key(|e| (!e.is_dir_like(), e.name.to_lowercase()));
        Ok(Listing { path, entries })
    }

    pub async fn mkdir(&self, id: &str, path: &str) -> ApiResult<()> {
        let p = self.panel(id)?;
        p.sftp
            .create_dir(path)
            .await
            .map_err(|e| failed(path, &e))?;
        info!(conn = %p.conn_name, path, "已新建目录");
        Ok(())
    }

    pub async fn rename(&self, id: &str, from: &str, to: &str) -> ApiResult<()> {
        let p = self.panel(id)?;
        p.sftp
            .rename(from, to)
            .await
            .map_err(|e| failed(from, &e))?;
        info!(conn = %p.conn_name, from, to, "已重命名");
        Ok(())
    }

    /// 删除文件或目录，目录连同其中的内容一起删除。
    pub async fn remove(&self, id: &str, paths: &[String]) -> ApiResult<()> {
        let p = self.panel(id)?;
        for path in paths {
            remove_tree(p.sftp.clone(), path.clone(), p.closed.clone())
                .await
                .map_err(|e| match e {
                    Some((at, e)) => failed(&at, &e),
                    None => error::SFTP_NOT_FOUND.err(),
                })?;
            info!(conn = %p.conn_name, path = %path, "已删除");
        }
        Ok(())
    }

    /// 读取文本文件用于预览，最多读开头 PREVIEW_LIMIT 字节；二进制文件返回错误。
    pub async fn preview(&self, id: &str, path: &str) -> ApiResult<Preview> {
        let p = self.panel(id)?;
        let head = read_head(&p.sftp, path).await?;
        let lossy = !is_utf8(&head.buf, head.truncated);
        let bom = head.buf.starts_with(BOM);
        let text = decode_text(head.buf, head.truncated).ok_or_else(|| not_text(path))?;
        Ok(Preview {
            text,
            size: head.size,
            truncated: head.truncated,
            lossy,
            bom,
            mtime: head.mtime,
        })
    }

    /// 用 text 覆盖远程文件，权限和属主不变。核对原文、大小和修改时间，文件在打开之后被改过、
    /// 超过 PREVIEW_LIMIT 或不是 UTF-8 文本时拒绝，远程内容不变。
    /// 写到一半失败时返回 SFTP_SAVE_INTERRUPTED，再次保存时带上 retry，不会把自己写了一半的内容当成别人的修改。
    pub async fn save(
        &self,
        id: &str,
        path: &str,
        text: &str,
        size: u64,
        mtime: Option<u32>,
        retry: &SaveRetry,
    ) -> ApiResult<Saved> {
        let p = self.panel(id)?;
        let head = read_head(&p.sftp, path).await?;
        if head.truncated {
            return Err(error::SFTP_FAILED.msg(on_path(
                path,
                msg!("err.sftp.tooLargeToEdit", "文件太大，不能在这里修改"),
            )));
        }
        if !own_partial(&head.buf, retry) {
            if head.buf.contains(&0) {
                return Err(not_text(path));
            }
            if !is_utf8(&head.buf, false) {
                return Err(error::SFTP_FAILED.msg(on_path(
                    path,
                    msg!("err.sftp.notUtf8", "不是 UTF-8 编码的文件，不能在这里修改"),
                )));
            }
            if head.size != size || head.mtime != mtime || head.buf != retry.base.as_bytes() {
                return Err(error::SFTP_FILE_CHANGED.msg(on_path(
                    path,
                    msg!("err.sftp.changed", "文件已经变了，请重新打开"),
                )));
            }
        }
        let shrink = (text.len() as u64) < head.size;
        // 打开时不清空，打开失败时远程内容没有动过。
        let target = Overwrite::open(&p.sftp, path, shrink)
            .await
            .map_err(|e| failed(path, &e))?;
        if let Err(e) = target.write(&p.sftp, path, text.as_bytes()).await {
            let old = retry.base.as_bytes();
            let restored = tokio::time::timeout(RESTORE_TIMEOUT, async {
                let target = Overwrite::open(&p.sftp, path, true).await?;
                target.write(&p.sftp, path, old).await
            })
            .await
            .is_ok_and(|r| r.is_ok());
            warn!(conn = %p.conn_name, path, err = %e, restored, "保存修改失败");
            return Err(error::SFTP_SAVE_INTERRUPTED.cause(e));
        }
        let mtime = p.sftp.metadata(path).await.ok().and_then(|m| m.mtime);
        info!(conn = %p.conn_name, path, bytes = text.len(), "已保存修改");
        Ok(Saved {
            size: text.len() as u64,
            mtime,
        })
    }

    /// 计算目录大小；被 cancel_dir_size 取消或面板关闭时返回 None。
    pub async fn dir_size(&self, id: &str, path: &str) -> ApiResult<Option<DirSize>> {
        let p = self.panel(id)?;
        let cancel = p.sizing.lock().unwrap().clone();
        tokio::select! {
            r = dir_size(p.sftp.clone(), path) => r.map(Some).map_err(|m| error::SFTP_FAILED.msg(m)),
            _ = cancel.cancelled() => Ok(None),
        }
    }

    /// 服务器能否用 du 自动统计子目录大小；每个面板只检查一次。
    pub async fn du_supported(&self, id: &str) -> ApiResult<bool> {
        let p = self.panel(id)?;
        Ok(*p
            .du
            .get_or_init(|| async {
                let ok = p.client.ssh.du_supported(p.sudo).await;
                info!(conn = %p.conn_name, sudo = p.sudo, ok, "检查能否用 du 统计目录大小");
                ok
            })
            .await)
    }

    /// 用 du 统计 dir 下各子目录的大小，每统计完一个交给 sink。被 cancel_dir_size 取消或面板关闭时停止。
    pub async fn auto_sizes(
        &self,
        id: &str,
        dir: &str,
        sink: impl Fn(SizedDir),
    ) -> ApiResult<AutoSizeEnd> {
        if !self.du_supported(id).await? {
            return Ok(AutoSizeEnd::Unsupported);
        }
        let p = self.panel(id)?;
        let cancel = p.sizing.lock().unwrap().clone();
        let end = p
            .client
            .ssh
            .du_children(dir, p.sudo, &cancel, |e| {
                sink(SizedDir {
                    path: join_remote(dir, &e.name),
                    size: DirSize {
                        bytes: e.bytes,
                        files: None,
                        partial: e.partial,
                    },
                })
            })
            .await
            .map_err(|e| error::SFTP_FAILED.msg(on_path(dir, e.msg())))?;
        Ok(match end {
            DuEnd::Done => AutoSizeEnd::Done,
            DuEnd::TimedOut => AutoSizeEnd::TimedOut,
            DuEnd::Cancelled => AutoSizeEnd::Cancelled,
        })
    }

    /// 取消这个面板上正在进行的全部目录大小计算，包括自动统计。
    pub fn cancel_dir_size(&self, id: &str) -> ApiResult<()> {
        let p = self.panel(id)?;
        std::mem::take(&mut *p.sizing.lock().unwrap()).cancel();
        Ok(())
    }

    /// 未确认覆盖时，即使排队期间才出现的同名文件也不能替换。
    pub fn upload(
        &self,
        id: &str,
        local_paths: &[String],
        remote_dir: &str,
    ) -> ApiResult<Vec<Transfer>> {
        self.upload_confirmed(id, local_paths, remote_dir, &[])
    }

    /// 仅授权本批次中用户确认过的来源下标，目录合并时包含其中的同名文件。
    pub fn upload_confirmed(
        &self,
        id: &str,
        local_paths: &[String],
        remote_dir: &str,
        overwrite: &[usize],
    ) -> ApiResult<Vec<Transfer>> {
        let p = self.panel(id)?;
        let remote_dir = normalize_remote(remote_dir).ok_or_else(|| error::PARAM_INVALID.err())?;
        let overwrite: HashSet<_> = overwrite.iter().copied().collect();
        let list = local_paths
            .iter()
            .enumerate()
            .map(|(i, src)| {
                let name = Path::new(src)
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .ok_or_else(|| error::PARAM_INVALID.err())?;
                let dst = join_remote(&remote_dir, &name);
                Ok((name, src.clone(), dst, overwrite.contains(&i)))
            })
            .collect::<ApiResult<Vec<_>>>()?;
        Ok(list
            .into_iter()
            .map(|(name, src, dst, replace)| {
                let replace = if replace {
                    Replace::Upload
                } else {
                    Replace::Never
                };
                enqueue(&p, Direction::Upload, name, src, dst, replace)
            })
            .collect())
    }

    /// 只允许单文件下载明确覆盖一个本地普通文件。批量、目录和链接冲突始终避让。
    pub async fn download_conflict(
        &self,
        id: &str,
        src: &str,
        local_dir: &str,
    ) -> ApiResult<Option<DownloadConflict>> {
        let p = self.panel(id)?;
        let dst = Path::new(local_dir).join(local_name(remote_name(src)));
        let Some(version) = local_version(&dst).await else {
            return Ok(None);
        };
        let meta = p
            .sftp
            .symlink_metadata(src)
            .await
            .map_err(|e| failed(src, &e))?;
        Ok(meta.file_type().is_file().then(|| DownloadConflict {
            panel: id.to_owned(),
            src: src.to_owned(),
            dst,
            version,
        }))
    }

    pub fn download_replacing(&self, conflict: DownloadConflict) -> ApiResult<Transfer> {
        let p = self.panel(&conflict.panel)?;
        Ok(enqueue(
            &p,
            Direction::Download,
            local_name(remote_name(&conflict.src)),
            conflict.src,
            conflict.dst.display().to_string(),
            Replace::Download(conflict.version),
        ))
    }

    /// 把远程文件或目录下载到本地目录 local_dir，执行时自动避开已有的同名项。
    pub fn download(
        &self,
        id: &str,
        remote_paths: &[String],
        local_dir: &str,
    ) -> ApiResult<Vec<Transfer>> {
        let p = self.panel(id)?;
        let list = remote_paths
            .iter()
            .map(|src| {
                let name = local_name(remote_name(src));
                let dst = Path::new(local_dir).join(&name).display().to_string();
                enqueue(
                    &p,
                    Direction::Download,
                    name,
                    src.clone(),
                    dst,
                    Replace::Never,
                )
            })
            .collect();
        Ok(list)
    }

    /// 服务器上能用哪些格式压缩和解压。结果按面板记住，refresh 为 true 时重新检查（如刚装了 zip）。
    pub async fn archive_tools(&self, id: &str, refresh: bool) -> ApiResult<Tools> {
        let p = self.panel(id)?;
        let mut cached = p.archive.lock().await;
        if let Some(t) = cached.as_ref().filter(|_| !refresh) {
            return Ok(t.clone());
        }
        let t = p.client.ssh.archive_tools().await;
        info!(conn = %p.conn_name, compress = ?t.compress, extract = ?t.extract, installer = ?t.installer, "检查服务器上能用的压缩格式");
        *cached = Some(t.clone());
        Ok(t)
    }

    /// 把同一目录下的 paths 压缩成 dest 目录下的 name 加上格式的扩展名，dest 不存在时创建。
    /// dest 不能在要压缩的目录里，同名文件已存在时拒绝。压缩在后台执行，结果像传输任务一样推送。
    pub async fn compress(
        &self,
        id: &str,
        paths: &[String],
        dest: &str,
        name: &str,
        format: Format,
    ) -> ApiResult<Transfer> {
        let p = self.panel(id)?;
        let dest = normalize_remote(dest).ok_or_else(|| error::PARAM_INVALID.err())?;
        let paths: Vec<String> = paths
            .iter()
            .map(|x| normalize_remote(x).filter(|x| x != "/"))
            .collect::<Option<_>>()
            .ok_or_else(|| error::PARAM_INVALID.err())?;
        let Some(dir) = paths.first().map(|x| parent_remote(x).to_string()) else {
            return Err(error::PARAM_INVALID.err());
        };
        if !valid_name(name) || paths.iter().any(|x| parent_remote(x) != dir) {
            return Err(error::PARAM_INVALID.err());
        }
        if !self.archive_tools(id, false).await?.can(format, false) {
            return Err(archive_unsupported());
        }
        let real_dest = p
            .sftp
            .canonicalize(dest.as_str())
            .await
            .unwrap_or_else(|_| dest.clone());
        for path in &paths {
            let real = p
                .sftp
                .canonicalize(path.as_str())
                .await
                .unwrap_or_else(|_| path.clone());
            if is_within(&dest, path) || is_within(&real_dest, &real) {
                return Err(error::SFTP_FAILED
                    .msg(msg!("err.archive.destInside", "不能放在要压缩的文件夹里")));
            }
        }
        let file = format!("{name}.{}", format.ext());
        let out = join_remote(&dest, &file);
        if p.sftp.symlink_metadata(out.as_str()).await.is_ok() {
            return Err(error::SFTP_FAILED.msg(archive_exists(&file)));
        }
        let src = match paths.as_slice() {
            [one] => one.clone(),
            _ => dir.clone(),
        };
        let job = ArchiveJob::Compress {
            names: paths.iter().map(|x| remote_name(x).to_string()).collect(),
            dir,
            format,
            dest,
            file: file.clone(),
        };
        Ok(spawn_archive(&p, Direction::Compress, file, src, out, job))
    }

    /// 把压缩包 path 解压到 dest，dest 不存在时创建，同名文件覆盖。解压在后台执行，结果像传输任务一样推送。
    pub async fn extract(&self, id: &str, path: &str, dest: &str) -> ApiResult<Transfer> {
        let p = self.panel(id)?;
        let dest = normalize_remote(dest).ok_or_else(|| error::PARAM_INVALID.err())?;
        let name = remote_name(path).to_string();
        let (format, stem) = Format::detect(&name).ok_or_else(|| {
            error::SFTP_FAILED.msg(on_path(
                path,
                msg!("err.archive.notArchive", "不是支持的压缩包"),
            ))
        })?;
        if !self.archive_tools(id, false).await?.can(format, true) {
            return Err(archive_unsupported());
        }
        let job = ArchiveJob::Extract {
            archive: path.to_string(),
            format,
            dest: dest.clone(),
            file: stem.to_string(),
        };
        Ok(spawn_archive(
            &p,
            Direction::Extract,
            name,
            path.to_string(),
            dest,
            job,
        ))
    }

    /// 取消排队中或执行中的任务；任务已结束时什么也不做。
    pub fn cancel(&self, id: &str, task_id: &str) -> ApiResult<()> {
        let p = self.panel(id)?;
        if let Some(t) = p.tasks.lock().unwrap().get(task_id) {
            t.cancel();
        }
        Ok(())
    }

    /// 关闭面板，取消它的全部传输任务；不再推送任何事件。
    pub fn close(&self, id: &str) {
        if let Some(p) = self.take(id) {
            p.sink.finish(None);
            info!(conn = %p.conn_name, panel = %id, "SFTP 已关闭");
        }
    }

    /// 用面板的 SFTP 会话显示文件最近 tail 行并跟随新增的内容，返回日志 ID；日志推到 sink。
    /// 面板关闭或连接断开时推送 Failed 后停止。
    pub async fn log_open(
        self: &Arc<Self>,
        id: &str,
        path: &str,
        tail: u32,
        sink: FileLogSink,
    ) -> ApiResult<String> {
        let p = self.panel(id)?;
        let follower = Follower::open(p.sftp.clone(), path, tail, sink).await?;
        let lid = new_id();
        let cancel = CancellationToken::new();
        self.logs
            .lock()
            .unwrap()
            .insert(lid.clone(), cancel.clone());
        debug!(conn = %p.conn_name, path, log = %lid, "开始跟随文件日志");

        let (svc, log_id, path) = (self.clone(), lid.clone(), path.to_string());
        tokio::spawn(async move {
            follower.run(&cancel, &p.closed).await;
            svc.logs.lock().unwrap().remove(&log_id);
            debug!(conn = %p.conn_name, path, log = %log_id, "停止跟随文件日志");
        });
        Ok(lid)
    }

    /// 停止跟随文件日志；不再推送任何消息。
    pub fn log_close(&self, log_id: &str) {
        if let Some(c) = self.logs.lock().unwrap().remove(log_id) {
            c.cancel();
        }
    }

    /// 关闭全部面板和文件日志：程序退出、前端页面重新加载时调用，之后应再关闭连接池。
    pub fn close_all(&self) {
        for c in std::mem::take(&mut *self.logs.lock().unwrap()).values() {
            c.cancel();
        }
        let ids: Vec<String> = self.panels.lock().unwrap().keys().cloned().collect();
        for id in ids {
            self.close(&id);
        }
    }

    pub fn panel_count(&self) -> usize {
        self.panels.lock().unwrap().len()
    }
}

fn enqueue(
    p: &Panel,
    direction: Direction,
    name: String,
    src: String,
    dst: String,
    replace: Replace,
) -> Transfer {
    let id = new_id();
    let cancel = CancellationToken::new();
    p.tasks.lock().unwrap().insert(id.clone(), cancel.clone());
    let _ = p.jobs.send(Job {
        id: id.clone(),
        direction,
        src: src.clone(),
        dst: dst.clone(),
        replace,
        cancel,
    });
    Transfer {
        id,
        direction,
        name,
        src,
        dst,
    }
}

/// 在后台执行压缩或解压；和传输任务一样登记、可以取消，开始和结束时推送事件。
fn spawn_archive(
    p: &Arc<Panel>,
    direction: Direction,
    name: String,
    src: String,
    dst: String,
    job: ArchiveJob,
) -> Transfer {
    let id = new_id();
    let cancel = CancellationToken::new();
    p.tasks.lock().unwrap().insert(id.clone(), cancel.clone());
    let task = Transfer {
        id: id.clone(),
        direction,
        name,
        src,
        dst,
    };
    let (panel, t) = (p.clone(), task.clone());
    tokio::spawn(async move {
        panel.sink.send(SftpEvent::Started {
            id: id.clone(),
            total: 0,
        });
        let what = if direction == Direction::Compress {
            "压缩"
        } else {
            "解压"
        };
        let start = Instant::now();
        let sudo = panel.sudo.then_some(panel.sudo_password.as_deref());
        let ev = match panel.client.ssh.run_archive(&job, sudo, &cancel).await {
            Ok(()) => {
                let ms = start.elapsed().as_millis() as u64;
                info!(conn = %panel.conn_name, src = %t.src, dst = %t.dst, ms, "{what}完成");
                SftpEvent::Done { id: id.clone() }
            }
            Err(ArchiveError::Ssh(SshError::Cancelled)) => {
                info!(conn = %panel.conn_name, src = %t.src, "{what}已取消");
                SftpEvent::Cancelled { id: id.clone() }
            }
            Err(e) => {
                let error = on_path(&t.src, archive_failed(direction, &t.dst, e));
                warn!(conn = %panel.conn_name, src = %t.src, err = %error.text(), "{what}失败");
                SftpEvent::Failed {
                    id: id.clone(),
                    error,
                }
            }
        };
        panel.tasks.lock().unwrap().remove(&id);
        panel.sink.send(ev);
    });
    task
}

fn archive_failed(direction: Direction, dst: &str, e: ArchiveError) -> Msg {
    match e {
        ArchiveError::Exists => archive_exists(remote_name(dst)),
        ArchiveError::Failed(cause) => {
            let m = if direction == Direction::Compress {
                msg!("err.archive.compressFailed", "压缩失败")
            } else {
                msg!("err.archive.extractFailed", "解压失败")
            };
            if cause.is_empty() {
                m
            } else {
                m.with_cause(cause)
            }
        }
        ArchiveError::Ssh(e) => e.msg(),
    }
}

fn archive_exists(name: &str) -> Msg {
    msg!("err.archive.exists", "已有同名的 {name}", name)
}

fn archive_unsupported() -> ApiError {
    error::SFTP_FAILED.msg(msg!(
        "err.archive.unsupported",
        "服务器上缺少这种格式需要的命令"
    ))
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains('/')
}

/// 去掉绝对路径里的 .、.. 和多余的 /；不是绝对路径时为 None。
fn normalize_remote(path: &str) -> Option<String> {
    if !path.starts_with('/') {
        return None;
    }
    let mut parts: Vec<&str> = Vec::new();
    for s in path.split('/') {
        match s {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    Some(format!("/{}", parts.join("/")))
}

/// 规范化后的绝对路径所在的目录。
fn parent_remote(path: &str) -> &str {
    match path.rfind('/') {
        Some(0) | None => "/",
        Some(i) => &path[..i],
    }
}

/// path 就是 dir 或在 dir 里面；两者都是规范化后的绝对路径。
fn is_within(path: &str, dir: &str) -> bool {
    dir == "/" || path == dir || path.strip_prefix(dir).is_some_and(|r| r.starts_with('/'))
}

/// 用 sudo 打开 SFTP：先试免密 sudo，需要密码时用 password；没有提供时再试登录密码（Ubuntu 等系统上 sudo 密码通常就是登录密码）。
/// 同时返回用上的密码，免密 sudo 时为 None。
async fn open_sudo(
    ssh: &SshClient,
    p: &SshParams,
    password: Option<&str>,
) -> ApiResult<(SftpSession, Option<String>)> {
    let fail = |e: SudoError| match e {
        SudoError::PasswordRequired => error::SFTP_SUDO_PASSWORD_REQUIRED.err(),
        SudoError::WrongPassword => error::SFTP_SUDO_WRONG_PASSWORD.err(),
        SudoError::Ssh(e) => error::SFTP_OPEN_FAILED.msg(e.msg()),
    };
    match ssh.open_sftp_sudo(None).await {
        Err(SudoError::PasswordRequired) => {}
        r => return r.map(|s| (s, None)).map_err(fail),
    }
    if let Some(pw) = password {
        return ssh
            .open_sftp_sudo(Some(pw))
            .await
            .map(|s| (s, Some(pw.to_string())))
            .map_err(fail);
    }
    if p.auth == AuthType::Password && !p.password.is_empty() {
        match ssh.open_sftp_sudo(Some(&p.password)).await {
            Err(SudoError::WrongPassword) => {}
            r => return r.map(|s| (s, Some(p.password.clone()))).map_err(fail),
        }
    }
    Err(error::SFTP_SUDO_PASSWORD_REQUIRED.err())
}

fn failed(path: &str, e: &SftpError) -> ApiError {
    error::SFTP_FAILED.msg(on_path(path, describe(e)))
}

pub(super) fn on_path(path: &str, reason: Msg) -> Msg {
    msg!("err.sftp.onPath", "{path}：{reason}", path, reason)
}

fn not_text(path: &str) -> ApiError {
    error::SFTP_FAILED.msg(on_path(
        path,
        msg!("err.sftp.notText", "不是文本文件，无法预览"),
    ))
}

/// 普通文件开头最多 PREVIEW_LIMIT 字节的内容。
struct Head {
    buf: Vec<u8>,
    /// 文件超过 PREVIEW_LIMIT，buf 只是开头部分。
    truncated: bool,
    size: u64,
    mtime: Option<u32>,
}

async fn read_head(sftp: &SftpSession, path: &str) -> ApiResult<Head> {
    let meta = sftp.metadata(path).await.map_err(|e| failed(path, &e))?;
    if !meta.file_type().is_file() {
        return Err(error::SFTP_FAILED.msg(on_path(path, msg!("err.sftp.notFile", "不是普通文件"))));
    }
    let mut file = sftp.open(path).await.map_err(|e| failed(path, &e))?;
    let mut buf = Vec::new();
    let r = (&mut file)
        .take(PREVIEW_LIMIT as u64 + 1)
        .read_to_end(&mut buf)
        .await;
    let _ = file.close().await;
    r.map_err(|e| {
        error::SFTP_FAILED.msg(on_path(
            path,
            msg!("err.sftp.read", "读取失败").with_cause(e),
        ))
    })?;
    let truncated = buf.len() > PREVIEW_LIMIT || meta.len() > PREVIEW_LIMIT as u64;
    buf.truncate(PREVIEW_LIMIT);
    Ok(Head {
        // /proc 下的文件大小报告为 0，但能读出内容。
        size: meta.len().max(buf.len() as u64),
        buf,
        truncated,
        mtime: meta.mtime,
    })
}

/// 覆盖远程文件用的句柄。打开时不清空文件，写入中断时原来的内容不会全丢；也不换成新文件，权限和属主不变。
struct Overwrite {
    file: RemoteFile,
    /// 新内容更短时，写完后用它截掉多余的部分。写入的结果要关闭 file 才知道，所以另开一个。
    tail: Option<RemoteFile>,
}

impl Overwrite {
    async fn open(sftp: &SftpSession, path: &str, shrink: bool) -> Result<Self, SftpError> {
        let file = sftp.open_with_flags(path, OpenFlags::WRITE).await?;
        let tail = if shrink {
            Some(sftp.open_with_flags(path, OpenFlags::WRITE).await?)
        } else {
            None
        };
        Ok(Overwrite { file, tail })
    }

    async fn write(mut self, sftp: &SftpSession, path: &str, data: &[u8]) -> io::Result<()> {
        self.file.write_all(data).await?;
        self.file.shutdown().await?;
        let Some(tail) = self.tail else {
            return Ok(());
        };
        let len = data.len() as u64;
        // /proc 下的文件大小报告为 0，不用截。
        let fits = async || tail.metadata().await.is_ok_and(|m| m.len() <= len);
        if fits().await {
            return Ok(());
        }
        let size = FileAttributes {
            size: Some(len),
            ..Default::default()
        };
        let cut = tail.set_metadata(size).await.is_ok() && fits().await;
        drop(tail);
        if !cut {
            // 有的服务器不能修改文件大小，或者回复成功但没有改：只能清空后重写。
            debug!(path, "服务器不支持截短文件，清空后重写");
            let mut file = sftp.create(path).await?;
            file.write_all(data).await?;
            file.shutdown().await?;
        }
        Ok(())
    }
}

/// 远程文件现在的内容是不是我们上次保存中断留下的：写到一半时每个位置不是原来的内容就是要写的内容；
/// 清空后重写或变长时中断，是要写的内容的开头部分。
fn own_partial(cur: &[u8], r: &SaveRetry) -> bool {
    let base = r.base.as_bytes();
    let at = |t: &[u8], i: usize, b: &u8| t.get(i) == Some(b);
    r.tried.iter().any(|t| t.as_bytes().starts_with(cur))
        || (!r.tried.is_empty()
            && cur.len() >= base.len()
            && cur
                .iter()
                .enumerate()
                .all(|(i, b)| at(base, i, b) || r.tried.iter().any(|t| at(t.as_bytes(), i, b))))
}

/// 面板打开时进入的目录。
async fn start_dir(sftp: &SftpSession, init_dir: &str) -> String {
    let home = sftp
        .canonicalize(".")
        .await
        .unwrap_or_else(|_| "/".to_string());
    let want = match init_dir {
        "" | "~" => return home,
        d => d
            .strip_prefix("~/")
            .map(|rest| join_remote(&home, rest))
            .unwrap_or_else(|| d.to_string()),
    };
    match sftp.canonicalize(want).await {
        Ok(p)
            if sftp
                .metadata(p.as_str())
                .await
                .is_ok_and(|m| m.file_type().is_dir()) =>
        {
            p
        }
        _ => home,
    }
}

pub fn join_remote(dir: &str, name: &str) -> String {
    if dir.ends_with('/') {
        format!("{dir}{name}")
    } else {
        format!("{dir}/{name}")
    }
}

fn remote_name(path: &str) -> &str {
    path.trim_end_matches('/')
        .rsplit('/')
        .next()
        .filter(|n| !n.is_empty())
        .unwrap_or("_")
}

/// 远程文件名里本地文件系统不允许的字符换成下划线。
fn local_name(name: &str) -> String {
    let bad = |c: char| {
        c.is_control()
            || c == '/'
            || c == '\\'
            || (cfg!(windows) && matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*'))
    };
    let s: String = name.chars().map(|c| if bad(c) { '_' } else { c }).collect();
    let s = if cfg!(windows) {
        s.trim_end_matches([' ', '.']).to_string()
    } else {
        s
    };
    if s.is_empty() || s == "." || s == ".." {
        "_".to_string()
    } else {
        s
    }
}

/// 保留扩展名，避免不同来源转换为同一个本地名字。
fn numbered(path: &Path, index: usize) -> PathBuf {
    if index == 0 {
        return path.to_path_buf();
    }
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let mut name = format!("{stem} ({index})");
    if let Some(ext) = path.extension() {
        name.push('.');
        name.push_str(&ext.to_string_lossy());
    }
    path.with_file_name(name)
}

fn reserve_name(names: &mut HashSet<String>, name: &str) -> PathBuf {
    let clean = local_name(name);
    for i in 0.. {
        let candidate = numbered(Path::new(&clean), i);
        let name = candidate.to_string_lossy();
        let key = if cfg!(any(windows, target_os = "macos")) {
            name.to_lowercase()
        } else {
            name.into_owned()
        };
        if names.insert(key) {
            return candidate;
        }
    }
    unreachable!()
}

async fn available_path(path: &Path) -> Result<PathBuf, Msg> {
    for i in 0.. {
        let candidate = numbered(path, i);
        match tokio::fs::symlink_metadata(&candidate).await {
            Ok(_) => continue,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(candidate),
            Err(e) => return Err(local_err(&candidate, e)),
        }
    }
    unreachable!()
}

/// 是不是 UTF-8；truncated 为 true 时末尾被截断的半个字符不算错。
fn is_utf8(buf: &[u8], truncated: bool) -> bool {
    match std::str::from_utf8(buf) {
        Ok(_) => true,
        Err(e) => truncated && e.error_len().is_none(),
    }
}

/// 把文件内容按 UTF-8 解成文本，无法解码的字节显示为替换字符；含 NUL 字节时视为二进制文件，返回 None。
/// truncated 为 true 时去掉末尾被截断的半个字符。
fn decode_text(mut buf: Vec<u8>, truncated: bool) -> Option<String> {
    if buf.contains(&0) {
        return None;
    }
    if truncated
        && let Err(e) = std::str::from_utf8(&buf)
        && e.error_len().is_none()
    {
        buf.truncate(e.valid_up_to());
    }
    let s = match String::from_utf8(buf) {
        Ok(s) => s,
        Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
    };
    Some(match s.strip_prefix('\u{feff}') {
        Some(rest) => rest.to_string(),
        None => s,
    })
}

fn kind_of(m: &FileAttributes) -> FileKind {
    match m.file_type() {
        FileType::Dir => FileKind::Dir,
        FileType::File => FileKind::File,
        FileType::Symlink => FileKind::Symlink,
        FileType::Other => FileKind::Other,
    }
}

fn perm_string(m: &FileAttributes) -> String {
    let Some(mode) = m.permissions else {
        return String::new();
    };
    let t = match mode & 0o170000 {
        0o040000 => 'd',
        0o120000 => 'l',
        0o100000 => '-',
        0o020000 => 'c',
        0o060000 => 'b',
        0o010000 => 'p',
        0o140000 => 's',
        _ => '?',
    };
    let mut s = String::with_capacity(10);
    s.push(t);
    for shift in [6, 3, 0] {
        let b = (mode >> shift) & 7;
        s.push(if b & 4 != 0 { 'r' } else { '-' });
        s.push(if b & 2 != 0 { 'w' } else { '-' });
        s.push(if b & 1 != 0 { 'x' } else { '-' });
    }
    s
}

type Fut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

fn unwind<T>(r: Result<T, JoinError>) -> T {
    r.unwrap_or_else(|e| std::panic::resume_unwind(e.into_panic()))
}

/// 最多同时执行 limit 个，结果按完成顺序返回。
async fn concurrent<T, F>(futs: impl IntoIterator<Item = F>, limit: usize) -> Vec<T>
where
    F: Future<Output = T> + Send + 'static,
    T: Send + 'static,
{
    let mut futs = futs.into_iter();
    let mut set = JoinSet::new();
    let mut out = Vec::new();
    loop {
        while set.len() < limit
            && let Some(f) = futs.next()
        {
            set.spawn(f);
        }
        match set.join_next().await {
            Some(r) => out.push(unwind(r)),
            None => return out,
        }
    }
}

/// 最多同时执行 limit 个，遇到第一个错误或被取消时停下其余的；取消时返回 Err(None)。
/// 返回前等已开始的都停下，调用方随后清理未写完的文件不会和它们冲突。
async fn try_concurrent<E, F>(
    futs: impl IntoIterator<Item = F>,
    limit: usize,
    cancel: &CancellationToken,
) -> Result<(), Option<E>>
where
    F: Future<Output = Result<(), E>> + Send + 'static,
    E: Send + 'static,
{
    let mut futs = futs.into_iter();
    let mut set = JoinSet::new();
    let r = loop {
        while set.len() < limit
            && !cancel.is_cancelled()
            && let Some(f) = futs.next()
        {
            set.spawn(f);
        }
        let joined = tokio::select! {
            biased;
            _ = cancel.cancelled() => break Err(None),
            j = set.join_next() => j,
        };
        match joined.map(unwind) {
            None => break Ok(()),
            Some(Ok(())) => {}
            Some(Err(e)) => break Err(Some(e)),
        }
    };
    set.abort_all();
    while let Some(r) = set.join_next().await {
        if let Err(e) = r
            && e.is_panic()
        {
            std::panic::resume_unwind(e.into_panic());
        }
    }
    r
}

/// 删除失败的路径和原因；None 表示面板已关闭，删除被中止。
type RemoveErr = Option<(String, SftpError)>;

/// 删除文件或目录（递归），失败时返回出错的路径。符号链接只删链接本身。
async fn remove_tree(
    sftp: Arc<SftpSession>,
    path: String,
    cancel: CancellationToken,
) -> Result<(), RemoveErr> {
    let meta = sftp
        .symlink_metadata(path.as_str())
        .await
        .map_err(|e| Some((path.clone(), e)))?;
    if meta.file_type().is_dir() {
        let permits = Arc::new(Semaphore::new(META_CONCURRENCY));
        remove_dir_tree(sftp, path, permits, cancel).await
    } else {
        sftp.remove_file(path.as_str())
            .await
            .map_err(|e| Some((path, e)))
    }
}

/// 同一目录下的子项并发删除，都删完再删目录本身。整棵树同时在途的请求数受 permits 限制；
/// 等子项时不占名额，不会互相卡住。
fn remove_dir_tree(
    sftp: Arc<SftpSession>,
    path: String,
    permits: Arc<Semaphore>,
    cancel: CancellationToken,
) -> Fut<'static, Result<(), RemoveErr>> {
    Box::pin(async move {
        let at = |e| Some((path.clone(), e));
        let entries = {
            let _permit = permits.acquire().await;
            sftp.read_dir(path.as_str()).await.map_err(at)?
        };
        let children = entries.map(|e| {
            let (sftp, permits, cancel) = (sftp.clone(), permits.clone(), cancel.clone());
            let (child, dir) = (e.path(), e.file_type().is_dir());
            async move {
                // 有的服务器列目录时给的是跟随符号链接后的类型，进去删之前再确认一次，免得删掉链接指向的内容。
                if dir {
                    let meta = {
                        let _permit = permits.acquire().await;
                        sftp.symlink_metadata(child.as_str()).await
                    };
                    match meta {
                        Ok(m) if m.file_type().is_dir() => {
                            return remove_dir_tree(sftp, child, permits, cancel).await;
                        }
                        Ok(_) => {}
                        Err(e) => return Err(Some((child, e))),
                    }
                }
                let _permit = permits.acquire().await;
                sftp.remove_file(child.as_str())
                    .await
                    .map_err(|e| Some((child, e)))
            }
        });
        try_concurrent(children, META_CONCURRENCY, &cancel)
            .await
            .map_err(Option::flatten)?;
        let _permit = permits.acquire().await;
        sftp.remove_dir(path.as_str()).await.map_err(at)
    })
}

/// 传输中断时要删掉的未写完的文件。
#[derive(Debug, PartialEq)]
enum Partial {
    Local(PathBuf),
    Remote(String),
}

async fn remove_temp(sftp: &SftpSession, cleanup: &PendingCleanup, target: &str, path: String) {
    match tokio::time::timeout(CLEANUP_TIMEOUT, sftp.remove_file(path.as_str())).await {
        Ok(Ok(())) => return,
        Ok(Err(e)) if is_not_found(&e) => return,
        _ => warn!(path, "未能删除上传临时文件，下次连接时重试"),
    }
    cleanup
        .lock()
        .unwrap()
        .entry(target.to_string())
        .or_default()
        .push(path);
}

/// 一个传输任务的执行状态，同时传的几个文件共用。
struct Ctx {
    sftp: Arc<SftpSession>,
    cleanup: PendingCleanup,
    target: String,
    sink: Arc<Sink>,
    id: String,
    done: AtomicU64,
    total: AtomicU64,
    last: Mutex<Instant>,
    /// 正在写的文件，传输中断时删掉。
    partial: Mutex<Vec<Partial>>,
    /// 正在打开要写入的文件的任务，见 [`Ctx::open_tracked`]。
    opening: TaskTracker,
    /// 几个文件共用的在途数据名额，共 FLIGHT_LIMIT 份。
    flight: Semaphore,
}

impl Ctx {
    fn started(&self, total: u64) {
        self.total.store(total, Ordering::Relaxed);
        *self.last.lock().unwrap() = Instant::now();
        self.sink.send(SftpEvent::Started {
            id: self.id.clone(),
            total,
        });
    }

    fn advance(&self, n: u64) {
        self.done.fetch_add(n, Ordering::Relaxed);
        let mut last = self.last.lock().unwrap();
        if last.elapsed() >= PROGRESS_INTERVAL {
            *last = Instant::now();
            // 持锁读取并发送，几个文件同时推进时进度不会倒退。
            let done = self.done.load(Ordering::Relaxed);
            self.sink.send(SftpEvent::Progress {
                id: self.id.clone(),
                done,
                total: self.total.load(Ordering::Relaxed).max(done),
            });
        }
    }

    fn track(&self, p: Partial) {
        self.partial.lock().unwrap().push(p);
    }

    fn untrack(&self, p: Partial) {
        self.partial.lock().unwrap().retain(|x| *x != p);
    }

    /// 打开要写入的文件，打开后登记为 p。打开的请求发出后撤不回来，所以放在单独的任务里：
    /// 传输被中止时它照样执行完并登记，文件不会留下。打开失败的不登记，免得删掉没有动过的文件。
    async fn open_tracked<T: Send + 'static>(
        self: &Arc<Self>,
        p: Partial,
        open: impl Future<Output = Result<T, Msg>> + Send + 'static,
    ) -> Result<T, Msg> {
        let (tx, rx) = oneshot::channel();
        let ctx = self.clone();
        self.opening.spawn(async move {
            let r = open.await;
            if r.is_ok() {
                ctx.track(p);
            }
            // 传输已经中止时，打开的文件在这里关闭。
            let _ = tx.send(r);
        });
        rx.await.expect("打开文件的任务不会中途退出")
    }

    /// 传输中断后删掉没写完的文件。要在传输的任务都停下后调用。
    async fn discard_partial(&self) {
        self.opening.close();
        if tokio::time::timeout(CLEANUP_TIMEOUT, self.opening.wait())
            .await
            .is_err()
        {
            warn!(task = %self.id, "等待打开文件的结果超时，可能留下空文件");
        }
        let partial = std::mem::take(&mut *self.partial.lock().unwrap());
        let removes = partial.into_iter().map(|p| {
            let sftp = self.sftp.clone();
            let cleanup = self.cleanup.clone();
            let target = self.target.clone();
            async move {
                match p {
                    Partial::Local(p) => {
                        if let Err(e) = tokio::fs::remove_file(&p).await
                            && e.kind() != io::ErrorKind::NotFound
                        {
                            warn!(path = %p.display(), err = %e, "删除下载临时文件失败");
                        }
                    }
                    Partial::Remote(p) => remove_temp(&sftp, &cleanup, &target, p).await,
                }
            }
        });
        concurrent(removes, META_CONCURRENCY).await;
    }

    /// 传 size 字节的文件前占用在途名额，max 是单个文件最多占用的份数。大文件占满名额，小文件可以几个一起传。
    async fn reserve(&self, size: u64, max: u32) -> SemaphorePermit<'_> {
        self.flight
            .acquire_many(flight_units(size, max))
            .await
            .expect("名额不会关闭")
    }
}

fn flight_units(size: u64, max: u32) -> u32 {
    size.div_ceil(FLIGHT_UNIT).clamp(1, max as u64) as u32
}

fn local_err(path: &Path, e: io::Error) -> Msg {
    on_path(
        &path.display().to_string(),
        msg!("err.sftp.local", "本地文件读写失败").with_cause(e),
    )
}

fn remote_err(path: &str, e: &SftpError) -> Msg {
    on_path(path, describe(e))
}

fn remote_io_err(path: &str, e: io::Error) -> Msg {
    on_path(path, msg!("err.sftp.transfer", "传输失败").with_cause(e))
}

/// 逐个执行面板的传输任务；面板关闭后收尾、关闭 sftp channel 并释放 SSH 连接。
async fn worker(panel: Arc<Panel>, mut rx: mpsc::UnboundedReceiver<Job>, pool: Arc<ClientPool>) {
    loop {
        let job = tokio::select! {
            biased;
            _ = panel.closed.cancelled() => break,
            j = rx.recv() => match j {
                Some(j) => j,
                None => break,
            },
        };
        let id = job.id.clone();
        let ev = if job.cancel.is_cancelled() {
            SftpEvent::Cancelled { id: id.clone() }
        } else {
            let ctx = Arc::new(Ctx {
                sftp: panel.sftp.clone(),
                target: panel.target.clone(),
                cleanup: panel.cleanup.clone(),
                sink: panel.sink.clone(),
                id: id.clone(),
                done: AtomicU64::new(0),
                total: AtomicU64::new(0),
                last: Mutex::new(Instant::now()),
                partial: Mutex::default(),
                opening: TaskTracker::new(),
                flight: Semaphore::new(FLIGHT_LIMIT as usize),
            });
            let start = Instant::now();
            let r = run(&ctx, &job).await;
            if r.is_err() {
                ctx.discard_partial().await;
            }
            let what = match job.direction {
                Direction::Upload => "上传",
                Direction::Download => "下载",
                Direction::Compress => "压缩",
                Direction::Extract => "解压",
            };
            match r {
                Ok(()) => {
                    let ms = start.elapsed().as_millis() as u64;
                    let bytes = ctx.done.load(Ordering::Relaxed);
                    info!(conn = %panel.conn_name, src = %job.src, dst = %job.dst, bytes, ms, "{what}完成");
                    SftpEvent::Done { id: id.clone() }
                }
                Err(None) => {
                    info!(conn = %panel.conn_name, src = %job.src, "{what}已取消");
                    SftpEvent::Cancelled { id: id.clone() }
                }
                Err(Some(error)) => {
                    warn!(conn = %panel.conn_name, src = %job.src, err = %error.text(), "{what}失败");
                    SftpEvent::Failed {
                        id: id.clone(),
                        error,
                    }
                }
            }
        };
        panel.tasks.lock().unwrap().remove(&id);
        panel.sink.send(ev);
    }
    let _ = tokio::time::timeout(CLOSE_TIMEOUT, panel.sftp.close()).await;
    pool.release(&panel.client);
}

/// 执行一个传输任务；取消时返回 Err(None)。先遍历一次得到清单和总大小，再建目录、传文件。
async fn run(ctx: &Arc<Ctx>, job: &Job) -> Result<(), Option<Msg>> {
    match job.direction {
        Direction::Upload => {
            let plan = tokio::select! {
                biased;
                _ = job.cancel.cancelled() => return Err(None),
                r = plan_upload(Path::new(&job.src), &job.dst) => r?,
            };
            ctx.started(plan.total());
            let overwrite = matches!(job.replace, Replace::Upload);
            // 单文件一旦提交替换就等它返回，不能已经覆盖了却报告取消。
            if plan.dirs.is_empty()
                && let [file] = plan.files.as_slice()
            {
                let (temp, replace) = tokio::select! {
                    biased;
                    _ = job.cancel.cancelled() => return Err(None),
                    r = stage_upload(ctx, file, overwrite) => r?,
                };
                return Ok(commit_upload(ctx, &file.dst, temp, replace).await?);
            }
            // 同一层的目录互不依赖，可以一起建。
            for level in plan.dirs {
                let mkdirs = level.into_iter().map(|d| {
                    let sftp = ctx.sftp.clone();
                    async move { ensure_remote_dir(&sftp, &d, overwrite).await }
                });
                try_concurrent(mkdirs, META_CONCURRENCY, &job.cancel).await?;
            }
            let files = batches(plan.files, |d| d.to_lowercase())
                .into_iter()
                .map(|b| {
                    let ctx = ctx.clone();
                    async move {
                        for f in b {
                            let (temp, replace) = stage_upload(&ctx, &f, overwrite).await?;
                            commit_upload(&ctx, &f.dst, temp, replace).await?;
                        }
                        Ok(())
                    }
                });
            try_concurrent(files, FILE_CONCURRENCY, &job.cancel).await
        }
        Direction::Download => {
            let dst = if matches!(job.replace, Replace::Download(_)) {
                PathBuf::from(&job.dst)
            } else {
                available_path(Path::new(&job.dst)).await?
            };
            if dst != Path::new(&job.dst) {
                ctx.sink.send(SftpEvent::Destination {
                    id: job.id.clone(),
                    dst: dst.display().to_string(),
                });
            }
            let plan = tokio::select! {
                biased;
                _ = job.cancel.cancelled() => return Err(None),
                r = plan_download(ctx.sftp.clone(), &job.src, &dst) => r?,
            };
            ctx.started(plan.total());
            if plan.dirs.is_empty()
                && let [file] = plan.files.as_slice()
            {
                let temp = tokio::select! {
                    biased;
                    _ = job.cancel.cancelled() => return Err(None),
                    r = stage_download(ctx, file) => r?,
                };
                if let Replace::Download(version) = &job.replace
                    && local_version(&dst).await.as_ref() == Some(version)
                {
                    if job.cancel.is_cancelled() {
                        return Err(None);
                    }
                    tokio::fs::rename(&temp, &dst)
                        .await
                        .map_err(|e| local_err(&dst, e))?;
                    ctx.untrack(Partial::Local(temp));
                    return Ok(());
                }
                return Ok(publish_download(ctx, &dst, temp, true).await?);
            }
            for d in plan.dirs.iter().flatten() {
                if job.cancel.is_cancelled() {
                    return Err(None);
                }
                // 目录按层建立，不能合并到刚出现的目录或跟随已有的目录链接。
                tokio::fs::create_dir(d)
                    .await
                    .map_err(|e| local_err(d, e))?;
            }
            let files = plan.files.into_iter().map(|f| {
                let ctx = ctx.clone();
                async move {
                    let temp = stage_download(&ctx, &f).await?;
                    publish_download(&ctx, &f.dst, temp, false).await
                }
            });
            try_concurrent(files, FILE_CONCURRENCY, &job.cancel).await
        }
        Direction::Compress | Direction::Extract => unreachable!("压缩和解压由 spawn_archive 执行"),
    }
}

/// 传输清单里的一个文件。
#[derive(Debug, PartialEq)]
struct FileItem<S, D> {
    src: S,
    dst: D,
    size: u64,
}

/// 遍历一次得到的传输清单。
#[derive(Debug, PartialEq)]
struct Plan<S, D> {
    /// 要新建的目录，按层级分组，上层在前。
    dirs: Vec<Vec<D>>,
    files: Vec<FileItem<S, D>>,
}

impl<S, D> Plan<S, D> {
    fn new() -> Self {
        Plan {
            dirs: Vec::new(),
            files: Vec::new(),
        }
    }

    fn add_dir(&mut self, depth: usize, d: D) {
        if self.dirs.len() <= depth {
            self.dirs.resize_with(depth + 1, Vec::new);
        }
        self.dirs[depth].push(d);
    }

    fn total(&self) -> u64 {
        self.files.iter().map(|f| f.size).sum()
    }
}

/// 可能映射到同一个远程路径的上传串行执行，每个文件提交时仍需检查覆盖授权。
fn batches<S, D>(
    files: Vec<FileItem<S, D>>,
    key: impl Fn(&D) -> String,
) -> Vec<Vec<FileItem<S, D>>> {
    let mut index: HashMap<String, usize> = HashMap::new();
    let mut out: Vec<Vec<FileItem<S, D>>> = Vec::new();
    for f in files {
        match index.entry(key(&f.dst)) {
            Entry::Occupied(e) => out[*e.get()].push(f),
            Entry::Vacant(e) => {
                e.insert(out.len());
                out.push(vec![f]);
            }
        }
    }
    out
}

/// 本地文件信息：符号链接取它指向的文件；目录里指向目录的符号链接跳过（返回 None），避免循环。
async fn local_meta(path: &Path, top: bool) -> io::Result<Option<std::fs::Metadata>> {
    let m = tokio::fs::symlink_metadata(path).await?;
    if !m.file_type().is_symlink() {
        return Ok(Some(m));
    }
    let target = tokio::fs::metadata(path).await?;
    Ok((top || !target.is_dir()).then_some(target))
}

/// 上传清单：本地 src 上传到远程 dst。src 是符号链接时跟随；目录里指向目录的符号链接跳过。
async fn plan_upload(src: &Path, dst: &str) -> Result<Plan<PathBuf, String>, Msg> {
    let mut plan = Plan::new();
    walk_local(&mut plan, src, dst, 0).await?;
    Ok(plan)
}

fn walk_local<'a>(
    plan: &'a mut Plan<PathBuf, String>,
    local: &'a Path,
    remote: &'a str,
    depth: usize,
) -> Fut<'a, Result<(), Msg>> {
    Box::pin(async move {
        let Some(m) = local_meta(local, depth == 0)
            .await
            .map_err(|e| local_err(local, e))?
        else {
            return Ok(());
        };
        if m.is_dir() {
            plan.add_dir(depth, remote.to_string());
            let mut rd = tokio::fs::read_dir(local)
                .await
                .map_err(|e| local_err(local, e))?;
            while let Some(e) = rd.next_entry().await.map_err(|e| local_err(local, e))? {
                let name = e.file_name().to_string_lossy().to_string();
                walk_local(plan, &e.path(), &join_remote(remote, &name), depth + 1).await?;
            }
        } else if m.is_file() {
            plan.files.push(FileItem {
                src: local.to_path_buf(),
                dst: remote.to_string(),
                size: m.len(),
            });
        }
        Ok(())
    })
}

/// 下载清单：远程 src 下载到本地 dst。并发读取各级子目录；目录里的符号链接只跟随指向文件的。
async fn plan_download(
    sftp: Arc<SftpSession>,
    src: &str,
    dst: &Path,
) -> Result<Plan<String, PathBuf>, Msg> {
    let meta = sftp.metadata(src).await.map_err(|e| remote_err(src, &e))?;
    let mut plan = Plan::new();
    if !meta.file_type().is_dir() {
        plan.files.push(FileItem {
            src: src.to_string(),
            dst: dst.to_path_buf(),
            size: meta.len(),
        });
        return Ok(plan);
    }
    plan.add_dir(0, dst.to_path_buf());
    let mut links = Vec::new();
    let mut pending = vec![(0, src.to_string(), dst.to_path_buf())];
    let mut reading = JoinSet::new();
    loop {
        while reading.len() < META_CONCURRENCY
            && let Some((depth, remote, local)) = pending.pop()
        {
            let sftp = sftp.clone();
            reading.spawn(async move {
                let r = sftp.read_dir(remote.as_str()).await;
                (depth, remote, local, r)
            });
        }
        let Some(joined) = reading.join_next().await else {
            break;
        };
        let (depth, remote, local, r) = unwind(joined);
        let mut names = HashSet::new();
        for e in r.map_err(|e| remote_err(&remote, &e))? {
            let (path, child) = (
                e.path(),
                local.join(reserve_name(&mut names, &e.file_name())),
            );
            match e.file_type() {
                FileType::Dir => {
                    plan.add_dir(depth + 1, child.clone());
                    pending.push((depth + 1, path, child));
                }
                FileType::File => plan.files.push(FileItem {
                    src: path,
                    dst: child,
                    size: e.metadata().len(),
                }),
                FileType::Symlink => links.push((path, child)),
                FileType::Other => {}
            }
        }
    }
    let resolved = links.into_iter().map(|(path, child)| {
        let sftp = sftp.clone();
        async move {
            let m = sftp.metadata(path.as_str()).await;
            (path, child, m)
        }
    });
    for (src, dst, m) in concurrent(resolved, META_CONCURRENCY).await {
        if let Ok(m) = m
            && m.file_type().is_file()
        {
            plan.files.push(FileItem {
                src,
                dst,
                size: m.len(),
            });
        }
    }
    Ok(plan)
}

/// 并发读取各级子目录并累加文件大小。顶层目录读不了时报错，子目录读不了时记为不完整。
async fn dir_size(sftp: Arc<SftpSession>, root: &str) -> Result<DirSize, Msg> {
    let mut size = DirSize::default();
    let mut files = 0;
    let mut pending = vec![root.to_string()];
    let mut reading = JoinSet::new();
    loop {
        while reading.len() < META_CONCURRENCY
            && let Some(dir) = pending.pop()
        {
            let sftp = sftp.clone();
            reading.spawn(async move {
                let r = sftp.read_dir(dir.as_str()).await;
                (dir, r)
            });
        }
        let Some(joined) = reading.join_next().await else {
            break;
        };
        match joined {
            Ok((_, Ok(entries))) => {
                for e in entries {
                    match e.file_type() {
                        FileType::Dir => pending.push(e.path()),
                        FileType::File => {
                            size.bytes += e.metadata().len();
                            files += 1;
                        }
                        _ => {}
                    }
                }
            }
            Ok((dir, Err(e))) if dir == root => return Err(remote_err(root, &e)),
            _ => size.partial = true,
        }
    }
    size.files = Some(files);
    Ok(size)
}

fn unconfirmed(path: &str) -> Msg {
    on_path(
        path,
        msg!("err.sftp.unconfirmed", "已有同名项，未确认覆盖，请重新上传"),
    )
}

/// 只合并用户明确确认过的目录，不跟随远端符号链接。
async fn ensure_remote_dir(sftp: &SftpSession, path: &str, overwrite: bool) -> Result<(), Msg> {
    match sftp.symlink_metadata(path).await {
        Ok(_) if !overwrite => Err(unconfirmed(path)),
        Ok(m) if m.file_type().is_dir() => Ok(()),
        Ok(_) => Err(on_path(path, msg!("err.sftp.notDir", "已存在同名文件"))),
        Err(e) if is_not_found(&e) => sftp
            .create_dir(path)
            .await
            .map_err(|e| remote_err(path, &e)),
        Err(e) => Err(remote_err(path, &e)),
    }
}

async fn stage_upload(
    ctx: &Arc<Ctx>,
    f: &FileItem<PathBuf, String>,
    overwrite: bool,
) -> Result<(String, bool), Msg> {
    let (local, remote) = (f.src.as_path(), f.dst.as_str());
    let _flight = ctx.reserve(f.size, UPLOAD_FLIGHT).await;
    let mut src = tokio::fs::File::open(local)
        .await
        .map_err(|e| local_err(local, e))?;
    let existing = match ctx.sftp.symlink_metadata(remote).await {
        Ok(_) if !overwrite => return Err(unconfirmed(remote)),
        Ok(m) if m.file_type().is_file() => Some(m),
        Ok(_) => return Err(on_path(remote, msg!("err.sftp.notFile", "不是普通文件"))),
        Err(e) if is_not_found(&e) => None,
        Err(e) => return Err(remote_err(remote, &e)),
    };
    let permissions = existing
        .as_ref()
        .and_then(|m| m.permissions)
        .map(|mode| mode & 0o777);
    let temp = join_remote(
        parent_remote(remote),
        &format!(".rain-term-{}.part", new_id()),
    );
    let (sftp, path) = (ctx.sftp.clone(), temp.clone());
    let mut dst = ctx
        .open_tracked(Partial::Remote(temp.clone()), async move {
            sftp.open_with_flags_and_attributes(
                path.as_str(),
                OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUDE,
                FileAttributes {
                    permissions,
                    ..Default::default()
                },
            )
            .await
            .map_err(|e| remote_err(&path, &e))
        })
        .await?;
    let mut buf = vec![0u8; BUF_SIZE];
    let mut copied = 0;
    loop {
        let n = src.read(&mut buf).await.map_err(|e| local_err(local, e))?;
        if n == 0 {
            break;
        }
        dst.write_all(&buf[..n])
            .await
            .map_err(|e| remote_io_err(remote, e))?;
        copied += n as u64;
        ctx.advance(n as u64);
    }
    dst.shutdown().await.map_err(|e| remote_io_err(remote, e))?;
    if copied < f.size {
        return Err(local_err(local, io::ErrorKind::UnexpectedEof.into()));
    }
    Ok((temp, existing.is_some()))
}

async fn commit_upload(ctx: &Ctx, remote: &str, temp: String, replace: bool) -> Result<(), Msg> {
    if replace {
        // 不支持原子替换时绝不先删旧文件。
        if !ctx
            .sftp
            .posix_rename(temp.as_str(), remote)
            .await
            .map_err(|e| remote_err(remote, &e))?
        {
            return Err(on_path(
                remote,
                msg!(
                    "err.sftp.noReplace",
                    "服务器不支持安全覆盖，请使用其他文件名"
                ),
            ));
        }
    } else {
        // 部分服务器的 rename 会覆盖目标，提交前再检查；最后一步仍用 v3 拒绝覆盖的普通 rename。
        match ctx.sftp.symlink_metadata(remote).await {
            Ok(_) => return Err(unconfirmed(remote)),
            Err(e) if is_not_found(&e) => {}
            Err(e) => return Err(remote_err(remote, &e)),
        }
        ctx.sftp
            .rename(temp.as_str(), remote)
            .await
            .map_err(|e| remote_err(remote, &e))?;
    }
    ctx.untrack(Partial::Remote(temp));
    Ok(())
}

async fn stage_download(ctx: &Arc<Ctx>, f: &FileItem<String, PathBuf>) -> Result<PathBuf, Msg> {
    let (remote, local) = (f.src.as_str(), f.dst.as_path());
    let _flight = ctx.reserve(f.size, DOWNLOAD_FLIGHT).await;
    let mut src = ctx
        .sftp
        .open(remote)
        .await
        .map_err(|e| remote_err(remote, &e))?;
    let temp = local.with_file_name(format!(".rain-term-{}.part", new_id()));
    let path = temp.clone();
    let mut dst = ctx
        .open_tracked(Partial::Local(temp.clone()), async move {
            tokio::fs::File::create_new(&path)
                .await
                .map_err(|e| local_err(&path, e))
        })
        .await?;
    let mut buf = vec![0u8; BUF_SIZE];
    let mut copied = 0;
    loop {
        let n = src
            .read(&mut buf)
            .await
            .map_err(|e| remote_io_err(remote, e))?;
        if n == 0 {
            break;
        }
        dst.write_all(&buf[..n])
            .await
            .map_err(|e| local_err(local, e))?;
        copied += n as u64;
        ctx.advance(n as u64);
    }
    dst.flush().await.map_err(|e| local_err(local, e))?;
    drop(dst);
    src.close().await.map_err(|e| remote_io_err(remote, e))?;
    if copied < f.size {
        return Err(remote_io_err(remote, io::ErrorKind::UnexpectedEof.into()));
    }
    Ok(temp)
}

async fn publish_download(ctx: &Ctx, local: &Path, temp: PathBuf, single: bool) -> Result<(), Msg> {
    // 使用系统的不覆盖移动，避免 Windows 的 FAT/exFAT 盘不支持硬链接。
    let src = temp.clone();
    let target = local.to_owned();
    let dst = tokio::task::spawn_blocking(move || -> io::Result<PathBuf> {
        let mut path = tempfile::TempPath::try_from_path(src)?;
        // 失败时仍由传输任务统一清理。
        path.disable_cleanup(true);
        for i in 0.. {
            let dst = numbered(&target, i);
            match path.persist_noclobber(&dst) {
                Ok(()) => return Ok(dst),
                Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => path = e.path,
                Err(e) => return Err(e.error),
            }
        }
        unreachable!()
    })
    .await
    .map_err(|e| local_err(local, io::Error::other(e)))?
    .map_err(|e| local_err(local, e))?;
    ctx.untrack(Partial::Local(temp));
    if single && dst != local {
        ctx.sink.send(SftpEvent::Destination {
            id: ctx.id.clone(),
            dst: dst.display().to_string(),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_paths() {
        assert_eq!(join_remote("/", "a"), "/a");
        assert_eq!(join_remote("/home/u", "a b"), "/home/u/a b");
        assert_eq!(remote_name("/var/log/"), "log");
        assert_eq!(remote_name("/"), "_");
        assert_eq!(local_name("a/b\u{1}c"), "a_b_c");
        assert_eq!(local_name(".."), "_");
        if cfg!(windows) {
            assert_eq!(local_name("x:y*?. "), "x_y__");
        }
    }

    #[test]
    fn downloads_assign_unique_names_before_writing() {
        let mut names = HashSet::new();
        assert_eq!(reserve_name(&mut names, "a_b.txt"), Path::new("a_b.txt"));
        assert_eq!(
            reserve_name(&mut names, "a_b (1).txt"),
            Path::new("a_b (1).txt")
        );
        assert_eq!(
            reserve_name(&mut names, "a\\b.txt"),
            Path::new("a_b (2).txt")
        );
        if cfg!(windows) {
            assert_eq!(
                reserve_name(&mut names, "a:b.txt"),
                Path::new("a_b (3).txt")
            );
            assert_eq!(
                reserve_name(&mut names, "A_B.TXT"),
                Path::new("A_B (4).TXT")
            );
        }
    }

    #[test]
    fn archive_paths() {
        assert_eq!(
            normalize_remote("/a//b/./c/../d/").as_deref(),
            Some("/a/b/d")
        );
        assert_eq!(normalize_remote("/..").as_deref(), Some("/"));
        assert_eq!(normalize_remote("a/b"), None, "只接受绝对路径");
        assert_eq!(parent_remote("/a/b"), "/a");
        assert_eq!(parent_remote("/a"), "/");
        assert!(is_within("/srv/app", "/srv/app"));
        assert!(is_within("/srv/app/backup", "/srv/app"));
        assert!(!is_within("/srv/app2", "/srv/app"), "前缀相同但不在里面");
        assert!(is_within("/tmp", "/"));
        assert!(valid_name("app") && !valid_name("a/b") && !valid_name("..") && !valid_name(""));
    }

    #[test]
    fn perm() {
        let m = |p| FileAttributes {
            permissions: Some(p),
            ..Default::default()
        };
        assert_eq!(perm_string(&m(0o040755)), "drwxr-xr-x");
        assert_eq!(perm_string(&m(0o100640)), "-rw-r-----");
        assert_eq!(perm_string(&m(0o120777)), "lrwxrwxrwx");
        assert_eq!(perm_string(&FileAttributes::default()), "");
    }

    #[test]
    fn decode_preview_text() {
        assert_eq!(
            decode_text(b"a: 1\n".to_vec(), false).as_deref(),
            Some("a: 1\n")
        );
        assert_eq!(
            decode_text(b"\xef\xbb\xbfbom".to_vec(), false).as_deref(),
            Some("bom")
        );
        assert_eq!(decode_text(b"a\0b".to_vec(), false), None);
        // “中”的三个字节被截在第二个字节。
        assert_eq!(
            decode_text(b"ab\xe4\xb8".to_vec(), true).as_deref(),
            Some("ab")
        );
        assert_eq!(
            decode_text(b"ab\xe4\xb8".to_vec(), false).as_deref(),
            Some("ab\u{fffd}")
        );
        assert_eq!(
            decode_text(b"\xff\xfex".to_vec(), true).as_deref(),
            Some("\u{fffd}\u{fffd}x")
        );
    }

    #[test]
    fn utf8_check() {
        assert!(is_utf8("中文".as_bytes(), false));
        assert!(!is_utf8(b"\xd6\xd0=1\n", false), "GBK");
        assert!(is_utf8(b"ab\xe4\xb8", true), "末尾被截断的半个字符");
        assert!(!is_utf8(b"ab\xe4\xb8", false));
        assert!(!is_utf8(b"\xff\xfex", true));
    }

    #[test]
    fn recognizes_own_partial_save() {
        let retry = |base: &str, tried: &[&str]| SaveRetry {
            base: base.into(),
            tried: tried.iter().map(|t| t.to_string()).collect(),
        };
        let r = retry("port=80\nold tail\n", &["port=9090\n"]);
        assert!(own_partial(b"port=80\nold tail\n", &r), "还没写进去");
        assert!(own_partial(b"port=9090\nd tail\n", &r), "写完了还没截短");
        assert!(own_partial(b"port=90\nold tail\n", &r), "写了一部分");
        assert!(own_partial(b"port=9090\n", &r), "其实已经写完");
        assert!(own_partial(b"port=", &r), "清空后重写时中断");
        assert!(
            !own_partial(b"port=80\nold tail\nmore\n", &r),
            "别人在后面追加了"
        );
        assert!(!own_partial(b"port=80\n", &r), "别人删掉了后面的内容");
        assert!(!own_partial(b"port=81\nold tail\n", &r));

        let grow = retry("ab", &["xyzw"]);
        assert!(own_partial(b"xyz", &grow), "变长时中断");
        assert!(own_partial(b"abzw", &grow), "恢复原内容时中断");
        assert!(
            own_partial(b"1bcd", &retry("abcd", &["1", "123456"])),
            "几次保存都中断过"
        );
        assert!(!own_partial(b"", &retry("ab", &[])), "没有中断过");
        assert!(!own_partial(b"ab", &retry("ab", &[])));
    }

    #[test]
    fn flight_is_shared_by_size() {
        assert_eq!(flight_units(0, UPLOAD_FLIGHT), 1);
        assert_eq!(flight_units(FLIGHT_UNIT + 1, UPLOAD_FLIGHT), 2);
        assert_eq!(flight_units(u64::MAX, UPLOAD_FLIGHT), UPLOAD_FLIGHT);
        assert!(
            flight_units(u64::MAX, DOWNLOAD_FLIGHT) <= FLIGHT_LIMIT,
            "不能超过总数，否则一直等不到"
        );
    }

    #[test]
    fn event_json() {
        let ev = SftpEvent::Progress {
            id: "t".into(),
            done: 1,
            total: 2,
        };
        assert_eq!(
            serde_json::to_value(&ev).unwrap(),
            serde_json::json!({ "type": "progress", "id": "t", "done": 1, "total": 2 })
        );
    }

    fn item(dst: &str) -> FileItem<(), String> {
        FileItem {
            src: (),
            dst: dst.to_string(),
            size: 1,
        }
    }

    #[test]
    fn colliding_destinations_share_a_batch() {
        let files = vec![item("d/README"), item("d/a"), item("d/readme"), item("d/b")];
        let got: Vec<Vec<String>> = batches(files, |d| d.to_lowercase())
            .into_iter()
            .map(|b| b.into_iter().map(|f| f.dst).collect())
            .collect();
        assert_eq!(
            got,
            [vec!["d/README", "d/readme"], vec!["d/a"], vec!["d/b"]]
        );
    }

    #[tokio::test]
    async fn upload_plan_walks_once() {
        let root = std::env::temp_dir().join(format!("rd-plan-{}", new_id()));
        let top = root.join("top");
        std::fs::create_dir_all(top.join("sub").join("empty")).unwrap();
        std::fs::write(top.join("a.txt"), b"abc").unwrap();
        std::fs::write(top.join("sub").join("b.bin"), b"12345").unwrap();

        let mut plan = plan_upload(&top, "/r/top").await.unwrap();
        plan.files.sort_by(|a, b| a.dst.cmp(&b.dst));
        assert_eq!(
            plan.dirs,
            [vec!["/r/top"], vec!["/r/top/sub"], vec!["/r/top/sub/empty"]]
        );
        let files: Vec<_> = plan
            .files
            .iter()
            .map(|f| (f.dst.as_str(), f.size))
            .collect();
        assert_eq!(files, [("/r/top/a.txt", 3), ("/r/top/sub/b.bin", 5)]);
        assert_eq!(plan.files[1].src, top.join("sub").join("b.bin"));
        assert_eq!(plan.total(), 8);

        let single = plan_upload(&top.join("a.txt"), "/r/a.txt").await.unwrap();
        assert!(single.dirs.is_empty());
        assert_eq!(single.total(), 3);

        assert!(plan_upload(&root.join("missing"), "/r/x").await.is_err());
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// 记录同时在跑的数量；被中止（future 被丢弃）时也会减回去。
    struct Running(Arc<AtomicU64>);

    impl Running {
        fn enter(n: &Arc<AtomicU64>, max: &Arc<AtomicU64>) -> Self {
            let now = n.fetch_add(1, Ordering::SeqCst) + 1;
            max.fetch_max(now, Ordering::SeqCst);
            Running(n.clone())
        }
    }

    impl Drop for Running {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }

    #[tokio::test]
    async fn concurrent_respects_limit() {
        let (n, max) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
        let futs = (0..20u64).map(|i| {
            let (n, max) = (n.clone(), max.clone());
            async move {
                let _r = Running::enter(&n, &max);
                tokio::time::sleep(Duration::from_millis(5)).await;
                i
            }
        });
        let mut got = concurrent(futs, 4).await;
        got.sort();
        assert_eq!(got, (0..20).collect::<Vec<_>>());
        assert_eq!(max.load(Ordering::SeqCst), 4);
    }

    #[tokio::test]
    async fn try_concurrent_stops_the_rest_before_returning() {
        let (n, max) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
        let futs = (0..10).map(|i| {
            let (n, max) = (n.clone(), max.clone());
            async move {
                let _r = Running::enter(&n, &max);
                if i == 2 {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    return Err(i);
                }
                std::future::pending::<()>().await;
                Ok(())
            }
        });
        let r = try_concurrent(futs, 4, &CancellationToken::new()).await;
        assert_eq!(r, Err(Some(2)));
        assert_eq!(n.load(Ordering::SeqCst), 0, "返回时其余的都已停下");
        assert_eq!(max.load(Ordering::SeqCst), 4);

        let cancel = CancellationToken::new();
        let futs = (0..3).map(|_| {
            let (n, max) = (n.clone(), max.clone());
            async move {
                let _r = Running::enter(&n, &max);
                std::future::pending::<Result<(), ()>>().await
            }
        });
        let c = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            c.cancel();
        });
        assert_eq!(try_concurrent(futs, 4, &cancel).await, Err(None));
        assert_eq!(n.load(Ordering::SeqCst), 0);

        let none: Vec<std::future::Ready<Result<(), ()>>> = Vec::new();
        assert_eq!(
            try_concurrent(none, 4, &CancellationToken::new()).await,
            Ok(())
        );
    }
}
