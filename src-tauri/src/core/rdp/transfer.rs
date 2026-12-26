//! 复制粘贴传文件。上传：把本机文件放到远程剪贴板，远程粘贴时由服务器按块读取；
//! 下载：取回远程复制的文件列表，按块请求内容写到本机。这里只管文件和进度，
//! 剪贴板通道上的收发由会话负责。

use std::collections::HashMap;
use std::fs::{self, File, Metadata};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ironrdp_cliprdr::pdu::{
    ClipboardFileAttributes, FileContentsFlags, FileContentsRequest, FileContentsResponse,
    FileDescriptor, MAX_FILE_COUNT,
};
use serde::Serialize;

use crate::i18n::Msg;

/// 协议里一个文件名（含相对路径）最多的 UTF-16 字符数，不含结尾的 0。
const MAX_WIRE_NAME: usize = 259;
/// 下载时每次请求的字节数。
const CHUNK: u32 = 256 * 1024;
/// 下载时同时在等回复的请求数，网络延迟高时也能跑满带宽。
const WINDOW: usize = 8;
/// 上传时一次最多读这么多字节，服务器要得再多也只给这么多。
const MAX_READ: u32 = 4 * 1024 * 1024;
/// FILETIME（1601 年起的 100 纳秒数）和 Unix 时间相差的秒数。
const FILETIME_UNIX_DIFF: u64 = 11_644_473_600;
/// Windows 文件名里不能出现的字符；含有这些字符的文件远程粘贴时会失败，上传时跳过。
const INVALID_CHARS: &[char] = &['<', '>', ':', '"', '/', '\\', '|', '?', '*'];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Direction {
    Upload,
    Download,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum State {
    /// 上传的文件已放到远程剪贴板，等远程粘贴。
    Waiting,
    Running,
    Done,
    Failed,
    Cancelled,
}

impl State {
    pub fn is_final(self) -> bool {
        matches!(self, State::Done | State::Failed | State::Cancelled)
    }
}

/// 推给前端的传输进度。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TransferStatus {
    pub id: u32,
    pub direction: Direction,
    /// 第一项的名字。
    pub name: String,
    /// 选中的项数，文件夹算一项。
    pub items: u32,
    pub done: u64,
    pub total: u64,
    pub state: State,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<Msg>,
    /// 下载到的本机文件夹。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dir: Option<String>,
}

/// 远程剪贴板里的文件概况；items 为 0 表示没有文件。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteFiles {
    pub items: u32,
    pub name: String,
    pub bytes: u64,
}

impl RemoteFiles {
    pub fn of(files: &[FileDescriptor]) -> Self {
        let (items, name) = top_level(files);
        RemoteFiles {
            items,
            name,
            bytes: files
                .iter()
                .filter(|f| !is_dir(f))
                .filter_map(|f| f.file_size)
                .sum(),
        }
    }
}

fn is_dir(f: &FileDescriptor) -> bool {
    f.attributes
        .is_some_and(|a| a.contains(ClipboardFileAttributes::DIRECTORY))
}

/// 顶层的项数和第一项的名字。
fn top_level(files: &[FileDescriptor]) -> (u32, String) {
    let mut top = files
        .iter()
        .filter(|f| f.relative_path.as_deref().is_none_or(str::is_empty));
    let name = top.next().map(|f| f.name.clone()).unwrap_or_default();
    let items = if name.is_empty() {
        0
    } else {
        1 + top.count() as u32
    };
    (items, name)
}

fn to_filetime(t: SystemTime) -> Option<u64> {
    let d = t.duration_since(UNIX_EPOCH).ok()?;
    (d.as_secs() + FILETIME_UNIX_DIFF)
        .checked_mul(10_000_000)?
        .checked_add(u64::from(d.subsec_nanos() / 100))
}

fn from_filetime(ft: u64) -> Option<SystemTime> {
    let secs = (ft / 10_000_000).checked_sub(FILETIME_UNIX_DIFF)?;
    let nanos = (ft % 10_000_000) as u32 * 100;
    UNIX_EPOCH.checked_add(Duration::new(secs, nanos))
}

fn read_failed(path: &Path, e: impl std::fmt::Display) -> Msg {
    let path = path.display().to_string();
    msg!("err.rdp.readLocal", "读取 {path} 失败", path).with_cause(e)
}

fn write_failed(path: &Path, e: impl std::fmt::Display) -> Msg {
    let path = path.display().to_string();
    msg!("err.rdp.writeLocal", "写入 {path} 失败", path).with_cause(e)
}

