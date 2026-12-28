use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ironrdp_cliprdr::CliprdrClient;
use ironrdp_cliprdr::pdu::{
    ClipboardFormatId, FileContentsRequest, FileContentsResponse, FileDescriptor,
    FormatDataResponse,
};
use ironrdp_connector::connection_activation::{
    ConnectionActivationFactory, ConnectionActivationSequence, ConnectionActivationState,
};
use ironrdp_core::{IntoOwned, WriteBuf};
use ironrdp_displaycontrol::pdu::MonitorLayoutEntry;
use ironrdp_graphics::image_processing::PixelFormat;
use ironrdp_graphics::pointer::DecodedPointer;
use ironrdp_input::{Database, Operation};
use ironrdp_pdu::PduResult;
use ironrdp_pdu::geometry::InclusiveRectangle;
use ironrdp_rdpdr::Rdpdr;
use ironrdp_session::image::DecodedImage;
use ironrdp_session::{
    ActiveStage, ActiveStageBuilder, ActiveStageOutput, GracefulDisconnectReason,
};
use ironrdp_svc::{SvcMessage, SvcProcessor, SvcProcessorMessages};
use ironrdp_tokio::FramedWrite;
use tokio::sync::{Notify, mpsc, oneshot};
use tokio::time::{Instant, MissedTickBehavior};
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

use super::clipboard::{ClipEvent, SharedClipboard, text_format};
use super::input::{InputEvent, ctrl_alt_del, operations};
use super::transfer::{Download, RemoteFiles, State, TransferStatus, Upload};
use super::{Connected, Framed, boxed};
use crate::i18n::Msg;

/// 合并画面更新的间隔，约 60 帧每秒。
const FLUSH_INTERVAL: Duration = Duration::from_millis(16);
/// 待发送区域超过这么多块时合并成一块。
const MAX_RECTS: usize = 32;
/// 定时处理的间隔：取出共享文件夹延后完成的操作、推送传输进度。
const TICK_INTERVAL: Duration = Duration::from_millis(200);
/// 清理过期剪贴板锁的间隔。
const LOCK_CHECK_INTERVAL: Duration = Duration::from_secs(5);

pub const MSG_POINTER: u8 = 2;
pub const MSG_POINTER_DEFAULT: u8 = 3;
pub const MSG_POINTER_HIDDEN: u8 = 4;

/// 前端发给会话的操作。
#[derive(Debug)]
pub enum Command {
    Input(Vec<InputEvent>),
    CtrlAltDel,
    /// 窗口大小变化，服务器支持时调整远程分辨率。
    Resize {
        width: u32,
        height: u32,
        scale: u32,
    },
    /// 窗口失去焦点时松开所有按键，避免远程卡在按下状态。
    ReleaseAll,
    /// 本地剪贴板的文本变了；远程回复了这次通告才回应，不用通告时直接丢弃。
    Clipboard(String, oneshot::Sender<()>),
    /// 把本机文件放到远程剪贴板，远程粘贴时读取。
    Upload(Upload, Reply),
    /// 把远程复制的文件下载到本机文件夹。
    Download(PathBuf, Reply),
    /// 取消一个传输。
    Cancel(u32),
}

pub type Reply = oneshot::Sender<Result<TransferStatus, Msg>>;

/// 会话推给前端的数据；画面不走这里，由前端从 [`Frames`] 取。
#[derive(Debug)]
pub enum Event {
    /// 鼠标指针形状，格式见 [`encode_pointer`]。
    Pointer(Vec<u8>),
    /// 远程复制的文本。
    Clipboard(String),
    /// 文件传输进度。
    Transfer(TransferStatus),
    /// 远程剪贴板里的文件变了。
    RemoteFiles(RemoteFiles),
}

/// 画面信箱：最多放一条，前端取走后才编码下一条，期间的更新合并进去。
/// 前端画上一条的同时，下一条已经在准备，两边都不用等。
#[derive(Default)]
pub struct Frames {
    slot: Mutex<Option<Vec<u8>>>,
    ready: Notify,
    taken: Notify,
}

impl Frames {
    /// 等下一条画面，格式见 [`encode_frame`]。
    pub async fn next(&self) -> Vec<u8> {
        loop {
            if let Some(f) = self.slot.lock().unwrap().take() {
                self.taken.notify_one();
                return f;
            }
            self.ready.notified().await;
        }
    }

    fn full(&self) -> bool {
        self.slot.lock().unwrap().is_some()
    }

