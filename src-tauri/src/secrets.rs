use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use tracing::{error, warn};

use crate::model::Connection;
use crate::util::write_file_atomic;

pub const PASSWORD: &str = "password";
/// 连接用到的密码种类。
pub const KINDS: [&str; 1] = [PASSWORD];
/// 密钥管理里的私钥内容和私钥密码，按密钥 ID 保存。
pub const PRIVATE_KEY: &str = "privateKey";
pub const KEY_PASSPHRASE: &str = "keyPassphrase";
/// 隧道的代理密码，按隧道 ID 保存。
pub const PROXY_PASS: &str = "proxyPass";
/// 设置里出站代理的密码，保存在固定的 ID [`OUTBOUND_PROXY_ID`] 下。
pub const OUTBOUND_PROXY_PASS: &str = "outboundProxyPass";
pub const OUTBOUND_PROXY_ID: &str = "proxy";

/// 密码存储后端：正式运行用加密文件，测试用内存实现。
pub trait SecretBackend: Send + Sync {
    /// 不存在时返回空字符串。
    fn get(&self, conn_id: &str, kind: &str) -> Result<String, String>;
    fn set(&self, conn_id: &str, kind: &str, value: &str) -> Result<(), String>;
    fn delete(&self, conn_id: &str, kind: &str) -> Result<(), String>;
}

/// 按连接 ID 保存连接密码，按密钥 ID 保存密钥管理的私钥和私钥密码，按登录用户 ID 保存用户的密码。
pub struct Secrets {
    backend: Box<dyn SecretBackend>,
}

impl Secrets {
    pub fn new(backend: Box<dyn SecretBackend>) -> Self {
        Secrets { backend }
    }

    pub fn get(&self, conn_id: &str, kind: &str) -> Result<String, String> {
        self.backend.get(conn_id, kind)
    }

    pub fn has(&self, conn_id: &str, kind: &str) -> bool {
        self.get(conn_id, kind).is_ok_and(|v| !v.is_empty())
    }

    /// value 为空表示删除。
    pub fn set(&self, conn_id: &str, kind: &str, value: &str) -> Result<(), String> {
        if value.is_empty() {
            self.backend.delete(conn_id, kind)
        } else {
            self.backend.set(conn_id, kind, value)
        }
    }

    /// 把已保存的密码填入连接中为空的密码类字段。
    pub fn fill(&self, conn: &mut Connection) -> Result<(), String> {
        let id = conn.id.clone();
        for (kind, value) in conn.secrets_mut() {
            if value.is_empty() {
                *value = self.get(&id, kind)?;
            }
        }
        Ok(())
    }

    pub fn delete_all(&self, conn_id: &str) -> Result<(), String> {
        let errs: Vec<String> = KINDS
            .iter()
            .filter_map(|k| self.backend.delete(conn_id, k).err())
            .collect();
        if errs.is_empty() {
            Ok(())
        } else {
            Err(errs.join("; "))
        }
    }
}

const SECRETS_FILE: &str = "secrets.json";
const KEY_FILE: &str = "secret.key";
const KEY_LEN: usize = 32;
const FILE_VERSION: u32 = 1;
/// 读取文件失败时最多试几次，避开备份、杀毒软件短暂占用文件。
const READ_ATTEMPTS: u32 = 4;
const READ_RETRY_DELAY: Duration = Duration::from_millis(100);

/// 加密文件：密码保存在数据目录的 secrets.json，用同目录 secret.key 里的随机密钥做 AES-256-GCM 加密。
/// 密钥和密码放在一起，只是不让人直接看到明文，能读取数据目录的人都能解出密码。
pub struct FileBackend {
    path: PathBuf,
    key_path: PathBuf,
    key: LessSafeKey,
    state: Mutex<FileState>,
    /// 启动时有文件读不出来。这次运行不读也不写密码，免得覆盖原来的文件。
    unreadable: Option<Unreadable>,
}