/// 远程剪贴板里的文件名能不能原样用在 Windows 上，也就是远程能不能粘贴出来。
fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && !name.contains(INVALID_CHARS)
        && !name.chars().any(char::is_control)
        && !name.ends_with(['.', ' '])
}

/// 要上传的一项本机文件或文件夹，和文件列表里的一项一一对应。
#[derive(Debug)]
struct Entry {
    path: PathBuf,
    size: u64,
    dir: bool,
}

/// 一次上传：交给远程剪贴板的文件列表，以及远程粘贴时读取的本机文件。
#[derive(Debug)]
pub struct Upload {
    pub id: u32,
    files: Vec<FileDescriptor>,
    entries: Vec<Entry>,
    /// 名字远程不支持、路径太长或者不是普通文件，没有放进列表的项数。
    pub skipped: u32,
    name: String,
    items: u32,
    total: u64,
    /// 每个文件已经读出的字节数，重复读取不超过文件大小。
    served: Vec<u64>,
    done: u64,
    started: bool,
    error: Option<Msg>,
    cancelled: bool,
    open: Option<(usize, File)>,
}

impl Upload {
    /// 扫描要上传的文件和文件夹（文件夹连同里面的内容）。会读磁盘，在阻塞线程里调用。
    pub fn scan(paths: &[PathBuf]) -> Result<Upload, Msg> {
        let mut up = Upload {
            id: 0,
            files: Vec::new(),
            entries: Vec::new(),
            skipped: 0,
            name: String::new(),
            items: 0,
            total: 0,
            served: Vec::new(),
            done: 0,
            started: false,
            error: None,
            cancelled: false,
            open: None,
        };
        for p in paths {
            let meta = fs::metadata(p).map_err(|e| read_failed(p, e))?;
            let name = p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            up.add(p, name, None, &meta)?;
        }
        if up.entries.is_empty() {
            return Err(msg!(
                "err.rdp.nothingToUpload",
                "没有可以上传的文件：文件名含有远程不支持的字符，或者路径太长"
            ));
        }
        (up.items, up.name) = top_level(&up.files);
        up.served = vec![0; up.entries.len()];
        Ok(up)
    }

    fn add(
        &mut self,
        path: &Path,
        name: String,
        parent: Option<&str>,
        meta: &Metadata,
    ) -> Result<(), Msg> {
        let wire = match parent {
            Some(p) => format!("{p}\\{name}"),
            None => name.clone(),
        };
        if !valid_name(&name) || wire.encode_utf16().count() > MAX_WIRE_NAME {
            self.skipped += 1;
            return Ok(());
        }
        if self.entries.len() >= MAX_FILE_COUNT {
            let max = MAX_FILE_COUNT;
            return Err(msg!(
                "err.rdp.tooManyFiles",
                "文件太多，一次最多传 {max} 个",
                max
            ));
        }
        let mut d = FileDescriptor::new(name);
        if let Some(p) = parent {
            d = d.with_relative_path(p);
        }
        if let Some(t) = meta.modified().ok().and_then(to_filetime) {
            d = d.with_last_write_time(t);
        }
        if meta.is_file() {
            let size = meta.len();
            self.total += size;
            self.files.push(
                d.with_attributes(ClipboardFileAttributes::ARCHIVE)
                    .with_file_size(size),
            );
            self.entries.push(Entry {
                path: path.to_path_buf(),
                size,
                dir: false,
            });
            return Ok(());
        }
        if !meta.is_dir() {
            self.skipped += 1;
            return Ok(());
        }
        self.files
            .push(d.with_attributes(ClipboardFileAttributes::DIRECTORY));
        self.entries.push(Entry {
            path: path.to_path_buf(),
            size: 0,
            dir: true,
        });
        let mut children = fs::read_dir(path)
            .and_then(|it| it.collect::<io::Result<Vec<_>>>())
            .map_err(|e| read_failed(path, e))?;
        children.sort_by_key(|c| c.file_name());
        for c in children {
            let cp = c.path();
            let ty = c.file_type().map_err(|e| read_failed(&cp, e))?;
            // 不跟随指向文件夹的符号链接，避免绕回上层无限展开。
            let meta = if ty.is_symlink() {
                match fs::metadata(&cp) {
                    Ok(m) if m.is_file() => m,
                    _ => {
                        self.skipped += 1;
                        continue;
                    }
                }
            } else {
                c.metadata().map_err(|e| read_failed(&cp, e))?
            };
            self.add(
                &cp,
                c.file_name().to_string_lossy().into_owned(),
                Some(&wire),
                &meta,
            )?;
        }
        Ok(())
    }

