//! 测试服务器的 SFTP 子系统：远程的 / 映射到本地临时目录，主目录是 /home/tester。不支持符号链接。

use std::collections::HashMap;
use std::fs::{self, File as LocalFile, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use russh_sftp::extensions::{POSIX_RENAME, PosixRenameExtension};
use russh_sftp::protocol::{
    Attrs, Data, File, FileAttributes, Handle, Name, OpenFlags, Packet, SftpHandle, Status,
    StatusCode, Version,
};

pub const HOME: &str = "/home/tester";

/// 服务器怎样处理修改文件大小的请求。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SetSize {
    #[default]
    Works,
    Fails,
    /// 回复成功但不改。
    Ignored,
}

/// 模拟的故障，按测试服务器的根目录区分，见 [`faults`]。
#[derive(Default)]
pub struct Faults {
    pub no_mtime: AtomicBool,
    pub no_replace: AtomicBool,
    /// 在打开临时文件的瞬间，模拟同一路径已经由其他程序创建。
    pub collide_temp: AtomicBool,
    /// 每个打开文件的请求额外等待的毫秒数。
    pub open_delay_ms: AtomicU64,
    /// 打开这个文件名来写时回复没有权限。
    pub deny_open: Mutex<Option<String>>,
    /// 依次对应之后的每个写请求，为 true 时失败；取完后都正常。
    pub fail_writes: Mutex<Vec<bool>>,
    pub set_size: Mutex<SetSize>,
    /// 正在打开的文件数，以及出现过的最大值。
    pub open_files: AtomicUsize,
    pub max_open_files: AtomicUsize,
}

static FAULTS: LazyLock<Mutex<HashMap<PathBuf, Arc<Faults>>>> = LazyLock::new(Mutex::default);

/// 根目录是 root 的测试服务器的故障设置。
pub fn faults(root: &Path) -> Arc<Faults> {
    FAULTS
        .lock()
        .unwrap()
        .entry(root.to_path_buf())
        .or_default()
        .clone()
}

enum Opened {
    File(LocalFile),
    Dir(Vec<File>),
}

pub struct FakeFs {
    pub root: PathBuf,
    /// 每个读写和读目录请求额外等待的毫秒数，用来把传输和遍历拖慢到能中途取消。
    pub delay_ms: Arc<AtomicU64>,
    faults: Arc<Faults>,
    handles: HashMap<Vec<u8>, Opened>,
    next: u64,
}

impl FakeFs {
    pub fn new(root: PathBuf, delay_ms: Arc<AtomicU64>) -> FakeFs {
        FakeFs {
            faults: faults(&root),
            root,
            delay_ms,
            handles: HashMap::new(),
            next: 0,
        }
    }

    /// 规范化远程路径：相对路径基于主目录，处理 . 和 ..。
    fn normalize(path: &str) -> Vec<String> {
        let full = if path.starts_with('/') {
            path.to_string()
        } else {
            format!("{HOME}/{path}")
        };
        let mut parts: Vec<String> = Vec::new();
        for c in full.split('/') {
            match c {
                "" | "." => {}
                ".." => drop(parts.pop()),
                c => parts.push(c.to_string()),
            }
        }
        parts
    }

    fn local(&self, path: &str) -> PathBuf {
        let mut p = self.root.clone();
        p.extend(Self::normalize(path));
        p
    }

    fn add(&mut self, h: Opened) -> SftpHandle {
        self.next += 1;
        let id = self.next.to_string().into_bytes();
        self.handles.insert(id.clone(), h);
        id.into()
    }

    async fn slow(&self) {
        let ms = self.delay_ms.load(Ordering::SeqCst);
        if ms > 0 {
            tokio::time::sleep(Duration::from_millis(ms)).await;
        }
    }
}

fn ok(id: u32) -> Status {
    Status {
        id,
        status_code: StatusCode::Ok,
        error_message: "Ok".into(),
        language_tag: "en-US".into(),
    }
}

fn code(e: io::Error) -> StatusCode {
    match e.kind() {
        io::ErrorKind::NotFound => StatusCode::NoSuchFile,
        io::ErrorKind::PermissionDenied => StatusCode::PermissionDenied,
        _ => StatusCode::Failure,
    }
}

