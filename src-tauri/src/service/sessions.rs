//! 从其他终端的会话文件导入时共用的读取和收尾。

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use tracing::warn;

use crate::i18n::Msg;
use crate::model::{AuthType, ConnParams, Connection, DEFAULT_SSH_PORT, SshParams};

/// 会话文件和配置文件都很小，超过这个大小的不读。
const MAX_FILE_SIZE: u64 = 8 * 1024 * 1024;
/// 遍历会话目录的最大层数。
const MAX_DEPTH: usize = 16;

/// 把会话引用的私钥文件导入密钥管理，返回密钥 ID；读不到或带密码时返回 None。
pub(crate) type ImportKey<'a> = dyn FnMut(&str) -> Option<String> + 'a;

/// 读取文本文件：认 UTF-8、UTF-16 的 BOM，不是 UTF-8 时按 GBK 读。
pub(super) fn read_text(path: &Path) -> Option<String> {
    if fs::metadata(path).ok()?.len() > MAX_FILE_SIZE {
        return None;
    }
    Some(decode(&fs::read(path).ok()?))
}

pub(super) fn decode(bytes: &[u8]) -> String {
    let utf16 = |be: bool| {
        let units: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| {
                if be {
                    u16::from_be_bytes([c[0], c[1]])
                } else {
                    u16::from_le_bytes([c[0], c[1]])
                }
            })
            .collect();
        String::from_utf16_lossy(&units)
    };
    if bytes.starts_with(&[0xff, 0xfe]) {
        return utf16(false);
    }
    if bytes.starts_with(&[0xfe, 0xff]) {
        return utf16(true);
    }
    let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_string(),
        Err(_) => encoding_rs::GBK.decode(bytes).0.into_owned(),
    }
}

/// 目录下（含子目录）扩展名为 ext 的文件，和它所在文件夹相对 root 的路径（多层用 / 连接，作为分组名）。
/// skip 返回 true 的文件名跳过。按路径排序，导入顺序和文件夹里看到的一致。
pub(super) fn session_files(
    root: &Path,
    ext: &str,
    skip: impl Fn(&str) -> bool,
) -> Vec<(PathBuf, String)> {
    let mut out = Vec::new();
    walk(root, root, ext, &skip, 0, &mut out);
    out.sort_by_cached_key(|(p, _)| p.to_string_lossy().to_lowercase());
    out
}