struct Unreadable {
    file: PathBuf,
    err: String,
}

enum ReadError {
    /// 文件被占用、没有权限等，内容可能是好的。
    Io(String),
    /// 内容损坏或解不开。
    Invalid(String),
}

struct FileState {
    data: SecretData,
    /// 新生成、还没写进 secret.key 的密钥，第一次保存时写入。
    unsaved_key: Option<[u8; KEY_LEN]>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SecretData {
    /// 连接或密钥 ID → 密码类型 → 密码。
    #[serde(default)]
    secrets: BTreeMap<String, BTreeMap<String, String>>,
}

#[derive(Serialize, Deserialize)]
struct Envelope {
    version: u32,
    nonce: String,
    data: String,
}

impl FileBackend {
    /// 读取数据目录下的密码文件。密钥或密码文件损坏时改名留在原处并从空白开始；
    /// 文件读不出来时不动它们，之后读写密码都报错。两种情况都不影响启动。
    pub fn open(dir: &Path) -> Result<Self, String> {
        let path = dir.join(SECRETS_FILE);
        let key_path = dir.join(KEY_FILE);
        let mut unreadable = None;
        let stored = read_key(&key_path).unwrap_or_else(|e| {
            unreadable = put_aside(&key_path, e);
            None
        });
        let (key_bytes, unsaved_key) = match stored {
            Some(k) => (k, None),
            None => {
                let k = random::<KEY_LEN>()?;
                (k, Some(k))
            }
        };
        let key = LessSafeKey::new(
            UnboundKey::new(&AES_256_GCM, &key_bytes).map_err(|_| "密钥长度错误".to_string())?,
        );
        let data = if unreadable.is_some() {
            SecretData::default()
        } else if unsaved_key.is_some() {
            if path.exists() {
                let e = ReadError::Invalid("找不到密钥，无法解开已保存的密码".into());
                unreadable = put_aside(&path, e);
            }
            SecretData::default()
        } else {
            read_data(&path, &key).unwrap_or_else(|e| {
                unreadable = put_aside(&path, e);
                SecretData::default()
            })
        };
        Ok(FileBackend {
            path,
            key_path,
            key,
            state: Mutex::new(FileState { data, unsaved_key }),
            unreadable,
        })
    }

    /// 启动时没能读出文件时报错，原文直接显示给用户。
    fn check_readable(&self) -> Result<(), String> {
        let Some(Unreadable { file, err }) = &self.unreadable else {
            return Ok(());
        };
        let file = file.display();
        Err(tr!(
            "启动时无法读取 {file}（{err}）。为避免覆盖已保存的密码，这次运行不能读取和保存密码，请检查文件是否被占用或没有权限，然后重新启动程序",
            "啟動時無法讀取 {file}（{err}）。為避免覆寫已儲存的密碼，這次執行不能讀取和儲存密碼，請檢查檔案是否被佔用或沒有權限，然後重新啟動程式",
            "{file} could not be read at startup ({err}). To avoid overwriting saved passwords, passwords cannot be read or saved until you restart. Check whether the file is locked or you lack permission, then restart the app"
        ))
    }

    /// 修改一份副本并写入文件，写入成功后才替换内存里的数据。
    fn update(&self, f: impl FnOnce(&mut SecretData)) -> Result<(), String> {
        self.check_readable()?;
        let mut st = self.state.lock().unwrap();
        let mut next = st.data.clone();
        f(&mut next);
        if let Some(k) = st.unsaved_key {
            write_file_atomic(&self.key_path, B64.encode(k).as_bytes())
                .map_err(|e| format!("写入 {} 失败: {e}", self.key_path.display()))?;
            st.unsaved_key = None;
        }
        let plain = serde_json::to_vec(&next).map_err(|e| e.to_string())?;
        let env = seal(&self.key, plain)?;
        let text = serde_json::to_vec_pretty(&env).map_err(|e| e.to_string())?;
        write_file_atomic(&self.path, &text)
            .map_err(|e| format!("写入 {} 失败: {e}", self.path.display()))?;
        st.data = next;
        Ok(())
    }
}

impl SecretBackend for FileBackend {
    fn get(&self, conn_id: &str, kind: &str) -> Result<String, String> {
        self.check_readable()?;
        let st = self.state.lock().unwrap();
        Ok(st
            .data
            .secrets
            .get(conn_id)
            .and_then(|m| m.get(kind))
            .cloned()
            .unwrap_or_default())
    }

