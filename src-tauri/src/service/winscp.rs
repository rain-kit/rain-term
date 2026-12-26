//! WinSCP 站点导入。
//!
//! 站点保存在 `WinSCP.ini` 的 `[Sessions\站点名]` 节，或注册表 `HKCU\Software\Martin Prikryl\WinSCP 2\Sessions`
//! （也可以导出成 `.reg`）。站点名转义成 `%XX`，`/` 分隔文件夹；INI 里的值也是这样转义的。
//! 只导入 SCP / SFTP 站点。没有设置主密码时密码是可逆编码，解开后一起导入；设置了主密码的解不开，不导入密码。
//! 站点经 SSH 隧道连接时，隧道主机作为跳板机。

use std::path::Path;

use super::regfile::{self, RegKey};
use super::sessions::{self, Hops, ImportKey};
use crate::i18n::Msg;
use crate::model::{ConnParams, Connection};

#[cfg(windows)]
const REGISTRY: [&str; 2] = [
    r"HKCU\Software\Martin Prikryl\WinSCP 2\Sessions",
    r"HKCU\Software\Martin Prikryl\WinSCP 2\Configuration\Security",
];
/// FSProtocol：0 SCP、1 SFTP（可退回 SCP）、2 SFTP；没写时是 SFTP。FTP、WebDAV、S3 不导入。
const SSH_PROTOCOLS: [i64; 3] = [0, 1, 2];

/// 读取 `WinSCP.ini` 或注册表导出的 `.reg` 文件。
pub(crate) fn load_file(path: &Path, import_key: &mut ImportKey) -> Result<Vec<Connection>, Msg> {
    let text = sessions::read_text(path).ok_or_else(sessions::invalid_file)?;
    let keys = match regfile::parse(&text) {
        Some(keys) => keys
            .into_iter()
            .filter(|k| k.path.to_ascii_lowercase().contains("winscp"))
            .collect(),
        None => ini(&text).ok_or_else(sessions::invalid_file)?,
    };
    Ok(from_keys(&keys, import_key))
}

/// 读取本机保存的站点：先读注册表，没有时读 `%APPDATA%\WinSCP.ini`（WinSCP 设置为保存到 INI 文件时的默认位置）。
#[cfg(windows)]
pub(crate) fn load_local(import_key: &mut ImportKey) -> Result<Vec<Connection>, Msg> {
    let keys: Vec<RegKey> = REGISTRY
        .iter()
        .filter_map(|k| regfile::export(k))
        .flatten()
        .collect();
    if keys.iter().any(|k| k.child_of("Sessions").is_some()) {
        return Ok(from_keys(&keys, import_key));
    }
    match dirs::config_dir()
        .map(|d| d.join("WinSCP.ini"))
        .filter(|p| p.is_file())
    {
        Some(ini) => load_file(&ini, import_key),
        None => Err(sessions::no_local()),
    }
}

/// 解析 INI，节名就是注册表路径的相对部分；没有任何节时返回 None。
fn ini(text: &str) -> Option<Vec<RegKey>> {
    let mut keys: Vec<RegKey> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if let Some(section) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            keys.push(RegKey {
                path: section.trim().to_string(),
                values: Vec::new(),
            });
        } else if let (Some((k, v)), Some(key)) = (line.split_once('='), keys.last_mut()) {
            key.values
                .push((k.trim().to_string(), regfile::unmunge(v.trim())));
        }
    }
    (!keys.is_empty()).then_some(keys)
}

struct Tunnel {
    conn: usize,
    host: String,
    port: i32,
    user: String,
    key: String,
    password: String,
}