    /// 交给远程剪贴板的文件列表，顺序和读取时的序号一致。
    pub fn descriptors(&self) -> Vec<FileDescriptor> {
        self.files.clone()
    }

    /// 远程接受了文件列表。只有文件夹时远程粘贴不会再来读取，这时就算完成；返回状态有没有变。
    pub fn accepted(&mut self) -> bool {
        if self.state() != State::Waiting || !self.entries.iter().all(|e| e.dir) {
            return false;
        }
        self.started = true;
        true
    }

    pub fn cancel(&mut self) {
        self.cancelled = true;
        self.open = None;
    }

    pub fn fail(&mut self, error: Msg) {
        self.error.get_or_insert(error);
        self.open = None;
    }

    pub fn state(&self) -> State {
        if self.cancelled {
            State::Cancelled
        } else if self.error.is_some() {
            State::Failed
        } else if self.started && self.done >= self.total {
            State::Done
        } else if self.started {
            State::Running
        } else {
            State::Waiting
        }
    }

    pub fn status(&self) -> TransferStatus {
        TransferStatus {
            id: self.id,
            direction: Direction::Upload,
            name: self.name.clone(),
            items: self.items,
            done: self.done,
            total: self.total,
            state: self.state(),
            error: self.error.clone(),
            dir: None,
        }
    }

    /// 回复远程读取文件的请求。
    pub fn serve(&mut self, req: &FileContentsRequest) -> FileContentsResponse<'static> {
        let fail = FileContentsResponse::new_error(req.stream_id);
        if self.cancelled {
            return fail;
        }
        let Some(i) = usize::try_from(req.index)
            .ok()
            .filter(|i| *i < self.entries.len() && !self.entries[*i].dir)
        else {
            return fail;
        };
        self.started = true;
        if req.flags.contains(FileContentsFlags::SIZE) {
            return FileContentsResponse::new_size_response(req.stream_id, self.entries[i].size);
        }
        match self.read(i, req.position, req.requested_size.min(MAX_READ)) {
            Ok(data) => {
                let n = (data.len() as u64).min(self.entries[i].size - self.served[i]);
                self.served[i] += n;
                self.done += n;
                FileContentsResponse::new_data_response(req.stream_id, data)
            }
            Err(e) => {
                self.open = None;
                self.error = Some(read_failed(&self.entries[i].path, e));
                fail
            }
        }
    }

    fn read(&mut self, i: usize, pos: u64, len: u32) -> io::Result<Vec<u8>> {
        let file = match &mut self.open {
            Some((j, f)) if *j == i => f,
            slot => &mut slot.insert((i, File::open(&self.entries[i].path)?)).1,
        };
        file.seek(SeekFrom::Start(pos))?;
        let mut buf = Vec::with_capacity(len as usize);
        file.take(u64::from(len)).read_to_end(&mut buf)?;
        Ok(buf)
    }
}

/// 下载列表里的一项，和远程的文件列表一一对应。
#[derive(Debug)]
struct Item {
    path: PathBuf,
    name: String,
    size: Option<u64>,
    dir: bool,
    modified: Option<SystemTime>,
}

#[derive(Debug)]
struct Writing {
    index: usize,
    file: File,
    size: Option<u64>,
    /// 下一次从这里开始请求。
    offset: u64,
    written: u64,
    /// 远程少给了数据、需要补请求的区间。
    gaps: Vec<(u64, u32)>,
}

#[derive(Debug, Clone, Copy)]
enum Pending {
    Size,
    Range { offset: u64, len: u32 },
}

/// 一次下载：把远程复制的文件逐个按块取回，写到本机文件夹。同名文件会被覆盖。
#[derive(Debug)]
pub struct Download {
    pub id: u32,
    dir: PathBuf,
    items: Vec<Item>,
    lock: Option<u32>,
    next: usize,
    current: Option<Writing>,
    pending: HashMap<u32, Pending>,
    name: String,
    count: u32,
    total: u64,
    done: u64,
    state: State,
    error: Option<Msg>,
}