    fn put(&self, frame: Vec<u8>) {
        *self.slot.lock().unwrap() = Some(frame);
        self.ready.notify_one();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Rect {
    x: u16,
    y: u16,
    w: u16,
    h: u16,
}

impl Rect {
    fn clip(r: &InclusiveRectangle, width: u16, height: u16) -> Option<Rect> {
        if r.left >= width || r.top >= height || r.right < r.left || r.bottom < r.top {
            return None;
        }
        let right = r.right.min(width - 1);
        let bottom = r.bottom.min(height - 1);
        Some(Rect {
            x: r.left,
            y: r.top,
            w: right - r.left + 1,
            h: bottom - r.top + 1,
        })
    }

    fn area(&self) -> usize {
        self.w as usize * self.h as usize
    }

    fn contains(&self, o: &Rect) -> bool {
        o.x >= self.x
            && o.y >= self.y
            && o.x + o.w <= self.x + self.w
            && o.y + o.h <= self.y + self.h
    }

    fn union(&self, o: &Rect) -> Rect {
        let (x, y) = (self.x.min(o.x), self.y.min(o.y));
        let right = (self.x + self.w).max(o.x + o.w);
        let bottom = (self.y + self.h).max(o.y + o.h);
        Rect {
            x,
            y,
            w: right - x,
            h: bottom - y,
        }
    }
}

/// 还没发给前端的画面区域。
#[derive(Default)]
struct Dirty {
    rects: Vec<Rect>,
    since: Option<Instant>,
}

impl Dirty {
    fn add(&mut self, r: Rect) {
        if self.rects.iter().any(|x| x.contains(&r)) {
            return;
        }
        self.rects.retain(|x| !r.contains(x));
        self.rects.push(r);
        if self.rects.len() > MAX_RECTS {
            let all = self.bounds();
            self.rects = vec![all];
        }
        self.since.get_or_insert_with(Instant::now);
    }

    fn bounds(&self) -> Rect {
        let first = self.rects[0];
        self.rects[1..].iter().fold(first, |a, r| a.union(r))
    }

    /// 取出待发送的区域；零散的小块面积接近外接矩形时直接发外接矩形。
    fn take(&mut self) -> Vec<Rect> {
        self.since = None;
        if self.rects.len() > 1 {
            let all = self.bounds();
            let sum: usize = self.rects.iter().map(Rect::area).sum();
            if sum * 10 >= all.area() * 7 {
                self.rects.clear();
                return vec![all];
            }
        }
        std::mem::take(&mut self.rects)
    }
}

/// `[u16 画面宽][u16 画面高][u16 块数]`，每块 `[u16 x][u16 y][u16 宽][u16 高][RGBA 像素]`，均为小端。
/// 带上画面大小，前端据此调整 canvas，不用依赖另一条通道上的通知先到。
fn encode_frame(image: &DecodedImage, rects: &[Rect]) -> Vec<u8> {
    let size: usize = rects.iter().map(|r| 8 + r.area() * 4).sum();
    let mut out = Vec::with_capacity(6 + size);
    for v in [image.width(), image.height(), rects.len() as u16] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    let (data, stride) = (image.data(), image.stride());
    for r in rects {
        for v in [r.x, r.y, r.w, r.h] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        for row in r.y as usize..(r.y + r.h) as usize {
            let start = row * stride + r.x as usize * 4;
            let at = out.len();
            out.extend_from_slice(&data[start..start + r.w as usize * 4]);
            for px in out[at..].chunks_exact_mut(4) {
                px[3] = 0xFF;
            }
        }
    }
    out
}

/// `[2][u16 宽][u16 高][u16 热点 x][u16 热点 y][RGBA 像素]`，均为小端。
fn encode_pointer(p: &DecodedPointer) -> Vec<u8> {
    let mut out = Vec::with_capacity(9 + p.bitmap_data.len());
    out.push(MSG_POINTER);
    for v in [p.width, p.height, p.hotspot_x, p.hotspot_y] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out.extend_from_slice(&p.bitmap_data);
    out
}

fn lost(e: impl std::fmt::Display) -> Msg {
    msg!("err.rdp.connectionLost", "远程桌面连接断开").with_cause(e)
}

fn protocol(e: impl std::fmt::Display) -> Msg {
    msg!("err.rdp.protocol", "远程桌面协议错误").with_cause(e)
}

/// 远程剪贴板的文本用 CRLF 换行，macOS 和 Linux 用 LF，不转换时粘贴到远程可能全在一行。
fn to_crlf(text: &str) -> String {
    to_lf(text).replace('\n', "\r\n")
}

fn to_lf(text: &str) -> String {
    text.replace("\r\n", "\n")
}

fn no_remote_files() -> Msg {
    msg!(
        "err.rdp.noRemoteFiles",
        "远程剪贴板里没有文件，请先在远程复制文件"
    )
}

/// 复制粘贴传文件的状态。
#[derive(Default)]
struct Files {
    /// 服务器支持复制粘贴传文件。
    supported: bool,
    next_id: u32,
    next_stream: u32,
    uploads: HashMap<u32, Upload>,
    /// 当前放在远程剪贴板里的上传。
    current: Option<u32>,
    /// 远程锁定的剪贴板对应的上传，锁定期间本地换了剪贴板也照样读取。
    locks: HashMap<u32, u32>,
    /// 正在取回远程复制的文件列表。
    listing: bool,
    /// 远程复制的文件列表和对应的剪贴板锁。
    remote: Option<(Vec<FileDescriptor>, Option<u32>)>,
    /// 列表还没取回来时就要下载，取回后再开始。
    waiting: Option<(PathBuf, Reply)>,
    download: Option<Download>,
    /// 进度有变化、还没推给前端的传输。
    changed: HashSet<u32>,
}

impl Files {
    fn new_id(&mut self) -> u32 {
        self.next_id += 1;
        self.next_id
    }

    /// 任一端换了剪贴板：未粘贴的上传作废，已开始的仍可通过原来的锁读取。
    fn replace_upload(&mut self) {
        let Some(id) = self.current.take() else {
            return;
        };
        if let Some(u) = self.uploads.get_mut(&id)
            && u.state() == State::Waiting
        {
            u.cancel();
            self.changed.insert(id);
        }
    }

    /// 推送有变化的传输进度，并丢掉不再用到的传输。
    fn report(&mut self, emit: &mut impl FnMut(Event)) {
        for id in self.changed.drain() {
            if let Some(u) = self.uploads.get(&id) {
                emit(Event::Transfer(u.status()));
            } else if let Some(d) = self.download.as_ref().filter(|d| d.id == id) {
                emit(Event::Transfer(d.status()));
            }
        }
        if self.download.as_ref().is_some_and(|d| d.state().is_final()) {
            self.download = None;
        }
        self.uploads.retain(|id, u| {
            if self.current == Some(*id) || self.locks.values().any(|l| l == id) {
                return true;
            }
            // 远程粘贴到一半放弃了，不再有机会读完。
            if u.state() == State::Running {
                u.cancel();
                emit(Event::Transfer(u.status()));
            }
            false
        });
    }
}

struct Session<E> {
    framed: Framed,
    stage: ActiveStage,
    activation: ConnectionActivationFactory,
    image: DecodedImage,
    input: Database,
    dirty: Dirty,
    /// 上次发出的画面大小，变了就整屏重发。
    size: (u16, u16),
    frames: Arc<Frames>,
    emit: E,
    clipboard: bool,
    local_text: Option<String>,
    /// 等远程回复剪贴板通告的请求。
    announcing: Vec<oneshot::Sender<()>>,
    /// 等显示控制通道就绪后再发的分辨率。
    pending_resize: Option<(u32, u32, u32)>,
    /// 最近一次请求的分辨率；画面要等服务器调整完才变，不能拿画面大小判断要不要再请求。
    requested: (u32, u32),
    files: Files,
    lock_checked: Instant,
    #[cfg(debug_assertions)]
    stats: FrameStats,
}

/// 调试版每秒汇总一次画面的数量、大小和编码耗时，正式版不统计。
#[cfg(debug_assertions)]
#[derive(Default)]
struct FrameStats {
    since: Option<Instant>,
    frames: u32,
    bytes: usize,
    encode: Duration,
}

#[cfg(debug_assertions)]
impl FrameStats {
    fn record(&mut self, bytes: usize, encode: Duration) {
        let since = *self.since.get_or_insert_with(Instant::now);
        self.frames += 1;
        self.bytes += bytes;
        self.encode += encode;
        if since.elapsed() >= Duration::from_secs(1) {
            debug!(
                frames = self.frames,
                avg_bytes = self.bytes / self.frames as usize,
                avg_encode_us = (self.encode / self.frames).as_micros() as u64,
                "远程桌面画面统计"
            );
            *self = Self::default();
        }
    }
}

/// 会话结束的原因，None 表示是本地关闭的。
type End = Option<Msg>;

impl<E: FnMut(Event) + Send> Session<E> {
    /// 参数用 Vec 而不是切片：带生命周期参数时编译器证明不了 spawn 出去的 future 是 Send。
    async fn send(&mut self, frame: Vec<u8>) -> Result<(), End> {
        self.framed
            .write_all(&frame)
            .await
            .map_err(|e| Some(lost(e)))
    }

    /// 处理服务器数据或本地输入产生的输出；返回 Err 表示会话结束。
    async fn outputs(&mut self, outputs: Vec<ActiveStageOutput>) -> Result<(), End> {
        for out in outputs {
            match out {
                ActiveStageOutput::ResponseFrame(f) => self.send(f).await?,
                ActiveStageOutput::GraphicsUpdate(r) => {
                    if let Some(r) = Rect::clip(&r, self.image.width(), self.image.height()) {
                        self.dirty.add(r);
                    }
                }
                ActiveStageOutput::PointerDefault => {
                    (self.emit)(Event::Pointer(vec![MSG_POINTER_DEFAULT]))
                }
                ActiveStageOutput::PointerHidden => {
                    (self.emit)(Event::Pointer(vec![MSG_POINTER_HIDDEN]))
                }
                ActiveStageOutput::PointerBitmap(p) => {
                    (self.emit)(Event::Pointer(encode_pointer(&p)))
                }
                ActiveStageOutput::Terminate(reason) => return Err(terminated(reason)),
                ActiveStageOutput::DeactivateAll => {
                    let mut seq = self.activation.create();
                    self.reactivate(&mut seq).await?;
                }
                ActiveStageOutput::ServerRedirection(_) => {
                    return Err(Some(msg!(
                        "err.rdp.redirect",
                        "服务器要求重定向到其他主机，暂不支持"
                    )));
                }
                other => debug!(?other, "忽略远程桌面输出"),
            }
        }
        Ok(())
    }

    async fn apply(&mut self, ops: Vec<Operation>) -> Result<(), End> {
        let events = self.input.apply(ops);
        let outputs = self
            .stage
            .process_fastpath_input(&mut self.image, &events)
            .map_err(|e| Some(protocol(e.report())))?;
        self.outputs(outputs).await
    }

    async fn release_all(&mut self) -> Result<(), End> {
        let events = self.input.release_all();
        let outputs = self
            .stage
            .process_fastpath_input(&mut self.image, &events)
            .map_err(|e| Some(protocol(e.report())))?;
        self.outputs(outputs).await
    }

    fn flush(&mut self) {
        let rects = self.dirty.take();
        if rects.is_empty() {
            return;
        }
        #[cfg(debug_assertions)]
        let begin = Instant::now();
        let frame = encode_frame(&self.image, &rects);
        #[cfg(debug_assertions)]
        self.stats.record(frame.len(), begin.elapsed());
        self.frames.put(frame);
    }

    /// 分辨率调整后（重新激活或图形管道重置）画面被清空，整屏重发。
    fn check_size(&mut self) {
        let size = (self.image.width(), self.image.height());
        if size == self.size {
            return;
        }
        self.size = size;
        self.dirty = Dirty::default();
        if size.0 > 0 && size.1 > 0 {
            self.dirty.add(Rect {
                x: 0,
                y: 0,
                w: size.0,
                h: size.1,
            });
        }
    }

    fn cliprdr(&mut self) -> Option<&mut CliprdrClient> {
        if !self.clipboard {
            return None;
        }
        self.stage.get_svc_processor_mut::<CliprdrClient>()
    }

    /// 处理剪贴板回调记下的事件；处理过程中产生的新事件也一并处理完。
    async fn clipboard_events(&mut self) -> Result<(), End> {
        loop {
            let events = match self.cliprdr() {
                Some(c) => match c.downcast_backend_mut::<SharedClipboard>() {
                    Some(b) => b.take_events(),
                    None => return Ok(()),
                },
                None => return Ok(()),
            };
            if events.is_empty() {
                return Ok(());
            }
            for ev in events {
                self.clipboard_event(ev).await?;
            }
        }
    }

    async fn clipboard_event(&mut self, ev: ClipEvent) -> Result<(), End> {
        match ev {
            ClipEvent::Announce => self.announce().await?,
            // 初始化期间本机复制的文字可能没赶上第一次通告。
            ClipEvent::Ready if self.local_text.is_some() => self.announce().await?,
            ClipEvent::Ready => {}
            ClipEvent::FilesSupported(ok) => self.files.supported = ok,
            ClipEvent::RemoteCopied => {
                self.remote_copied();
                let msgs = self
                    .cliprdr()
                    .map(|c| c.initiate_paste(ClipboardFormatId::CF_UNICODETEXT));
                self.svc(msgs).await?;
            }
            // 复制文件时先取回列表，界面上能显示有多少文件可以下载。
            ClipEvent::RemoteFilesCopied(format) => {
                self.remote_copied();
                self.files.listing = true;
                let msgs = self.cliprdr().map(|c| c.initiate_paste(format));
                self.svc(msgs).await?;
            }
            ClipEvent::RemoteOther => self.remote_copied(),
            ClipEvent::DataRequested => {
                let resp = match &self.local_text {
                    Some(t) if cfg!(windows) => {
                        FormatDataResponse::new_unicode_string(t).into_owned()
                    }
                    Some(t) => FormatDataResponse::new_unicode_string(&to_crlf(t)).into_owned(),
                    None => FormatDataResponse::new_error().into_owned(),
                };
                let msgs = self.cliprdr().map(|c| c.submit_format_data(resp));
                self.svc(msgs).await?;
            }
            ClipEvent::RemoteText(text) => {
                // 存的和写进本机剪贴板的是同一份，下次同步时比较相等，不会再发回去。
                let text = if cfg!(windows) { text } else { to_lf(&text) };
                self.local_text = Some(text.clone());
                (self.emit)(Event::Clipboard(text));
            }
            ClipEvent::DataFailed => {
                if std::mem::take(&mut self.files.listing)
                    && let Some((_, reply)) = self.files.waiting.take()
                {
                    let _ = reply.send(Err(no_remote_files()));
                }
            }
            ClipEvent::RemoteFiles(files, lock) => {
                self.files.listing = false;
                self.set_remote(Some((files, lock)));
                if let Some((dir, reply)) = self.files.waiting.take() {
                    let r = self.start_download(dir).await?;
                    let _ = reply.send(r);
                }
            }
            ClipEvent::FileRequested(req) => self.serve(req).await?,
            ClipEvent::FileData { stream_id, data } => {
                if let Some(d) = &mut self.files.download
                    && d.on_response(stream_id, data.as_deref())
                {
                    self.files.changed.insert(d.id);
                    self.pump().await?;
                }
            }
            ClipEvent::Locked(lock) => {
                if let Some(id) = self.files.current {
                    self.files.locks.insert(lock, id);
                }
            }
            ClipEvent::Unlocked(lock) => {
                self.files.locks.remove(&lock);
            }
            ClipEvent::Accepted => {
                self.announced();
                let current = self.files.current;
                if let Some(u) = current.and_then(|id| self.files.uploads.get_mut(&id))
                    && u.accepted()
                {
                    self.files.changed.insert(u.id);
                }
            }
            ClipEvent::Rejected => {
                self.announced();
                let current = self.files.current;
                if let Some(u) = current.and_then(|id| self.files.uploads.get_mut(&id))
                    && u.state() == State::Waiting
                {
                    u.fail(msg!(
                        "err.rdp.clipboardRejected",
                        "远程桌面没有接受这些文件，请重新上传"
                    ));
                    self.files.changed.insert(u.id);
                }
            }
        }
        Ok(())
    }

    /// 告诉服务器本地剪贴板里有没有文本。初始化阶段的第一次通告会带上能力信息，服务器回复后通道才就绪。
    async fn announce(&mut self) -> Result<(), End> {
        self.files.replace_upload();
        let formats = match self.local_text {
            Some(_) => vec![text_format()],
            None => Vec::new(),
        };
        let msgs = self.cliprdr().map(|c| c.initiate_copy(&formats));
        self.svc(msgs).await
    }

    fn announced(&mut self) {
        for done in self.announcing.drain(..) {
            let _ = done.send(());
        }
    }

    /// 远程剪贴板里的文件变了，通知前端。
    fn set_remote(&mut self, remote: Option<(Vec<FileDescriptor>, Option<u32>)>) {
        let remote = remote.filter(|(f, _)| !f.is_empty());
        let had = self.files.remote.is_some();
        let info = remote.as_ref().map(|(f, _)| RemoteFiles::of(f));
        self.files.remote = remote;
        if had || info.is_some() {
            (self.emit)(Event::RemoteFiles(info.unwrap_or_default()));
        }
    }

    /// 在新内容通告时撤下上传，不等数据回复（回复可能晚于下一次本机上传）。
    fn remote_copied(&mut self) {
        if self.files.current.is_some() {
            self.files.replace_upload();
            self.files.report(&mut self.emit);
        }
        self.set_remote(None);
    }

    /// 能不能用剪贴板传文件。
    fn files_ready(&mut self) -> Result<(), Msg> {
        match self.cliprdr().map(|c| c.is_ready()) {
            None => Err(msg!(
                "err.rdp.clipboardOff",
                "这个连接没有开启共享剪贴板，不能复制粘贴传文件，可以在连接设置里打开"
            )),
            Some(false) => Err(msg!(
                "err.rdp.clipboardNotReady",
                "剪贴板还没准备好，请稍后再试"
            )),
            Some(true) if !self.files.supported => Err(msg!(
                "err.rdp.filesUnsupported",
                "远程桌面不支持复制粘贴传文件"
            )),
            Some(true) => Ok(()),
        }
    }

    fn download_busy(&self) -> Option<Msg> {
        (self.files.download.is_some() || self.files.waiting.is_some()).then(|| {
            msg!(
                "err.rdp.downloadBusy",
                "正在下载远程复制的文件，请等下载完成或取消后再试"
            )
        })
    }

    async fn upload(&mut self, mut up: Upload) -> Result<Result<TransferStatus, Msg>, End> {
        if let Err(e) = self.files_ready() {
            return Ok(Err(e));
        }
        // 上传会让出剪贴板，正在下载的文件就读不到了。
        if let Some(e) = self.download_busy() {
            return Ok(Err(e));
        }
        up.id = self.files.new_id();
        self.files.replace_upload();
        let msgs = self
            .cliprdr()
            .map(|c| c.initiate_file_copy(up.descriptors()));
        if let Some(Err(e)) = &msgs {
            return Ok(Err(msg!(
                "err.rdp.uploadFailed",
                "无法把文件放到远程剪贴板"
            )
            .with_cause(e)));
        }
        self.svc(msgs).await?;
        self.set_remote(None);
        let status = up.status();
        self.files.current = Some(up.id);
        self.files.uploads.insert(up.id, up);
        Ok(Ok(status))
    }

    async fn download(&mut self, dir: PathBuf, reply: Reply) -> Result<(), End> {
        if let Err(e) = self.files_ready() {
            let _ = reply.send(Err(e));
            return Ok(());
        }
        if let Some(e) = self.download_busy() {
            let _ = reply.send(Err(e));
            return Ok(());
        }
        if self.files.remote.is_none() && self.files.listing {
            self.files.waiting = Some((dir, reply));
            return Ok(());
        }
        let r = self.start_download(dir).await?;
        let _ = reply.send(r);
        Ok(())
    }

    async fn start_download(&mut self, dir: PathBuf) -> Result<Result<TransferStatus, Msg>, End> {
        let Some((files, lock)) = &self.files.remote else {
            return Ok(Err(no_remote_files()));
        };
        let d = Download::new(self.files.next_id + 1, dir, files, *lock);
        self.files.next_id = d.id;
        let status = d.status();
        self.files.download = Some(d);
        self.pump().await?;
        Ok(Ok(status))
    }

    /// 发出下载接下来要等的请求。
    async fn pump(&mut self) -> Result<(), End> {
        let Some(d) = &mut self.files.download else {
            return Ok(());
        };
        let next = &mut self.files.next_stream;
        let reqs = d.pump(&mut || {
            *next = next.wrapping_add(1);
            *next
        });
        if d.state().is_final() {
            self.files.changed.insert(d.id);
        }
        for r in reqs {
            let msgs = self.cliprdr().map(|c| c.request_file_contents(r));
            self.svc(msgs).await?;
        }
        Ok(())
    }

    /// 远程粘贴时读取上传的文件；带锁的请求按锁定时的那次上传读取。
    async fn serve(&mut self, req: FileContentsRequest) -> Result<(), End> {
        let id = req
            .data_id
            .and_then(|lock| self.files.locks.get(&lock).copied())
            .or(self.files.current);
        let resp = match id.and_then(|id| self.files.uploads.get_mut(&id)) {
            Some(u) => {
                self.files.changed.insert(u.id);
                u.serve(&req)
            }
            None => FileContentsResponse::new_error(req.stream_id),
        };
        let msgs = self.cliprdr().map(|c| c.submit_file_contents(resp));
        self.svc(msgs).await
    }

    async fn cancel_transfer(&mut self, id: u32) -> Result<(), End> {
        if let Some(d) = self.files.download.as_mut().filter(|d| d.id == id) {
            d.cancel();
            self.files.changed.insert(id);
        } else if let Some(u) = self.files.uploads.get_mut(&id) {
            u.cancel();
            self.files.changed.insert(id);
            // 撤下远程剪贴板里的文件，远程不会再粘贴出一半就失败的内容。
            if self.files.current == Some(id) {
                self.announce().await?;
            }
        }
        Ok(())
    }

    /// 定时处理：共享文件夹延后完成的操作、过期的剪贴板锁、传输进度。
    async fn tick(&mut self) -> Result<(), End> {
        if let Some(rdpdr) = self.stage.get_svc_processor_mut::<Rdpdr>() {
            let msgs = rdpdr
                .poll_deferred_messages()
                .map(SvcProcessorMessages::<Rdpdr>::new);
            self.svc(Some(msgs)).await?;
        }
        if self.lock_checked.elapsed() >= LOCK_CHECK_INTERVAL {
            self.lock_checked = Instant::now();
            let msgs = self.cliprdr().map(|c| c.drive_timeouts());
            self.svc(msgs).await?;
        }
        self.clipboard_events().await?;
        self.files.report(&mut self.emit);
        Ok(())
    }

    async fn svc<P: SvcProcessor + 'static>(
        &mut self,
        msgs: Option<PduResult<SvcProcessorMessages<P>>>,
    ) -> Result<(), End> {
        let Some(msgs) = msgs else { return Ok(()) };
        let msgs: Vec<SvcMessage> = match msgs {
            Ok(m) => m.into(),
            Err(e) => {
                warn!(err = %e, "虚拟通道消息编码失败");
                return Ok(());
            }
        };
        if msgs.is_empty() {
            return Ok(());
        }
        let msgs = SvcProcessorMessages::<P>::new(msgs);
        let frame = self
            .stage
            .process_svc_processor_messages(msgs)
            .map_err(|e| Some(protocol(e.report())))?;
        self.send(frame).await
    }

    async fn try_resize(&mut self) -> Result<(), End> {
        let Some((w, h, scale)) = self.pending_resize else {
            return Ok(());
        };
        if self.stage.display_control_ready() != Some(true) {
            return Ok(());
        }
        self.pending_resize = None;
        let (w, h) = MonitorLayoutEntry::adjust_display_size(w, h);
        if (w, h) == self.requested {
            return Ok(());
        }
        self.requested = (w, h);
        if let Some(r) = self.stage.encode_resize(w, h, Some(scale), None) {
            let frame = r.map_err(|e| Some(protocol(e.report())))?;
            self.send(frame).await?;
        }
        Ok(())
    }

    /// 服务器调整分辨率等情况下会重新走一遍激活流程。
    async fn reactivate(&mut self, seq: &mut ConnectionActivationSequence) -> Result<(), End> {
        let mut buf = WriteBuf::new();
        loop {
            let written = boxed(ironrdp_tokio::single_sequence_step_read(
                &mut self.framed,
                seq,
                &mut buf,
            ))
            .await
            .map_err(|e| Some(lost(e.report())))?;
            if let Some(n) = written.size() {
                let frame = buf.filled()[..n].to_vec();
                self.send(frame).await?;
            }
            if let ConnectionActivationState::Finalized {
                desktop_size,
                share_id,
                static_channel_chunk_size,
                enable_server_pointer,
                pointer_software_rendering,
                ..
            } = seq.connection_activation_state()
            {
                if !self.stage.reactivate(
                    seq.io_channel_id(),
                    seq.user_channel_id(),
                    share_id,
                    enable_server_pointer,
                    pointer_software_rendering,
                    static_channel_chunk_size,
                ) {
                    return Err(Some(protocol("invalid static channel chunk size")));
                }
                self.image =
                    DecodedImage::new(PixelFormat::RgbA32, desktop_size.width, desktop_size.height);
                self.size = (0, 0);
                return Ok(());
            }
        }
    }

    async fn command(&mut self, cmd: Command) -> Result<(), End> {
        match cmd {
            Command::Input(events) => self.apply(operations(&events)).await,
            Command::CtrlAltDel => self.apply(ctrl_alt_del()).await,
            Command::ReleaseAll => self.release_all().await,
            Command::Resize {
                width,
                height,
                scale,
            } => {
                self.pending_resize = Some((width, height, scale));
                self.try_resize().await
            }
            Command::Clipboard(text, done) => {
                if self.local_text.as_deref() == Some(text.as_str()) {
                    return Ok(());
                }
                self.local_text = Some(text);
                // 未就绪时由 Announce 或 Ready 带上，提前发会打乱初始化顺序。
                if !self.cliprdr().is_some_and(|c| c.is_ready()) {
                    return Ok(());
                }
                self.announcing.push(done);
                self.announce().await
            }
            Command::Upload(up, reply) => {
                let r = self.upload(up).await?;
                let _ = reply.send(r);
                Ok(())
            }
            Command::Download(dir, reply) => self.download(dir, reply).await,
            Command::Cancel(id) => self.cancel_transfer(id).await,
        }
    }

    async fn shutdown(&mut self) {
        if let Ok(outputs) = self.stage.graceful_shutdown() {
            for out in outputs {
                if let ActiveStageOutput::ResponseFrame(f) = out {
                    let _ = self.framed.write_all(&f).await;
                }
            }
        }
    }
}

fn terminated(reason: GracefulDisconnectReason) -> End {
    match reason {
        GracefulDisconnectReason::UserInitiated => None,
        GracefulDisconnectReason::ServerInitiated => {
            Some(msg!("err.rdp.serverClosed", "服务器关闭了远程桌面连接"))
        }
        GracefulDisconnectReason::Other(desc) => {
            Some(msg!("err.rdp.sessionEnded", "远程会话已结束").with_cause(desc))
        }
    }
}

/// 运行会话直到结束：转发服务器画面、本地输入和剪贴板。返回结束原因，本地关闭时为 None。
pub async fn run(
    conn: Connected,
    mut commands: mpsc::UnboundedReceiver<Command>,
    emit: impl FnMut(Event) + Send,
    frames: Arc<Frames>,
    cancel: CancellationToken,
) -> Option<Msg> {
    let Connected {
        framed,
        result,
        clipboard,
        ..
    } = conn;
    let size = result.desktop_size;
    let stage = ActiveStageBuilder {
        static_channels: result.static_channels,
        user_channel_id: result.user_channel_id,
        io_channel_id: result.io_channel_id,
        message_channel_id: result.message_channel_id,
        share_id: result.share_id,
        compression_type: result.compression_type,
        enable_server_pointer: result.enable_server_pointer,
        pointer_software_rendering: result.pointer_software_rendering,
    }
    .build();
    let mut s = Session {
        framed,
        stage,
        activation: result.activation_factory,
        image: DecodedImage::new(PixelFormat::RgbA32, size.width, size.height),
        input: Database::new(),
        dirty: Dirty::default(),
        size: (0, 0),
        frames: frames.clone(),
        emit,
        clipboard,
        local_text: None,
        announcing: Vec::new(),
        pending_resize: None,
        requested: (size.width.into(), size.height.into()),
        files: Files::default(),
        lock_checked: Instant::now(),
        #[cfg(debug_assertions)]
        stats: FrameStats::default(),
    };
    let mut tick = tokio::time::interval(TICK_INTERVAL);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);

