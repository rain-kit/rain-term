//! 共享文件夹：把本机的一个文件夹作为驱动器映射进远程桌面（RDPDR 通道），
//! 在远程的“此电脑”里显示为“<文件夹名> 在 <本机名>”，远程可以直接读写。
//! 远程只能访问这个文件夹里面的内容，不会跟随符号链接跑到外面。

use std::path::Path;

use ironrdp_rdpdr::{Rdpdr, RdpdrBackend};

use crate::i18n::Msg;

/// 共享文件夹的设备号；1 ~ 26 是给盘符用的。
const DRIVE_ID: u32 = 27;
/// 远程显示的名字最多这么多个字符，太长时资源管理器里也显示不全。
const MAX_NAME: usize = 64;

/// 共享文件夹在远程显示的名字：文件夹名，磁盘根目录用盘符。
pub fn drive_name(dir: &Path) -> String {
    let name = match dir.file_name() {
        Some(n) => n.to_string_lossy().into_owned(),
        None => dir
            .to_string_lossy()
            .trim_end_matches(['\\', '/'])
            .to_string(),
    };
    let name: String = name
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_NAME)
        .collect();
    if name.is_empty() {
        "Rain Term".into()
    } else {
        name
    }
}

/// 共享 dir 的通道；computer 是远程显示的本机名。文件夹不存在或不能共享时返回错误。
pub fn channel(dir: &Path, computer: String) -> Result<Rdpdr, Msg> {
    let name = drive_name(dir);
    let backend = backend(dir, &name)?;
    Ok(Rdpdr::new(backend, computer).with_drives(Some(vec![(DRIVE_ID, name)])))
}

/// 检查 dir 能不能共享，设置共享文件夹时先检查，不用等到连接时才发现。
pub fn check(dir: &Path) -> Result<(), Msg> {
    backend(dir, &drive_name(dir)).map(drop)
}

fn unavailable(dir: &Path) -> Msg {
    let dir = dir.display().to_string();
    msg!(
        "err.rdp.shareUnavailable",
        "无法共享文件夹 {dir}：文件夹不存在，或不在本机磁盘上",
        dir
    )
}

#[cfg(windows)]
fn backend(dir: &Path, name: &str) -> Result<Box<dyn RdpdrBackend>, Msg> {
    use ironrdp_rdpdr_native::{RedirectedDrive, WindowsRdpdrBackendFactory};
    if !dir.is_dir() {
        return Err(unavailable(dir));
    }
    let drive = RedirectedDrive::new(DRIVE_ID, name, dir, false)
        .map_err(|e| unavailable(dir).with_cause(e))?;
    Ok(Box::new(WindowsRdpdrBackendFactory::new(drive).build()))
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn backend(dir: &Path, _name: &str) -> Result<Box<dyn RdpdrBackend>, Msg> {
    use ironrdp_rdpdr_native::backend::NixRdpdrBackend;
    match dir.to_str() {
        Some(base) if dir.is_absolute() && dir.is_dir() => {
            Ok(Box::new(NixRdpdrBackend::new(base.to_string())))
        }
        _ => Err(unavailable(dir)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(drive_name(Path::new("/home/u/Downloads")), "Downloads");
        assert_eq!(drive_name(Path::new("/")), "Rain Term");
        #[cfg(windows)]
        assert_eq!(drive_name(Path::new(r"D:\")), "D:");
        assert_eq!(drive_name(Path::new(&"a".repeat(100))).len(), MAX_NAME);
    }

    #[test]
    fn missing_dir_is_rejected() {
        let dir = std::env::temp_dir().join("rain-term-no-such-share-dir");
        let err = channel(&dir, "pc".into()).unwrap_err();
        assert_eq!(err.i18n, "err.rdp.shareUnavailable");
    }

    #[test]
    fn existing_dir_is_shared() {
        assert!(channel(&std::env::temp_dir(), "pc".into()).is_ok());
        assert!(check(&std::env::temp_dir()).is_ok());
        assert!(check(Path::new("relative")).is_err());
    }
}
