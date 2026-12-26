//! SecureCRT 会话（`Sessions` 目录下的 `.ini`）导入。
//!
//! 每行形如 `S:"Hostname"=10.0.0.1`，`S` 是字符串，`D` 是十六进制的 DWORD，`Z` 是多行文本
//! （值是行数，内容在后面几行）。只导入 SSH2 会话；密码是 SecureCRT 自己加密的，不导入。
//! 目录自身的 `__FolderData__.ini` 这类文件跳过。

use std::path::Path;

use super::sessions::{self, ImportKey};
use crate::model::{ConnParams, Connection};

/// 读取单个会话 `.ini` 或 `Sessions` 目录；选中的文件不是 SecureCRT 会话时返回 None。
pub(crate) fn load(path: &Path, import_key: &mut ImportKey) -> Option<Vec<Connection>> {
    if path.is_file() {
        let text = sessions::read_text(path)?;
        let conn = parse(&text, &sessions::stem(path), "", import_key)?;
        return Some(sessions::finish(conn.into_iter().collect(), "SecureCRT"));
    }
    let conns = sessions::session_files(path, "ini", |name| name.starts_with("__"))
        .into_iter()
        .filter_map(|(file, group)| {
            let text = sessions::read_text(&file)?;
            parse(&text, &sessions::stem(&file), &group, import_key).flatten()
        })
        .collect();
    Some(sessions::finish(conns, "SecureCRT"))
}

/// 解析一个会话文件：不是 SecureCRT 会话时返回 None，不是 SSH2 会话时返回 Some(None)。
fn parse(
    text: &str,
    name: &str,
    group: &str,
    import_key: &mut ImportKey,
) -> Option<Option<Connection>> {
    let values = Values::parse(text);
    if values.0.is_empty() {
        return None;
    }
    let host = values.get("Hostname");
    if !values.get("Protocol Name").eq_ignore_ascii_case("SSH2") || host.is_empty() {
        return Some(None);
    }
    let port = u32::from_str_radix(values.get("[SSH2] Port"), 16)
        .ok()
        .and_then(|p| u16::try_from(p).ok())
        .map_or(0, i32::from);
    let keys: Vec<String> = ["Identity Filename V2", "Identity Filename"]
        .iter()
        .map(|k| key_path(values.get(k)))
        .collect();
    let params = sessions::ssh_params(
        host.to_string(),
        port,
        values.get("Username").to_string(),
        &keys,
        import_key,
    );
    Some(Some(Connection {
        name: name.to_string(),
        group: group.to_string(),
        note: values.get("Description").to_string(),
        params: ConnParams::Ssh(params),
        ..Connection::default()
    }))
}

/// 私钥路径后面可能跟着 `::rawkey` 这类格式标记。
fn key_path(value: &str) -> String {
    value
        .split("::")
        .next()
        .unwrap_or_default()
        .trim()
        .to_string()
}

/// 键名不区分大小写；多行文本的各行用换行连接。
struct Values(Vec<(String, String)>);

impl Values {
    fn parse(text: &str) -> Values {
        let mut out = Vec::new();
        let mut lines = text.lines();
        while let Some(line) = lines.next() {
            let Some((kind, key, value)) = split(line.trim()) else {
                continue;
            };
            let value = if kind == 'Z' {
                let n = usize::from_str_radix(value.trim(), 16).unwrap_or(0);
                (0..n)
                    .map_while(|_| lines.next())
                    .map(|l| l.strip_prefix(' ').unwrap_or(l).trim_end())
                    .collect::<Vec<_>>()
                    .join("\n")
            } else {
                value.trim().to_string()
            };
            out.push((key.to_string(), value));
        }
        Values(out)
    }

    fn get(&self, key: &str) -> &str {
        self.0
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map_or("", |(_, v)| v.trim())
    }
}

