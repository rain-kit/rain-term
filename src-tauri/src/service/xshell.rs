//! Xshell 会话（`.xsh`）导入。
//!
//! 会话文件是 INI，常见的是带 BOM 的 UTF-16。只导入 SSH 会话；密码是 Xshell 自己加密的，不导入。
//! 选会话目录时，分组用会话文件所在文件夹相对这个目录的路径。

use std::path::Path;

use super::sessions::{self, ImportKey};
use crate::model::{ConnParams, Connection};

/// 读取单个 `.xsh` 或会话目录；选中的文件不是 Xshell 会话时返回 None。
pub(crate) fn load(path: &Path, import_key: &mut ImportKey) -> Option<Vec<Connection>> {
    if path.is_file() {
        let text = sessions::read_text(path)?;
        let conn = parse(&text, &sessions::stem(path), "", import_key)?;
        return Some(sessions::finish(conn.into_iter().collect(), "Xshell"));
    }
    let conns = sessions::session_files(path, "xsh", |_| false)
        .into_iter()
        .filter_map(|(file, group)| {
            let text = sessions::read_text(&file)?;
            parse(&text, &sessions::stem(&file), &group, import_key).flatten()
        })
        .collect();
    Some(sessions::finish(conns, "Xshell"))
}

/// 解析一个会话文件：不是 Xshell 会话时返回 None，不是 SSH 会话时返回 Some(None)。
fn parse(
    text: &str,
    name: &str,
    group: &str,
    import_key: &mut ImportKey,
) -> Option<Option<Connection>> {
    let ini = Ini::parse(text);
    if !ini.has_section("CONNECTION") {
        return None;
    }
    let conn = ini.get("CONNECTION", "Protocol");
    let host = ini.get("CONNECTION", "Host");
    if !conn.eq_ignore_ascii_case("SSH") || host.is_empty() {
        return Some(None);
    }
    const AUTH: &str = "CONNECTION:AUTHENTICATION";
    let keys: Vec<String> = ["KeyFile", "UserKey", "PublicKeyFile"]
        .iter()
        .map(|k| ini.get(AUTH, k).to_string())
        .collect();
    let mut params = sessions::ssh_params(
        host.to_string(),
        ini.get("CONNECTION", "Port")
            .parse::<u16>()
            .map_or(0, i32::from),
        ini.get(AUTH, "UserName").to_string(),
        &keys,
        import_key,
    );
    params.init_dir = [
        ("CONNECTION:SSH", "InitRemoteDirectory"),
        ("CONNECTION:SSH", "StartDirectory"),
        ("CONNECTION:SSH", "InitDirectory"),
        ("CONNECTION:SFTP", "InitRemoteDirectory"),
    ]
    .iter()
    .map(|(s, k)| ini.get(s, k))
    .find(|v| !v.is_empty())
    .unwrap_or_default()
    .to_string();
    Some(Some(Connection {
        name: name.to_string(),
        group: group.to_string(),
        note: ini.get("CONNECTION", "Description").to_string(),
        params: ConnParams::Ssh(params),
        ..Connection::default()
    }))
}

/// 节名和键名不区分大小写。
struct Ini {
    entries: Vec<(String, String, String)>,
    sections: Vec<String>,
}