    fn set(&self, conn_id: &str, kind: &str, value: &str) -> Result<(), String> {
        self.update(|d| {
            d.secrets
                .entry(conn_id.to_string())
                .or_default()
                .insert(kind.to_string(), value.to_string());
        })
    }

    fn delete(&self, conn_id: &str, kind: &str) -> Result<(), String> {
        self.check_readable()?;
        let exists = {
            let st = self.state.lock().unwrap();
            st.data
                .secrets
                .get(conn_id)
                .is_some_and(|m| m.contains_key(kind))
        };
        if !exists {
            return Ok(());
        }
        self.update(|d| {
            if let Some(m) = d.secrets.get_mut(conn_id) {
                m.remove(kind);
                if m.is_empty() {
                    d.secrets.remove(conn_id);
                }
            }
        })
    }
}

pub(crate) fn random<const N: usize>() -> Result<[u8; N], String> {
    let mut buf = [0u8; N];
    SystemRandom::new()
        .fill(&mut buf)
        .map_err(|_| "生成随机数失败".to_string())?;
    Ok(buf)
}

/// 读取文件，暂时读不出来时稍等再试。文件不存在时返回 None。
fn read_file(path: &Path) -> Result<Option<Vec<u8>>, ReadError> {
    let mut attempt = 1;
    loop {
        match std::fs::read(path) {
            Ok(d) => return Ok(Some(d)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) if attempt >= READ_ATTEMPTS => return Err(ReadError::Io(e.to_string())),
            Err(_) => std::thread::sleep(READ_RETRY_DELAY),
        }
        attempt += 1;
    }
}

/// 文件不存在时返回 None。
fn read_key(path: &Path) -> Result<Option<[u8; KEY_LEN]>, ReadError> {
    let Some(text) = read_file(path)? else {
        return Ok(None);
    };
    let bytes = B64
        .decode(text.trim_ascii())
        .map_err(|e| ReadError::Invalid(e.to_string()))?;
    let key: [u8; KEY_LEN] = bytes
        .try_into()
        .map_err(|_| ReadError::Invalid("密钥长度不对".into()))?;
    Ok(Some(key))
}

fn read_data(path: &Path, key: &LessSafeKey) -> Result<SecretData, ReadError> {
    let Some(text) = read_file(path)? else {
        return Ok(SecretData::default());
    };
    decode_data(&text, key).map_err(ReadError::Invalid)
}

fn decode_data(text: &[u8], key: &LessSafeKey) -> Result<SecretData, String> {
    let env: Envelope = serde_json::from_slice(text).map_err(|e| e.to_string())?;
    if env.version != FILE_VERSION {
        return Err(format!("不支持的密码文件版本 {}", env.version));
    }
    let plain = open_sealed(key, &env)?;
    serde_json::from_slice(&plain).map_err(|e| e.to_string())
}

fn seal(key: &LessSafeKey, mut buf: Vec<u8>) -> Result<Envelope, String> {
    let nonce = random::<NONCE_LEN>()?;
    key.seal_in_place_append_tag(Nonce::assume_unique_for_key(nonce), Aad::empty(), &mut buf)
        .map_err(|_| "加密失败".to_string())?;
    Ok(Envelope {
        version: FILE_VERSION,
        nonce: B64.encode(nonce),
        data: B64.encode(buf),
    })
}

fn open_sealed(key: &LessSafeKey, env: &Envelope) -> Result<Vec<u8>, String> {
    let nonce: [u8; NONCE_LEN] = B64
        .decode(&env.nonce)
        .map_err(|e| e.to_string())?
        .try_into()
        .map_err(|_| "nonce 长度不对".to_string())?;
    let mut buf = B64.decode(&env.data).map_err(|e| e.to_string())?;
    let plain = key
        .open_in_place(Nonce::assume_unique_for_key(nonce), Aad::empty(), &mut buf)
        .map_err(|_| "解密失败，密钥和密码文件对不上".to_string())?;
    Ok(plain.to_vec())
}

/// 处理没能使用的文件：内容损坏的改名保留，读不出来的不动。文件还留在原处时返回原因，之后不能覆盖它。
fn put_aside(path: &Path, e: ReadError) -> Option<Unreadable> {
    let file = path.display();
    let err = match e {
        ReadError::Io(err) => {
            error!(%file, %err, "读取密码文件失败，这次运行不读写密码");
            err
        }
        ReadError::Invalid(err) => {
            error!(%file, %err, "密码文件无效");
            move_aside(path).err()?.to_string()
        }
    };
    Some(Unreadable {
        file: path.to_path_buf(),
        err,
    })
}

/// 把无法使用的文件改名为 "原名.broken-时间"，留给用户自己处理。
fn move_aside(path: &Path) -> std::io::Result<()> {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let stamp = chrono::Local::now().format("%Y%m%d%H%M%S");
    let target = path.with_file_name(format!("{name}.broken-{stamp}"));
    std::fs::rename(path, &target)
        .inspect_err(|e| error!(file = %path.display(), err = %e, "改名失败"))?;
    warn!(file = %target.display(), "无法使用的文件已改名保留");
    Ok(())
}

#[derive(Default)]
pub struct MemoryBackend {
    map: Mutex<HashMap<(String, String), String>>,
}

impl SecretBackend for MemoryBackend {
    fn get(&self, conn_id: &str, kind: &str) -> Result<String, String> {
        let map = self.map.lock().unwrap();
        Ok(map
            .get(&(conn_id.to_string(), kind.to_string()))
            .cloned()
            .unwrap_or_default())
    }