/// Windows 保留的设备名，带扩展名、扩展名前有空格时也算。
#[cfg(windows)]
fn is_device_name(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end_matches(' ');
    let port = stem
        .get(..3)
        .is_some_and(|p| p.eq_ignore_ascii_case("COM") || p.eq_ignore_ascii_case("LPT"));
    ironrdp_cliprdr::is_windows_device_name(stem)
        || ["CONIN$", "CONOUT$", "CLOCK$"]
            .iter()
            .any(|n| stem.eq_ignore_ascii_case(n))
        || port && matches!(&stem[3..], "¹" | "²" | "³")
}

/// 把远程给的一段路径变成本机可以安全使用的文件名。
/// Windows 上冒号会变成盘符或备用数据流，结尾的点和空格会被系统去掉，都要先处理再判断设备名。
fn local_component(c: &str) -> String {
    let bad = |c: char| {
        c.is_control() || matches!(c, '/' | '\\') || cfg!(windows) && INVALID_CHARS.contains(&c)
    };
    let mut s: String = c.chars().map(|c| if bad(c) { '_' } else { c }).collect();
    if cfg!(windows) {
        s.truncate(s.trim_end_matches([' ', '.']).len());
    }
    if s.is_empty() || s == "." || s == ".." {
        return "_".into();
    }
    #[cfg(windows)]
    if is_device_name(&s) {
        s.insert(0, '_');
    }
    s
}

/// path 是不是 dir 里面的路径，不含 `..`、盘符等会跳出去的部分。
fn is_inside(dir: &Path, path: &Path) -> bool {
    path != dir
        && path
            .strip_prefix(dir)
            .is_ok_and(|r| r.components().all(|c| matches!(c, Component::Normal(_))))
}

/// 给一次下载的每一项分配本机路径。不同的远程名字处理后可能变得相同，后来的加上序号，不互相覆盖。
#[derive(Default)]
struct LocalPaths {
    /// 远程文件夹路径对应的本机文件夹，里面的内容跟着文件夹一起改名。
    dirs: HashMap<String, PathBuf>,
    /// 已经分配的路径，以及再次重名时从几开始编号。
    used: HashMap<String, u32>,
}

impl LocalPaths {
    fn key(path: &Path) -> String {
        let s = path.to_string_lossy();
        // Windows 和 macOS 的文件名默认不分大小写。
        if cfg!(any(windows, target_os = "macos")) {
            s.to_lowercase()
        } else {
            s.into_owned()
        }
    }

    fn claim(&mut self, parent: &Path, remote: &str) -> PathBuf {
        let name = local_component(remote);
        let path = parent.join(&name);
        let key = Self::key(&path);
        let Some(mut n) = self.used.get(&key).copied() else {
            self.used.insert(key, 2);
            return path;
        };
        let (stem, ext) = match name.rfind('.') {
            Some(i) if i > 0 => name.split_at(i),
            _ => (name.as_str(), ""),
        };
        loop {
            let path = parent.join(format!("{stem} ({n}){ext}"));
            n += 1;
            let k = Self::key(&path);
            if !self.used.contains_key(&k) {
                self.used.insert(k, 2);
                self.used.insert(key, n);
                return path;
            }
        }
    }

    fn assign(&mut self, root: &Path, f: &FileDescriptor) -> PathBuf {
        let mut remote = String::new();
        let mut parent = root.to_path_buf();
        for c in f.relative_path.iter().flat_map(|r| r.split(['\\', '/'])) {
            if !c.is_empty() {
                parent = self.dir(&mut remote, &parent, c);
            }
        }
        let path = if is_dir(f) {
            self.dir(&mut remote, &parent, &f.name)
        } else {
            self.claim(&parent, &f.name)
        };
        if is_inside(root, &path) {
            path
        } else {
            self.claim(root, "_")
        }
    }

    /// remote 是上层的远程路径，返回时已接上 name。
    fn dir(&mut self, remote: &mut String, parent: &Path, name: &str) -> PathBuf {
        remote.push('\\');
        remote.push_str(name);
        if let Some(p) = self.dirs.get(remote) {
            return p.clone();
        }
        let path = self.claim(parent, name);
        self.dirs.insert(remote.clone(), path.clone());
        path
    }
}

impl Download {
    /// files 是远程复制的文件列表，lock 是对应的剪贴板锁，下载期间远程换了剪贴板也能继续。
    pub fn new(id: u32, dir: PathBuf, files: &[FileDescriptor], lock: Option<u32>) -> Self {
        let mut paths = LocalPaths::default();
        let items: Vec<Item> = files
            .iter()
            .map(|f| {
                let path = paths.assign(&dir, f);
                let dir = is_dir(f);
                Item {
                    path,
                    name: f.name.clone(),
                    size: if dir { Some(0) } else { f.file_size },
                    dir,
                    modified: f.last_write_time.and_then(from_filetime),
                }
            })
            .collect();
        let (count, name) = top_level(files);
        Download {
            id,
            dir,
            total: items.iter().filter_map(|i| i.size).sum(),
            items,
            lock,
            next: 0,
            current: None,
            pending: HashMap::new(),
            name,
            count,
            done: 0,
            state: State::Running,
            error: None,
        }
    }