fn from_keys(keys: &[RegKey], import_key: &mut ImportKey) -> Vec<Connection> {
    let master = keys.iter().any(|k| {
        k.path
            .to_ascii_lowercase()
            .ends_with(r"configuration\security")
            && k.num("UseMasterPassword").unwrap_or(0) != 0
    });
    let password = |k: &RegKey, name: &str, user: &str, host: &str| {
        if master {
            String::new()
        } else {
            decrypt_password(k.get(name), &format!("{user}{host}")).unwrap_or_default()
        }
    };
    let mut conns = Vec::new();
    let mut tunnels = Vec::new();
    for (i, k) in keys.iter().enumerate() {
        let Some(name) = k.child_of("Sessions") else {
            continue;
        };
        let full = regfile::unmunge(name);
        let host = k.get("HostName").trim();
        if full == "Default Settings"
            || host.is_empty()
            || !SSH_PROTOCOLS.contains(&k.num("FSProtocol").unwrap_or(1))
        {
            continue;
        }
        let (group, name) = match full.rsplit_once('/') {
            Some((g, n)) => (g.to_string(), n.to_string()),
            None => (String::new(), full),
        };
        let user = k.get("UserName");
        let mut params = sessions::ssh_params(
            host.to_string(),
            port(k, "PortNumber"),
            user.to_string(),
            &[k.get("PublicKeyFile").to_string()],
            import_key,
        );
        params.init_dir = k.get("RemoteDirectory").to_string();
        params.password = password(k, "Password", user, host);
        if k.num("Tunnel").unwrap_or(0) != 0 && !k.get("TunnelHostName").trim().is_empty() {
            let (t_host, t_user) = (k.get("TunnelHostName").trim(), k.get("TunnelUserName"));
            tunnels.push(Tunnel {
                conn: conns.len(),
                host: t_host.to_string(),
                port: port(k, "TunnelPortNumber"),
                user: t_user.to_string(),
                key: k.get("TunnelPublicKeyFile").to_string(),
                password: password(k, "TunnelPassword", t_user, t_host),
            });
        }
        conns.push(Connection {
            id: format!("winscp-{i}"),
            name,
            group,
            note: k.get("Note").to_string(),
            params: ConnParams::Ssh(params),
            ..Connection::default()
        });
    }
    let mut hops = Hops::default();
    for t in tunnels {
        let mut p = sessions::ssh_params(t.host, t.port, t.user, &[t.key], import_key);
        p.password = t.password;
        *conns[t.conn].jump_ref_mut() = hops.id_for(&conns, p);
    }
    conns.extend(hops.into_inner());
    sessions::finish(conns, "WinSCP")
}

fn port(k: &RegKey, name: &str) -> i32 {
    k.num(name).and_then(|n| i32::try_from(n).ok()).unwrap_or(0)
}

const MAGIC: u8 = 0xA3;
const FLAG: u8 = 0xFF;