    fn set(&self, conn_id: &str, kind: &str, value: &str) -> Result<(), String> {
        self.map
            .lock()
            .unwrap()
            .insert((conn_id.into(), kind.into()), value.into());
        Ok(())
    }

    fn delete(&self, conn_id: &str, kind: &str) -> Result<(), String> {
        self.map
            .lock()
            .unwrap()
            .remove(&(conn_id.to_string(), kind.to_string()));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir() -> PathBuf {
        std::env::temp_dir().join(format!("rd-secrets-{}", crate::util::new_id()))
    }

    #[test]
    fn set_empty_deletes() {
        let s = Secrets::new(Box::new(MemoryBackend::default()));
        s.set("c1", PASSWORD, "pw").unwrap();
        assert!(s.has("c1", PASSWORD));
        s.set("c1", PASSWORD, "").unwrap();
        assert!(!s.has("c1", PASSWORD));
    }

    #[test]
    fn delete_all_only_touches_one_connection() {
        let s = Secrets::new(Box::new(MemoryBackend::default()));
        s.set("c1", PASSWORD, "a").unwrap();
        s.set("c2", PASSWORD, "c").unwrap();
        s.delete_all("c1").unwrap();
        assert!(!s.has("c1", PASSWORD));
        assert_eq!(s.get("c2", PASSWORD).unwrap(), "c");
    }

    #[test]
    fn file_backend_persists_encrypted() {
        let dir = temp_dir();
        let b = FileBackend::open(&dir).unwrap();
        assert!(!dir.join(KEY_FILE).exists(), "没有保存过密码时不写文件");
        b.set("c1", PASSWORD, "s3cret-pw").unwrap();
        b.set("c1", KEY_PASSPHRASE, "phrase").unwrap();
        b.set("c2", PASSWORD, "other").unwrap();
        b.delete("c2", PASSWORD).unwrap();

        let raw = std::fs::read_to_string(dir.join(SECRETS_FILE)).unwrap();
        assert!(!raw.contains("s3cret-pw"), "文件里没有明文");

        let b = FileBackend::open(&dir).unwrap();
        assert_eq!(b.get("c1", PASSWORD).unwrap(), "s3cret-pw");
        assert_eq!(b.get("c1", KEY_PASSPHRASE).unwrap(), "phrase");
        assert_eq!(b.get("c2", PASSWORD).unwrap(), "");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// 用同名目录模拟读不出来的文件：各平台都是“不存在”以外的读取错误。
    #[test]
    fn unreadable_files_are_left_alone() {
        for name in [KEY_FILE, SECRETS_FILE] {
            let dir = temp_dir();
            FileBackend::open(&dir)
                .unwrap()
                .set("c1", PASSWORD, "pw")
                .unwrap();
            let kept = dir.join("kept");
            std::fs::rename(dir.join(name), &kept).unwrap();
            std::fs::create_dir(dir.join(name)).unwrap();
            let other = dir.join(if name == KEY_FILE {
                SECRETS_FILE
            } else {
                KEY_FILE
            });
            let before = std::fs::read(&other).unwrap();

            let b = FileBackend::open(&dir).unwrap();
            for r in [
                b.get("c1", PASSWORD).map(drop),
                b.set("c1", PASSWORD, "new"),
                b.delete("c1", PASSWORD),
            ] {
                assert!(
                    r.unwrap_err().contains(name),
                    "{name}：读写都报错，不当作没有密码"
                );
            }
            assert!(dir.join(name).is_dir(), "{name} 没有被改名或覆盖");
            assert_eq!(std::fs::read(&other).unwrap(), before, "另一个文件不变");
            assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 3, "没有多出文件");

            std::fs::remove_dir(dir.join(name)).unwrap();
            std::fs::rename(&kept, dir.join(name)).unwrap();
            assert_eq!(
                FileBackend::open(&dir)
                    .unwrap()
                    .get("c1", PASSWORD)
                    .unwrap(),
                "pw",
                "恢复后重启照常使用"
            );
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    /// 占用很快结束时重试能读到。
    #[cfg(windows)]
    #[test]
    fn briefly_locked_file_is_retried() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = temp_dir();
        FileBackend::open(&dir)
            .unwrap()
            .set("c1", PASSWORD, "pw")
            .unwrap();
        let lock = std::fs::File::options()
            .read(true)
            .share_mode(0)
            .open(dir.join(KEY_FILE))
            .unwrap();
        assert!(std::fs::read(dir.join(KEY_FILE)).is_err());
        let t = std::thread::spawn(move || {
            std::thread::sleep(READ_RETRY_DELAY / 2);
            drop(lock);
        });
        assert_eq!(
            FileBackend::open(&dir)
                .unwrap()
                .get("c1", PASSWORD)
                .unwrap(),
            "pw"
        );
        t.join().unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn wrong_key_moves_file_aside() {
        let dir = temp_dir();
        FileBackend::open(&dir)
            .unwrap()
            .set("c1", PASSWORD, "pw")
            .unwrap();
        std::fs::write(dir.join(KEY_FILE), B64.encode([7u8; KEY_LEN])).unwrap();

        let b = FileBackend::open(&dir).unwrap();
        assert_eq!(b.get("c1", PASSWORD).unwrap(), "");
        assert!(!dir.join(SECRETS_FILE).exists());
        let kept = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .any(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("secrets.json.broken-")
            });
        assert!(kept, "解不开的文件改名保留");
        b.set("c1", PASSWORD, "new").unwrap();
        assert_eq!(
            FileBackend::open(&dir)
                .unwrap()
                .get("c1", PASSWORD)
                .unwrap(),
            "new"
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