/// `S:"Hostname"=value` 拆成 ('S', "Hostname", "value")。
fn split(line: &str) -> Option<(char, &str, &str)> {
    let mut chars = line.chars();
    let kind = chars.next()?;
    let rest = chars.as_str().strip_prefix(":\"")?;
    let (key, value) = rest.split_once("\"=")?;
    kind.is_ascii_uppercase().then_some((kind, key, value))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::AuthType;
    use crate::model::tests::ssh_of;
    use crate::service::sessions::tests::{temp_dir, write};

    const SSH: &str = "\
S:\"Protocol Name\"=SSH2
S:\"Hostname\"=10.0.0.1
S:\"Username\"=deploy
D:\"[SSH2] Port\"=000008ae
S:\"Password V2\"=02:abcdef0123456789
S:\"Identity Filename V2\"=KEYPATH
Z:\"Description\"=00000002
 主库
 第二行
B:\"Color Scheme Overrides\"=00000008
 00 00 00 00 00 00 00 00
";

    #[test]
    fn parses_ssh2_session() {
        let text = SSH.replace("KEYPATH", "C:\\keys\\id_rsa::rawkey");
        let c = parse(&text, "db", "生产", &mut |p: &str| {
            (p == "C:\\keys\\id_rsa").then(|| "k1".into())
        })
        .unwrap()
        .unwrap();
        assert_eq!((c.name.as_str(), c.group.as_str()), ("db", "生产"));
        assert_eq!(c.note, "主库\n第二行");
        let p = ssh_of(&c);
        assert_eq!(
            (p.host.as_str(), p.port, p.user.as_str()),
            ("10.0.0.1", 2222, "deploy")
        );
        assert_eq!((p.auth, p.key_id.as_str()), (AuthType::Key, "k1"));
        assert!(p.password.is_empty(), "SecureCRT 加密的密码不导入");

        let c = parse(
            &SSH.replace("D:\"[SSH2] Port\"=000008ae\n", ""),
            "x",
            "",
            &mut |_: &str| None,
        )
        .unwrap()
        .unwrap();
        assert_eq!((ssh_of(&c).port, ssh_of(&c).auth), (22, AuthType::Password));
    }

    #[test]
    fn skips_telnet_and_rejects_other_files() {
        let telnet = "S:\"Protocol Name\"=Telnet\nS:\"Hostname\"=10.0.0.2\n";
        assert!(
            parse(telnet, "t", "", &mut |_: &str| None)
                .unwrap()
                .is_none()
        );
        assert!(parse("", "x", "", &mut |_: &str| None).is_none());
        assert!(parse("[CONNECTION]\nHost=1.2.3.4\n", "x", "", &mut |_: &str| None).is_none());
    }

    #[test]
    fn loads_directory_with_groups() {
        let dir = temp_dir();
        let ssh = SSH.replace("KEYPATH", "");
        write(&dir.join("web.ini"), format!("\u{feff}{ssh}").as_bytes());
        write(
            &dir.join("生产").join("db.ini"),
            ssh.replace("10.0.0.1", "10.0.0.3").as_bytes(),
        );
        write(
            &dir.join("生产").join("__FolderData__.ini"),
            b"S:\"Protocol Name\"=SSH2\nS:\"Hostname\"=9.9.9.9\n",
        );
        write(
            &dir.join("telnet.ini"),
            b"S:\"Protocol Name\"=Telnet\nS:\"Hostname\"=10.0.0.2\n",
        );
        let conns = load(&dir, &mut |_: &str| None).unwrap();
        let got: Vec<_> = conns
            .iter()
            .map(|c| (c.name.as_str(), c.group.as_str(), ssh_of(c).host.as_str()))
            .collect();
        assert_eq!(got, [("web", "", "10.0.0.1"), ("db", "生产", "10.0.0.3")]);

        assert_eq!(
            load(&dir.join("web.ini"), &mut |_: &str| None)
                .unwrap()
                .len(),
            1
        );
        let empty = temp_dir();
        assert!(load(&empty, &mut |_: &str| None).unwrap().is_empty());
        let _ = std::fs::remove_dir_all(dir);
        let _ = std::fs::remove_dir_all(empty);
    }
}