    pub fn state(&self) -> State {
        self.state
    }

    pub fn status(&self) -> TransferStatus {
        TransferStatus {
            id: self.id,
            direction: Direction::Download,
            name: self.name.clone(),
            items: self.count,
            done: self.done,
            total: self.total,
            state: self.state,
            error: self.error.clone(),
            dir: Some(self.dir.display().to_string()),
        }
    }

    /// 结束下载并删除没写完的文件。
    fn stop(&mut self, state: State, error: Option<Msg>) {
        if self.state.is_final() {
            return;
        }
        self.state = state;
        self.error = error;
        self.pending.clear();
        if let Some(w) = self.current.take() {
            drop(w.file);
            let _ = fs::remove_file(&self.items[w.index].path);
        }
    }

    pub fn cancel(&mut self) {
        self.stop(State::Cancelled, None);
    }

    fn fail(&mut self, error: Msg) {
        self.stop(State::Failed, Some(error));
    }

    /// 发出接下来要等的请求，new_stream 分配请求号；全部写完时下载结束。
    pub fn pump(&mut self, new_stream: &mut dyn FnMut() -> u32) -> Vec<FileContentsRequest> {
        let mut out = Vec::new();
        while !self.state.is_final() {
            let Some(w) = &mut self.current else {
                if self.next >= self.items.len() {
                    self.state = State::Done;
                    break;
                }
                let index = self.next;
                self.next += 1;
                if let Err(e) = self.open(index) {
                    self.fail(e);
                    break;
                }
                if self.current.as_ref().is_some_and(|w| w.size.is_none()) {
                    let stream_id = new_stream();
                    self.pending.insert(stream_id, Pending::Size);
                    out.push(FileContentsRequest {
                        stream_id,
                        index: index as i32,
                        flags: FileContentsFlags::SIZE,
                        position: 0,
                        requested_size: 8,
                        data_id: self.lock,
                    });
                }
                continue;
            };
            let Some(size) = w.size else { break };
            if w.written >= size && self.pending.is_empty() {
                let w = self.current.take().expect("正在写的文件");
                if let Some(t) = self.items[w.index].modified {
                    let _ = w.file.set_modified(t);
                }
                continue;
            }
            while self.pending.len() < WINDOW {
                let (offset, len) = match w.gaps.pop() {
                    Some(gap) => gap,
                    None if w.offset < size => {
                        let len = (size - w.offset).min(u64::from(CHUNK)) as u32;
                        let at = w.offset;
                        w.offset += u64::from(len);
                        (at, len)
                    }
                    None => break,
                };
                let stream_id = new_stream();
                self.pending
                    .insert(stream_id, Pending::Range { offset, len });
                out.push(FileContentsRequest {
                    stream_id,
                    index: w.index as i32,
                    flags: FileContentsFlags::RANGE,
                    position: offset,
                    requested_size: len,
                    data_id: self.lock,
                });
            }
            break;
        }
        out
    }

    /// 文件夹直接建好；文件建好后放到 current 等着写入。
    fn open(&mut self, index: usize) -> Result<(), Msg> {
        let item = &self.items[index];
        if item.dir {
            return fs::create_dir_all(&item.path).map_err(|e| write_failed(&item.path, e));
        }
        if let Some(parent) = item.path.parent() {
            fs::create_dir_all(parent).map_err(|e| write_failed(parent, e))?;
        }
        let file = File::create(&item.path).map_err(|e| write_failed(&item.path, e))?;
        self.current = Some(Writing {
            index,
            file,
            size: item.size,
            offset: 0,
            written: 0,
            gaps: Vec::new(),
        });
        Ok(())
    }