fn attrs(m: &fs::Metadata) -> FileAttributes {
    FileAttributes::from(m)
}

impl russh_sftp::server::Handler for FakeFs {
    type Error = StatusCode;

    fn unimplemented(&self) -> StatusCode {
        StatusCode::OpUnsupported
    }

    async fn init(&mut self, _: u32, _: HashMap<String, String>) -> Result<Version, StatusCode> {
        let mut v = Version::new();
        if !self.faults.no_replace.load(Ordering::SeqCst) {
            v.extensions.insert(POSIX_RENAME.into(), "1".into());
        }
        Ok(v)
    }

    async fn extended(
        &mut self,
        id: u32,
        request: String,
        data: Vec<u8>,
    ) -> Result<Packet, StatusCode> {
        if request != POSIX_RENAME {
            return Err(StatusCode::OpUnsupported);
        }
        let paths: PosixRenameExtension =
            russh_sftp::de::from_bytes(&mut data.into()).map_err(|_| StatusCode::BadMessage)?;
        fs::rename(self.local(&paths.oldpath), self.local(&paths.newpath)).map_err(code)?;
        Ok(ok(id).into())
    }

    async fn open(
        &mut self,
        id: u32,
        filename: String,
        pflags: OpenFlags,
        _attrs: FileAttributes,
    ) -> Result<Handle, StatusCode> {
        let ms = self.faults.open_delay_ms.load(Ordering::SeqCst);
        if ms > 0 {
            tokio::time::sleep(Duration::from_millis(ms)).await;
        }
        let denied = self.faults.deny_open.lock().unwrap().clone();
        if pflags.contains(OpenFlags::WRITE)
            && denied.is_some_and(|n| filename.ends_with(&format!("/{n}")))
        {
            return Err(StatusCode::PermissionDenied);
        }
        if filename.ends_with(".part") && self.faults.collide_temp.swap(false, Ordering::SeqCst) {
            fs::write(self.local(&filename), b"someone else").map_err(code)?;
        }
        let f = OpenOptions::from(pflags)
            .open(self.local(&filename))
            .map_err(code)?;
        let n = self.faults.open_files.fetch_add(1, Ordering::SeqCst) + 1;
        self.faults.max_open_files.fetch_max(n, Ordering::SeqCst);
        Ok(Handle {
            id,
            handle: self.add(Opened::File(f)),
        })
    }

    async fn close(&mut self, id: u32, handle: SftpHandle) -> Result<Status, StatusCode> {
        if let Opened::File(_) = self
            .handles
            .remove(handle.as_bytes())
            .ok_or(StatusCode::Failure)?
        {
            self.faults.open_files.fetch_sub(1, Ordering::SeqCst);
        }
        Ok(ok(id))
    }

    async fn read(
        &mut self,
        id: u32,
        handle: SftpHandle,
        offset: u64,
        len: u32,
    ) -> Result<Data, StatusCode> {
        self.slow().await;
        let Some(Opened::File(f)) = self.handles.get_mut(handle.as_bytes()) else {
            return Err(StatusCode::Failure);
        };
        f.seek(SeekFrom::Start(offset)).map_err(code)?;
        let mut data = Vec::with_capacity(len as usize);
        f.take(len as u64).read_to_end(&mut data).map_err(code)?;
        if data.is_empty() {
            return Err(StatusCode::Eof);
        }
        Ok(Data { id, data })
    }

    async fn write(
        &mut self,
        id: u32,
        handle: SftpHandle,
        offset: u64,
        data: Vec<u8>,
    ) -> Result<Status, StatusCode> {
        self.slow().await;
        let fail = {
            let mut list = self.faults.fail_writes.lock().unwrap();
            !list.is_empty() && list.remove(0)
        };
        if fail {
            return Err(StatusCode::Failure);
        }
        let Some(Opened::File(f)) = self.handles.get_mut(handle.as_bytes()) else {
            return Err(StatusCode::Failure);
        };
        f.seek(SeekFrom::Start(offset)).map_err(code)?;
        f.write_all(&data).map_err(code)?;
        Ok(ok(id))
    }

    async fn stat(&mut self, id: u32, path: String) -> Result<Attrs, StatusCode> {
        let m = fs::metadata(self.local(&path)).map_err(code)?;
        let mut attrs = attrs(&m);
        if self.faults.no_mtime.load(Ordering::SeqCst) {
            attrs.atime = None;
            attrs.mtime = None;
        }
        Ok(Attrs { id, attrs })
    }