impl Ini {
    fn parse(text: &str) -> Ini {
        let mut ini = Ini {
            entries: Vec::new(),
            sections: Vec::new(),
        };
        let mut section = String::new();
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
                continue;
            }
            if let Some(s) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
                section = s.trim().to_string();
                ini.sections.push(section.clone());
            } else if let Some((k, v)) = line.split_once('=') {
                ini.entries
                    .push((section.clone(), k.trim().to_string(), v.trim().to_string()));
            }
        }
        ini
    }

    fn has_section(&self, name: &str) -> bool {
        self.sections.iter().any(|s| s.eq_ignore_ascii_case(name))
    }

    fn get(&self, section: &str, key: &str) -> &str {
        self.entries
            .iter()
            .find(|(s, k, _)| s.eq_ignore_ascii_case(section) && k.eq_ignore_ascii_case(key))
            .map_or("", |(_, _, v)| v.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::AuthType;
    use crate::model::tests::ssh_of;
    use crate::service::sessions::tests::{temp_dir, write};

    const SSH: &str = "\
[SessionInfo]
Version=7.0
Description=Xshell session file
[CONNECTION]
Protocol=SSH
Host=10.0.0.1
Port=2222
Description=主库
[CONNECTION:AUTHENTICATION]
Method=1
UserName=deploy
UserKey=KEYPATH
Password=EncryptedByXshell==
[CONNECTION:SFTP]
InitRemoteDirectory=/srv/app
";

    fn utf16(text: &str) -> Vec<u8> {
        let mut b = vec![0xff, 0xfe];
        b.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
        b
    }

    #[test]
    fn parses_ssh_session() {
        let text = SSH.replace("KEYPATH", "C:\\keys\\id_ed25519");
        let c = parse(&text, "db", "生产", &mut |p: &str| {
            (p == "C:\\keys\\id_ed25519").then(|| "k1".into())
        })
        .unwrap()
        .unwrap();
        assert_eq!(
            (c.name.as_str(), c.group.as_str(), c.note.as_str()),
            ("db", "生产", "主库")
        );
        let p = ssh_of(&c);
        assert_eq!(
            (p.host.as_str(), p.port, p.user.as_str()),
            ("10.0.0.1", 2222, "deploy")
        );
        assert_eq!((p.auth, p.key_id.as_str()), (AuthType::Key, "k1"));
        assert_eq!(p.init_dir, "/srv/app");
        assert!(p.password.is_empty(), "Xshell 加密的密码不导入");

        let c = parse(&text, "db", "", &mut |_: &str| None)
            .unwrap()
            .unwrap();
        assert_eq!(
            ssh_of(&c).auth,
            AuthType::Password,
            "私钥导入不了时用密码认证"
        );
        assert_eq!(ssh_of(&c).user, "deploy");
    }

    #[test]
    fn skips_telnet_and_rejects_other_files() {
        let telnet = "[CONNECTION]\nProtocol=TELNET\nHost=10.0.0.2\nPort=23\n";
        assert!(
            parse(telnet, "t", "", &mut |_: &str| None)
                .unwrap()
                .is_none()
        );
        assert!(parse("", "x", "", &mut |_: &str| None).is_none());
        assert!(
            parse("Host web\n  HostName 1.2.3.4\n", "x", "", &mut |_: &str| {
                None
            })
            .is_none()
        );
    }

    #[test]
    fn loads_directory_with_groups() {
        let dir = temp_dir();
        write(&dir.join("web.xsh"), &utf16(&SSH.replace("KEYPATH", "")));
        write(
            &dir.join("生产").join("数据库").join("db.xsh"),
            SSH.replace("10.0.0.1", "10.0.0.3")
                .replace("KEYPATH", "")
                .as_bytes(),
        );
        write(
            &dir.join("old").join("telnet.xsh"),
            b"[CONNECTION]\nProtocol=TELNET\nHost=10.0.0.2\n",
        );
        let conns = load(&dir, &mut |_: &str| None).unwrap();
        let got: Vec<_> = conns
            .iter()
            .map(|c| (c.name.as_str(), c.group.as_str(), ssh_of(c).host.as_str()))
            .collect();
        assert_eq!(
            got,
            [("web", "", "10.0.0.1"), ("db", "生产/数据库", "10.0.0.3")]
        );

        let one = load(&dir.join("web.xsh"), &mut |_: &str| None).unwrap();
        assert_eq!(one.len(), 1, "选中单个文件时只导入这一份");
        assert_eq!(one[0].group, "");

        let empty = temp_dir();
        assert!(load(&empty, &mut |_: &str| None).unwrap().is_empty());
        write(&empty.join("x.xsh"), b"");
        assert!(load(&empty.join("x.xsh"), &mut |_: &str| None).is_none());
        let _ = std::fs::remove_dir_all(dir);
        let _ = std::fs::remove_dir_all(empty);
    }
}