    /// 处理一条回复，data 为 None 表示远程读取失败。返回这条回复是不是这次下载的。
    pub fn on_response(&mut self, stream_id: u32, data: Option<&[u8]>) -> bool {
        let Some(p) = self.pending.remove(&stream_id) else {
            return false;
        };
        if self.state.is_final() {
            return true;
        }
        let Some(w) = &mut self.current else {
            return true;
        };
        let name = self.items[w.index].name.clone();
        let remote_failed = || {
            msg!(
                "err.rdp.remoteReadFailed",
                "远程读取 {name} 失败，文件可能已被删除或正在被占用",
                name
            )
        };
        let Some(data) = data else {
            self.fail(remote_failed());
            return true;
        };
        match p {
            Pending::Size => match <[u8; 8]>::try_from(data) {
                Ok(b) => {
                    let size = u64::from_le_bytes(b);
                    w.size = Some(size);
                    self.total += size;
                }
                Err(_) => self.fail(remote_failed()),
            },
            Pending::Range { offset, len } => {
                if data.is_empty() || data.len() > len as usize {
                    self.fail(remote_failed());
                    return true;
                }
                let n = data.len() as u32;
                let written = w
                    .file
                    .seek(SeekFrom::Start(offset))
                    .and_then(|_| w.file.write_all(data));
                if let Err(e) = written {
                    let path = self.items[w.index].path.clone();
                    self.fail(write_failed(&path, e));
                    return true;
                }
                w.written += u64::from(n);
                self.done += u64::from(n);
                if n < len {
                    w.gaps.push((offset + u64::from(n), len - n));
                }
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("rain-term-transfer-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn range(
        stream_id: u32,
        index: i32,
        position: u64,
        requested_size: u32,
    ) -> FileContentsRequest {
        FileContentsRequest {
            stream_id,
            index,
            flags: FileContentsFlags::RANGE,
            position,
            requested_size,
            data_id: None,
        }
    }

    #[test]
    fn filetime_round_trip() {
        let t = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let ft = to_filetime(t).unwrap();
        assert_eq!(ft, (1_700_000_000 + FILETIME_UNIX_DIFF) * 10_000_000);
        assert_eq!(from_filetime(ft), Some(t));
        assert_eq!(from_filetime(0), None, "1970 年以前的时间不设置");
    }

    #[test]
    fn names_windows_can_create() {
        assert!(valid_name("报告 v2.txt"));
        for bad in ["", "a:b", "a?b", "a\\b", "end.", "end ", "tab\t"] {
            assert!(!valid_name(bad), "{bad:?}");
        }
    }

    #[test]
    fn scan_lists_folders_before_their_contents() {
        let dir = temp("scan");
        fs::create_dir_all(dir.join("docs/sub")).unwrap();
        fs::write(dir.join("docs/b.txt"), b"bb").unwrap();
        fs::write(dir.join("docs/sub/c.txt"), b"ccc").unwrap();
        fs::write(dir.join("a.txt"), b"a").unwrap();
        fs::write(dir.join("bad?.txt"), b"x").ok();
        let mut paths = vec![dir.join("docs"), dir.join("a.txt")];
        if dir.join("bad?.txt").exists() {
            paths.push(dir.join("bad?.txt"));
        }
        let up = Upload::scan(&paths).unwrap();
        let wire: Vec<String> = up
            .descriptors()
            .iter()
            .map(|d| match &d.relative_path {
                Some(p) => format!("{p}\\{}", d.name),
                None => d.name.clone(),
            })
            .collect();
        assert_eq!(
            wire,
            [
                "docs",
                "docs\\b.txt",
                "docs\\sub",
                "docs\\sub\\c.txt",
                "a.txt"
            ]
        );
        assert!(is_dir(&up.descriptors()[0]));
        assert_eq!(up.descriptors()[1].file_size, Some(2));
        assert_eq!(up.skipped, (paths.len() == 3) as u32);
        let s = up.status();
        assert_eq!(
            (s.items, s.name.as_str(), s.total, s.state),
            (2, "docs", 6, State::Waiting)
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn scan_rejects_only_invalid() {
        let dir = temp("empty");
        let long = dir.join("x".repeat(200));
        fs::create_dir_all(&long).unwrap();
        fs::write(long.join("y".repeat(100)), b"1").unwrap();
        let up = Upload::scan(std::slice::from_ref(&long)).unwrap();
        assert_eq!(
            (up.descriptors().len(), up.skipped),
            (1, 1),
            "超长路径的文件被跳过，文件夹保留"
        );
        let err = Upload::scan(&[dir.join("missing")]).unwrap_err();
        assert_eq!(err.i18n, "err.rdp.readLocal");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn serve_reads_ranges_and_tracks_progress() {
        let dir = temp("serve");
        fs::write(dir.join("f.bin"), b"0123456789").unwrap();
        let mut up = Upload::scan(&[dir.join("f.bin")]).unwrap();
        let size = up.serve(&FileContentsRequest {
            flags: FileContentsFlags::SIZE,
            requested_size: 8,
            ..range(1, 0, 0, 8)
        });
        assert_eq!(size.data(), 10u64.to_le_bytes());
        assert_eq!(up.state(), State::Running);
        assert_eq!(up.serve(&range(2, 0, 2, 4)).data(), b"2345");
        assert_eq!(up.serve(&range(3, 0, 6, 100)).data(), b"6789");
        assert_eq!(up.status().done, 8, "没读过的开头不算");
        assert_eq!(up.serve(&range(4, 0, 0, 2)).data(), b"01");
        assert_eq!(up.state(), State::Done);
        assert_eq!(up.serve(&range(9, 0, 0, 10)).data(), b"0123456789");
        assert_eq!(up.status().done, 10, "再次粘贴时进度不超过文件大小");
        assert!(up.serve(&range(5, 3, 0, 2)).is_error(), "序号越界");
        up.cancel();
        assert!(up.serve(&range(6, 0, 0, 2)).is_error());
        assert_eq!(up.state(), State::Cancelled);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// 模拟远程：按请求从 files 里取数据。
    fn answer(files: &[&[u8]], r: &FileContentsRequest) -> Vec<u8> {
        let data = files[r.index as usize];
        if r.flags.contains(FileContentsFlags::SIZE) {
            return (data.len() as u64).to_le_bytes().to_vec();
        }
        let start = r.position as usize;
        data[start..(start + r.requested_size as usize).min(data.len())].to_vec()
    }

    #[test]
    fn download_writes_tree_and_cleans_up_on_failure() {
        let dir = temp("download");
        let big = vec![7u8; CHUNK as usize * 2 + 5];
        let files = vec![
            FileDescriptor::new("docs").with_attributes(ClipboardFileAttributes::DIRECTORY),
            FileDescriptor::new("a.txt")
                .with_relative_path("docs")
                .with_file_size(3),
            FileDescriptor::new("big.bin").with_file_size(big.len() as u64),
            FileDescriptor::new("nosize.txt"),
        ];
        let content: [&[u8]; 4] = [b"", b"abc", &big, b"hello"];
        let mut d = Download::new(1, dir.clone(), &files, Some(9));
        let mut next = 0;
        let mut stream = || {
            next += 1;
            next
        };
        let mut rounds = 0;
        loop {
            let reqs = d.pump(&mut stream);
            if reqs.is_empty() {
                break;
            }
            assert!(reqs.len() <= WINDOW && reqs.iter().all(|r| r.data_id == Some(9)));
            for r in reqs.iter().rev() {
                assert!(d.on_response(r.stream_id, Some(&answer(&content, r))));
            }
            rounds += 1;
        }
        assert_eq!(d.state(), State::Done);
        assert!(rounds >= 3);
        assert_eq!(fs::read(dir.join("docs").join("a.txt")).unwrap(), b"abc");
        assert_eq!(fs::read(dir.join("big.bin")).unwrap(), big);
        assert_eq!(fs::read(dir.join("nosize.txt")).unwrap(), b"hello");
        let s = d.status();
        assert_eq!(
            (s.items, s.done, s.total),
            (3, s.total, 3 + big.len() as u64 + 5)
        );
        assert!(!d.on_response(999, None), "不是这次下载的回复");

        let mut d = Download::new(2, dir.clone(), &files[2..3], None);
        let reqs = d.pump(&mut stream);
        assert!(d.on_response(reqs[0].stream_id, None));
        assert_eq!(d.state(), State::Failed);
        assert_eq!(d.status().error.unwrap().i18n, "err.rdp.remoteReadFailed");
        assert!(!dir.join("big.bin").exists(), "没写完的文件被删掉");
        assert!(d.pump(&mut stream).is_empty());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn download_retries_short_reads() {
        let dir = temp("short");
        let files = [FileDescriptor::new("f.txt").with_file_size(6)];
        let mut d = Download::new(1, dir.clone(), &files, None);
        let mut next = 0;
        let mut stream = || {
            next += 1;
            next
        };
        let r = d.pump(&mut stream);
        assert_eq!(r.len(), 1);
        d.on_response(r[0].stream_id, Some(b"abc"));
        let r = d.pump(&mut stream);
        assert_eq!((r[0].position, r[0].requested_size), (3, 3));
        d.on_response(r[0].stream_id, Some(b"def"));
        assert!(d.pump(&mut stream).is_empty());
        assert_eq!(d.state(), State::Done);
        assert_eq!(fs::read(dir.join("f.txt")).unwrap(), b"abcdef");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn remote_names_stay_inside_target() {
        assert_eq!(local_component(".."), "_");
        #[cfg(windows)]
        assert_eq!(local_component("CON"), "_CON");
        let files = [FileDescriptor::new("x").with_relative_path("a\\..\\b")];
        let d = Download::new(1, PathBuf::from("base"), &files, None);
        assert_eq!(
            d.items[0].path,
            Path::new("base").join("a").join("_").join("b").join("x")
        );
        assert_eq!(RemoteFiles::of(&files).items, 0, "没有顶层项");
    }

    #[test]
    fn unsafe_names_are_cleaned() {
        assert_eq!(local_component("报告 v2.txt"), "报告 v2.txt");
        assert_eq!(local_component(".gitignore"), ".gitignore");
        assert_eq!(local_component("a\\b/c\0d"), "a_b_c_d");
        #[cfg(windows)]
        for (remote, local) in [
            ("C:x.dll", "C_x.dll"),
            ("C:", "C_"),
            ("a.txt:hidden", "a.txt_hidden"),
            ("10:30 log.txt", "10_30 log.txt"),
            ("name. .", "name"),
            (".. ", "_"),
            ("...", "_"),
            ("NUL.", "_NUL"),
            ("con .txt", "_con .txt"),
            ("Com1.log", "_Com1.log"),
            ("COM¹", "_COM¹"),
            ("conin$", "_conin$"),
            ("COMMON", "COMMON"),
            ("日志", "日志"),
        ] {
            assert_eq!(local_component(remote), local, "{remote:?}");
        }

        let base = Path::new("base");
        let evil = [
            "C:x.dll",
            "..",
            "C:\\x",
            "\\\\srv\\share",
            "a/../../x",
            "NUL",
        ];
        let files: Vec<_> = evil
            .iter()
            .flat_map(|n| {
                [
                    FileDescriptor::new(*n),
                    FileDescriptor::new("f").with_relative_path(*n),
                ]
            })
            .collect();
        let d = Download::new(1, base.into(), &files, None);
        assert!(
            d.items.iter().all(|i| is_inside(base, &i.path)),
            "{:?}",
            d.items
        );
        assert!(!is_inside(base, base));
        assert!(!is_inside(base, &base.join("..").join("x")));
        assert!(!is_inside(base, Path::new("other")));
    }

    #[test]
    fn same_local_names_do_not_overwrite() {
        let folder =
            |n: &str| FileDescriptor::new(n).with_attributes(ClipboardFileAttributes::DIRECTORY);
        let files = [
            FileDescriptor::new("a\u{1}b.txt"),
            FileDescriptor::new("a\u{2}b.txt"),
            FileDescriptor::new("a_b (2).txt"),
            folder("d\u{1}"),
            FileDescriptor::new("x").with_relative_path("d\u{1}"),
            folder("d\u{2}"),
            FileDescriptor::new("x").with_relative_path("d\u{2}"),
            FileDescriptor::new("y").with_relative_path("d\u{1}"),
        ];
        let d = Download::new(1, PathBuf::from("base"), &files, None);
        let paths: Vec<_> = d
            .items
            .iter()
            .map(|i| {
                i.path
                    .strip_prefix("base")
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect();
        assert_eq!(
            paths,
            [
                "a_b.txt",
                "a_b (2).txt",
                "a_b (2) (2).txt",
                "d_",
                "d_/x",
                "d_ (2)",
                "d_ (2)/x",
                "d_/y"
            ]
        );
    }

    #[test]
    fn folder_only_upload_finishes_when_accepted() {
        let dir = temp("folders");
        fs::create_dir_all(dir.join("empty/sub")).unwrap();
        let mut up = Upload::scan(&[dir.join("empty")]).unwrap();
        assert_eq!(up.state(), State::Waiting);
        assert!(up.accepted());
        assert_eq!(up.state(), State::Done);
        assert!(!up.accepted());

        fs::write(dir.join("empty/sub/f.txt"), b"").unwrap();
        let mut up = Upload::scan(&[dir.join("empty")]).unwrap();
        assert!(!up.accepted());
        assert_eq!(up.state(), State::Waiting, "有文件时等远程来读");
        fs::remove_dir_all(&dir).unwrap();
    }
}