    async fn lstat(&mut self, id: u32, path: String) -> Result<Attrs, StatusCode> {
        let m = fs::symlink_metadata(self.local(&path)).map_err(code)?;
        Ok(Attrs {
            id,
            attrs: attrs(&m),
        })
    }

    async fn fstat(&mut self, id: u32, handle: SftpHandle) -> Result<Attrs, StatusCode> {
        let Some(Opened::File(f)) = self.handles.get(handle.as_bytes()) else {
            return Err(StatusCode::Failure);
        };
        Ok(Attrs {
            id,
            attrs: attrs(&f.metadata().map_err(code)?),
        })
    }

    async fn setstat(
        &mut self,
        id: u32,
        _path: String,
        _attrs: FileAttributes,
    ) -> Result<Status, StatusCode> {
        Ok(ok(id))
    }

    async fn fsetstat(
        &mut self,
        id: u32,
        handle: SftpHandle,
        attrs: FileAttributes,
    ) -> Result<Status, StatusCode> {
        let Some(Opened::File(f)) = self.handles.get(handle.as_bytes()) else {
            return Err(StatusCode::Failure);
        };
        if let Some(size) = attrs.size {
            match *self.faults.set_size.lock().unwrap() {
                SetSize::Works => f.set_len(size).map_err(code)?,
                SetSize::Fails => return Err(StatusCode::OpUnsupported),
                SetSize::Ignored => {}
            }
        }
        Ok(ok(id))
    }

    async fn opendir(&mut self, id: u32, path: String) -> Result<Handle, StatusCode> {
        let dir = self.local(&path);
        if !fs::metadata(&dir).map_err(code)?.is_dir() {
            return Err(StatusCode::Failure);
        }
        let mut files = vec![
            File::new(".", FileAttributes::dummy()),
            File::new("..", FileAttributes::dummy()),
        ];
        for e in fs::read_dir(&dir).map_err(code)? {
            let e = e.map_err(code)?;
            let m = e.metadata().map_err(code)?;
            files.push(File::new(e.file_name().to_string_lossy(), attrs(&m)));
        }
        Ok(Handle {
            id,
            handle: self.add(Opened::Dir(files)),
        })
    }

    /// 和 OpenSSH 一样每次最多返回 100 项，大目录要读多次。
    async fn readdir(&mut self, id: u32, handle: SftpHandle) -> Result<Name, StatusCode> {
        self.slow().await;
        let Some(Opened::Dir(files)) = self.handles.get_mut(handle.as_bytes()) else {
            return Err(StatusCode::Failure);
        };
        if files.is_empty() {
            return Err(StatusCode::Eof);
        }
        let n = files.len().min(100);
        Ok(Name {
            id,
            files: files.drain(..n).collect(),
        })
    }

    async fn remove(&mut self, id: u32, filename: String) -> Result<Status, StatusCode> {
        fs::remove_file(self.local(&filename)).map_err(code)?;
        Ok(ok(id))
    }

    async fn mkdir(
        &mut self,
        id: u32,
        path: String,
        _attrs: FileAttributes,
    ) -> Result<Status, StatusCode> {
        fs::create_dir(self.local(&path)).map_err(code)?;
        Ok(ok(id))
    }

    async fn rmdir(&mut self, id: u32, path: String) -> Result<Status, StatusCode> {
        fs::remove_dir(self.local(&path)).map_err(code)?;
        Ok(ok(id))
    }

    async fn realpath(&mut self, id: u32, path: String) -> Result<Name, StatusCode> {
        let parts = Self::normalize(&path);
        fs::metadata(self.local(&path)).map_err(code)?;
        Ok(Name {
            id,
            files: vec![File::dummy(format!("/{}", parts.join("/")))],
        })
    }

    async fn rename(
        &mut self,
        id: u32,
        oldpath: String,
        newpath: String,
    ) -> Result<Status, StatusCode> {
        let to = self.local(&newpath);
        if to.exists() {
            return Err(StatusCode::Failure);
        }
        fs::rename(self.local(&oldpath), to).map_err(code)?;
        Ok(ok(id))
    }
}