    loop {
        s.check_size();
        let flush_at = s.dirty.since.map(|t| t + FLUSH_INTERVAL);
        let busy = frames.full();
        let r: Result<(), End> = tokio::select! {
            _ = cancel.cancelled() => {
                s.shutdown().await;
                return None;
            }
            r = boxed(s.framed.read_pdu()) => match r {
                Err(e) => Err(Some(lost(e))),
                Ok((action, payload)) => {
                    let at = s.framed.last_read_at();
                    match s.stage.process(&mut s.image, action, &payload, at) {
                        Err(e) => Err(Some(protocol(e.report()))),
                        Ok(outputs) => {
                            let mut r = s.outputs(outputs).await;
                            if r.is_ok() {
                                r = s.clipboard_events().await;
                            }
                            if r.is_ok() {
                                r = s.try_resize().await;
                            }
                            r
                        }
                    }
                }
            },
            cmd = commands.recv() => match cmd {
                Some(cmd) => match s.command(cmd).await {
                    Ok(()) => s.clipboard_events().await,
                    err => err,
                },
                None => {
                    s.shutdown().await;
                    return None;
                }
            },
            _ = tick.tick() => s.tick().await,
            _ = tokio::time::sleep_until(flush_at.unwrap_or_else(Instant::now)), if flush_at.is_some() && !busy => {
                s.flush();
                Ok(())
            }
            _ = frames.taken.notified(), if busy => Ok(()),
        };
        if let Err(end) = r {
            if end.is_none() {
                s.shutdown().await;
            }
            return end;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: u16, y: u16, w: u16, h: u16) -> Rect {
        Rect { x, y, w, h }
    }

    fn clipboard_upload(files: &mut Files) -> u32 {
        let mut up =
            Upload::scan(&[PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml")]).unwrap();
        let id = files.new_id();
        up.id = id;
        files.current = Some(id);
        files.uploads.insert(id, up);
        id
    }

    #[test]
    fn replacing_clipboard_cancels_waiting_upload_once() {
        let mut files = Files::default();
        let id = clipboard_upload(&mut files);
        let mut events = Vec::new();
        for _ in 0..2 {
            files.replace_upload();
            files.report(&mut |e| events.push(e));
        }
        assert_eq!(files.current, None);
        assert!(files.uploads.is_empty());
        assert!(matches!(
            events.as_slice(),
            [Event::Transfer(t)] if t.id == id && t.state == State::Cancelled
        ));
    }

    #[test]
    fn replacing_clipboard_keeps_locked_paste_until_unlock() {
        let mut files = Files::default();
        let id = clipboard_upload(&mut files);
        files.locks.insert(7, id);
        let mut req = FileContentsRequest {
            stream_id: 1,
            index: 0,
            flags: ironrdp_cliprdr::pdu::FileContentsFlags::RANGE,
            position: 0,
            requested_size: 1,
            data_id: Some(7),
        };
        assert!(!files.uploads.get_mut(&id).unwrap().serve(&req).is_error());
        files.replace_upload();
        files.report(&mut |_| panic!("仍有锁，不能取消"));
        assert_eq!(files.current, None);
        assert_eq!(files.uploads[&id].state(), State::Running);
        req.position = 1;
        assert!(!files.uploads.get_mut(&id).unwrap().serve(&req).is_error());
        files.locks.remove(&7);
        let mut events = Vec::new();
        files.report(&mut |e| events.push(e));
        assert!(files.uploads.is_empty());
        assert!(matches!(
            events.as_slice(),
            [Event::Transfer(t)] if t.id == id && t.state == State::Cancelled && t.done == 2
        ));
    }

    #[test]
    fn clip_rect() {
        let r = InclusiveRectangle {
            left: 10,
            top: 10,
            right: 2000,
            bottom: 19,
        };
        assert_eq!(Rect::clip(&r, 100, 100), Some(rect(10, 10, 90, 10)));
        let out = InclusiveRectangle {
            left: 100,
            top: 0,
            right: 120,
            bottom: 5,
        };
        assert_eq!(Rect::clip(&out, 100, 100), None);
    }

    #[test]
    fn dirty_merges() {
        let mut d = Dirty::default();
        d.add(rect(0, 0, 10, 10));
        d.add(rect(2, 2, 3, 3));
        assert_eq!(d.rects.len(), 1, "被包含的区域不重复记录");
        d.add(rect(90, 90, 10, 10));
        assert_eq!(d.take().len(), 2, "相距很远的两块分开发送");
        assert!(d.since.is_none());

        d.add(rect(0, 0, 10, 10));
        d.add(rect(10, 0, 10, 10));
        assert_eq!(d.take(), vec![rect(0, 0, 20, 10)], "相邻的小块合并");

        for i in 0..=MAX_RECTS as u16 {
            d.add(rect(i * 3, 0, 1, 1));
        }
        assert_eq!(d.rects.len(), 1);
    }

    #[test]
    fn frame_layout() {
        let image = DecodedImage::new(PixelFormat::RgbA32, 4, 2);
        let msg = encode_frame(&image, &[rect(1, 0, 2, 2)]);
        assert_eq!(&msg[0..6], &[4, 0, 2, 0, 1, 0]);
        assert_eq!(&msg[6..14], &[1, 0, 0, 0, 2, 0, 2, 0]);
        assert_eq!(msg.len(), 6 + 8 + 2 * 2 * 4);
        assert!(msg[14..].chunks(4).all(|px| px[3] == 0xFF));
    }

    #[test]
    fn clipboard_newlines() {
        assert_eq!(
            to_crlf("a\nb\r\nc\n"),
            "a\r\nb\r\nc\r\n",
            "已有的 CRLF 不重复加"
        );
        assert_eq!(to_lf("a\r\nb\nc\r"), "a\nb\nc\r");
        assert_eq!(to_lf(&to_crlf("x\n\ny")), "x\n\ny");
    }

    #[tokio::test]
    async fn frames_mailbox() {
        let f = Arc::new(Frames::default());
        assert!(!f.full());
        let waiter = tokio::spawn({
            let f = f.clone();
            async move { f.next().await }
        });
        tokio::task::yield_now().await;
        f.put(vec![1]);
        assert_eq!(waiter.await.unwrap(), vec![1], "先等后放也能取到");
        assert!(!f.full());

        f.put(vec![2]);
        assert!(f.full(), "取走之前会话不再编码新画面");
        assert_eq!(f.next().await, vec![2]);
        assert!(!f.full());
    }
}