fn walk(
    root: &Path,
    dir: &Path,
    ext: &str,
    skip: &dyn Fn(&str) -> bool,
    depth: usize,
    out: &mut Vec<(PathBuf, String)>,
) {
    if depth > MAX_DEPTH {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else { return };
    for entry in rd.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if kind.is_dir() {
            walk(root, &path, ext, skip, depth + 1, out);
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        let matches = path
            .extension()
            .is_some_and(|e| e.to_string_lossy().eq_ignore_ascii_case(ext));
        if !kind.is_file() || !matches || skip(&name) {
            continue;
        }
        out.push((path, group_of(root, dir)));
    }
}

fn group_of(root: &Path, dir: &Path) -> String {
    dir.strip_prefix(root)
        .map(|rel| {
            rel.components()
                .map(|c| c.as_os_str().to_string_lossy().trim().to_string())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("/")
        })
        .unwrap_or_default()
}

/// 文件名去掉扩展名，作为连接名。
pub(super) fn stem(path: &Path) -> String {
    path.file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default()
}

/// 会话没写用户名时用本机登录名，和 ssh 命令的默认行为一样。
pub(super) fn default_user() -> String {
    std::env::var("USERNAME")
        .or_else(|_| std::env::var("USER"))
        .unwrap_or_default()
}

pub(crate) fn invalid_file() -> Msg {
    msg!("err.import.invalidFile", "文件格式不正确")
}

pub(crate) fn no_local() -> Msg {
    msg!("err.import.noLocal", "这台电脑上没有找到保存的会话")
}

pub(crate) fn encrypted() -> Msg {
    msg!(
        "err.import.encrypted",
        "文件已加密，请在原软件里取消加密或改回默认主密码后再导入"
    )
}

/// `user@host` 拆成用户名和主机；没有写用户名时用 user。
pub(super) fn split_user(target: &str, user: &str) -> (String, String) {
    match target.trim().rsplit_once('@') {
        Some((u, h)) if !u.trim().is_empty() => (u.trim().to_string(), h.trim().to_string()),
        Some((_, h)) => (user.trim().to_string(), h.trim().to_string()),
        None => (user.trim().to_string(), target.trim().to_string()),
    }
}

/// 会话里直接写的跳板机（不是另一个已保存的会话）补成单独的 SSH 连接；同一地址、端口、用户和上一跳只补一个。
#[derive(Default)]
pub(super) struct Hops(Vec<Connection>);

impl Hops {
    /// 返回跳板连接的 ID：conns 或已经补出的连接里有同一地址、端口和用户的 SSH 连接，并且它自己的跳板就是 p 的上一跳时直接用它。
    pub fn id_for(&mut self, conns: &[Connection], p: SshParams) -> String {
        let same = |c: &&Connection| {
            matches!(&c.params, ConnParams::Ssh(x)
                if x.host.eq_ignore_ascii_case(&p.host) && x.port == p.port && x.user == p.user && x.jump_id == p.jump_id)
        };
        if let Some(c) = conns.iter().chain(&self.0).find(same) {
            return c.id.clone();
        }
        let id = format!("hop-{}", self.0.len());
        let name = if p.user.is_empty() {
            p.host.clone()
        } else {
            format!("{}@{}", p.user, p.host)
        };
        self.0.push(Connection {
            id: id.clone(),
            name,
            params: ConnParams::Ssh(p),
            ..Connection::default()
        });
        id
    }

    pub fn into_inner(self) -> Vec<Connection> {
        self.0
    }
}

/// 依次试私钥文件，用第一个能导入的；都不行时用密码认证，之后在连接里再选密钥。
pub(super) fn ssh_params(
    host: String,
    port: i32,
    user: String,
    keys: &[String],
    import_key: &mut ImportKey,
) -> SshParams {
    let key_id = keys
        .iter()
        .filter(|k| !k.trim().is_empty())
        .find_map(|k| import_key(k.trim()))
        .unwrap_or_default();
    SshParams {
        host,
        port: if port > 0 { port } else { DEFAULT_SSH_PORT },
        user: if user.trim().is_empty() {
            default_user()
        } else {
            user
        },
        auth: if key_id.is_empty() {
            AuthType::Password
        } else {
            AuthType::Key
        },
        key_id,
        ..SshParams::default()
    }
}

/// 整理并检查连接，跳过无效的；被跳过的连接如果是别人的跳板，去掉这些引用。
/// 跳板互相引用成环时，去掉环上第一个连接的跳板。
pub(super) fn finish(conns: Vec<Connection>, source: &str) -> Vec<Connection> {
    let mut out: Vec<Connection> = Vec::with_capacity(conns.len());
    for mut c in conns {
        c.normalize();
        match c.validate() {
            Ok(()) => out.push(c),
            Err(err) => warn!(conn = %c.name, reason = err.text(), "跳过无效的 {source} 会话"),
        }
    }
    let ids: HashSet<String> = out.iter().map(|c| c.id.clone()).collect();
    for c in &mut out {
        if let ConnParams::Ssh(p) = &mut c.params
            && !p.jump_id.is_empty()
            && !ids.contains(&p.jump_id)
        {
            p.jump_id.clear();
        }
    }
    for i in 0..out.len() {
        let start = out[i].id.clone();
        let mut seen = HashSet::from([start.clone()]);
        let mut next = out[i].jump_ref().map(str::to_string);
        while let Some(id) = next {
            if id == start {
                out[i].jump_ref_mut().clear();
                break;
            }
            if !seen.insert(id.clone()) {
                break;
            }
            next = out
                .iter()
                .find(|c| c.id == id)
                .and_then(|c| c.jump_ref())
                .map(str::to_string);
        }
    }
    out
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    pub fn temp_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rd-import-{}", crate::util::new_id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    pub fn write(path: &Path, bytes: &[u8]) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }

    #[test]
    fn decodes_bom_and_gbk() {
        let mut le = vec![0xff, 0xfe];
        le.extend("[A]\r\n中".encode_utf16().flat_map(u16::to_le_bytes));
        assert_eq!(decode(&le), "[A]\r\n中");
        let mut be = vec![0xfe, 0xff];
        be.extend("x=1".encode_utf16().flat_map(u16::to_be_bytes));
        assert_eq!(decode(&be), "x=1");
        assert_eq!(decode(b"\xef\xbb\xbfa"), "a");
        assert_eq!(decode(&encoding_rs::GBK.encode("生产").0), "生产");
    }

    #[test]
    fn lists_session_files_with_groups() {
        let root = temp_dir();
        write(&root.join("a.xsh"), b"");
        write(&root.join("生产").join("db").join("b.XSH"), b"");
        write(&root.join("生产").join("skip.xsh"), b"");
        write(&root.join("note.txt"), b"");
        let got: Vec<(String, String)> = session_files(&root, "xsh", |n| n == "skip.xsh")
            .into_iter()
            .map(|(p, g)| (p.file_name().unwrap().to_string_lossy().to_string(), g))
            .collect();
        assert_eq!(
            got,
            [
                ("a.xsh".into(), String::new()),
                ("b.XSH".into(), "生产/db".into())
            ]
        );
        let _ = fs::remove_dir_all(root);
    }
}