/// 解开 WinSCP 不用主密码时的密码编码：每字节两位十六进制，取反后再和 0xA3 异或。
/// 开头是标志、长度和要跳过的随机字节数；新格式的明文前面拼着 用户名+主机，要去掉。
fn decrypt_password(hex: &str, key: &str) -> Option<String> {
    let nibbles: Vec<u8> = hex
        .trim()
        .chars()
        .map(|c| c.to_digit(16).map(|d| d as u8))
        .collect::<Option<_>>()?;
    let mut bytes = nibbles
        .chunks_exact(2)
        .map(|p| !(((p[0] << 4) | p[1]) ^ MAGIC));
    let flag = bytes.next()?;
    let len = if flag == FLAG {
        bytes.next()?;
        bytes.next()?
    } else {
        flag
    };
    let skip = bytes.next()?;
    let mut bytes = bytes.skip(skip as usize);
    let plain: Vec<u8> = (0..len).map(|_| bytes.next()).collect::<Option<_>>()?;
    let plain = if flag == FLAG {
        plain.strip_prefix(key.as_bytes())?
    } else {
        &plain[..]
    };
    Some(String::from_utf8_lossy(plain).into_owned())
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::model::AuthType;
    use crate::model::tests::ssh_of;

    /// 按 WinSCP 的写法编码：标志、内部版本、长度、随机跳过的字节，再是 用户名+主机+密码，最后补齐。
    pub fn encrypt(password: &str, key: &str) -> String {
        let enc = |b: u8| format!("{:02X}", !b ^ MAGIC);
        let plain = format!("{key}{password}");
        let mut out = [FLAG, 0, plain.len() as u8, 3].map(enc).concat();
        out += &[0x11, 0x22, 0x33].map(enc).concat();
        out += &plain.bytes().map(enc).collect::<String>();
        out + &enc(0x44)
    }

    #[test]
    fn decrypts_passwords() {
        assert_eq!(
            decrypt_password(&encrypt("p@ss 中", "rootexample.com"), "rootexample.com").unwrap(),
            "p@ss 中"
        );
        assert!(
            decrypt_password(&encrypt("x", "a"), "b").is_none(),
            "前缀对不上"
        );
        assert!(decrypt_password("zz", "").is_none());
        assert!(decrypt_password("", "").is_none());
    }

    #[test]
    fn parses_ini_sites_folders_and_tunnels() {
        let text = format!(
            "[Configuration\\Interface]\nRandomSeedFile=x\n\
[Sessions\\Prod/Web%20A]\nHostName=10.0.0.1\nPortNumber=2222\nUserName=root\nPassword={}\n\
PublicKeyFile=C:%5Ckeys%5Cid.ppk\nRemoteDirectory=/srv/www\nNote=%E4%B8%BB%E7%AB%99\n\
Tunnel=1\nTunnelHostName=gw.example.com\nTunnelUserName=ops\nTunnelPassword={}\n\
[Sessions\\ftp]\nHostName=10.0.0.2\nFSProtocol=5\n\
[Sessions\\scp]\nHostName=10.0.0.3\nFSProtocol=0\nUserName=u\n",
            encrypt("secret", "root10.0.0.1"),
            encrypt("gwpass", "opsgw.example.com"),
        );
        let keys = ini(&text).unwrap();
        let conns = from_keys(&keys, &mut |p: &str| {
            (p == r"C:\keys\id.ppk").then(|| "k1".into())
        });
        let names: Vec<_> = conns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["Web A", "scp", "ops@gw.example.com"]);
        let web = &conns[0];
        assert_eq!((web.group.as_str(), web.note.as_str()), ("Prod", "主站"));
        let p = ssh_of(web);
        assert_eq!(
            (p.host.as_str(), p.port, p.user.as_str()),
            ("10.0.0.1", 2222, "root")
        );
        assert_eq!(
            (p.auth, p.key_id.as_str(), p.init_dir.as_str()),
            (AuthType::Key, "k1", "/srv/www")
        );
        assert_eq!(p.password, "secret");
        let gw = &conns[2];
        assert_eq!(web.jump_ref(), Some(gw.id.as_str()));
        assert_eq!(ssh_of(gw).password, "gwpass");

        let master = format!("[Configuration\\Security]\nUseMasterPassword=1\n{text}");
        let conns = from_keys(&ini(&master).unwrap(), &mut |_: &str| None);
        assert!(
            conns.iter().all(|c| ssh_of(c).password.is_empty()),
            "设置了主密码时不导入密码"
        );
        assert!(ini("hello").is_none());
    }

    #[test]
    fn parses_registry_export() {
        let text = format!(
            "Windows Registry Editor Version 5.00\n\n\
[HKEY_CURRENT_USER\\Software\\Martin Prikryl\\WinSCP 2\\Sessions\\My%20Site]\n\
\"HostName\"=\"example.com\"\n\"UserName\"=\"me\"\n\"Password\"=\"{}\"\n\"FSProtocol\"=dword:00000002\n\
\"PublicKeyFile\"=\"C:\\\\keys\\\\a%20b.ppk\"\n",
            encrypt("pw", "meexample.com")
        );
        let keys: Vec<RegKey> = regfile::parse(&text).unwrap();
        let conns = from_keys(&keys, &mut |p: &str| {
            (p == r"C:\keys\a%20b.ppk").then(|| "k".into())
        });
        assert_eq!(conns.len(), 1);
        assert_eq!(conns[0].name, "My Site");
        assert_eq!(ssh_of(&conns[0]).key_id, "k", "注册表里的值不转义");
        assert_eq!(ssh_of(&conns[0]).password, "pw");
    }
}
