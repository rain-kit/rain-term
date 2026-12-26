//! WindTerm 会话（`user.sessions`）导入。
//!
//! 文件是 JSON 数组，每个会话的键形如 `session.label`、`session.target`。只导入 SSH 会话。
//! 用户名、密码等登录信息由 WindTerm 用主密码加密另外保存，读不到；`session.target` 写成 `user@host` 时用其中的用户名。
//! 分组用点号分隔多层。

use std::path::Path;

use serde_json::Value;

use super::sessions::{self, ImportKey};
use crate::i18n::Msg;
use crate::model::{ConnParams, Connection};

/// 私钥路径可以按系统分别设置，先用本机系统的。
#[cfg(windows)]
const KEY_FIELDS: [&str; 2] = ["ssh.identityFilePath.windows", "ssh.identityFilePath"];
#[cfg(target_os = "macos")]
const KEY_FIELDS: [&str; 2] = ["ssh.identityFilePath.macos", "ssh.identityFilePath"];
#[cfg(not(any(windows, target_os = "macos")))]
const KEY_FIELDS: [&str; 2] = ["ssh.identityFilePath.linux", "ssh.identityFilePath"];

pub(crate) fn load(path: &Path, import_key: &mut ImportKey) -> Result<Vec<Connection>, Msg> {
    let text = sessions::read_text(path).ok_or_else(sessions::invalid_file)?;
    parse(&text, import_key)
}

fn parse(text: &str, import_key: &mut ImportKey) -> Result<Vec<Connection>, Msg> {
    let list: Vec<Value> = serde_json::from_str(text).map_err(|_| sessions::invalid_file())?;
    let looks_like = |v: &Value| {
        v.as_object()
            .is_some_and(|o| o.contains_key("session.protocol"))
    };
    if !list.is_empty() && !list.iter().any(looks_like) {
        return Err(sessions::invalid_file());
    }
    let mut conns = Vec::new();
    for v in &list {
        let s = |key: &str| v.get(key).and_then(Value::as_str).unwrap_or("").trim();
        if !s("session.protocol").eq_ignore_ascii_case("SSH") {
            continue;
        }
        let (user, host) = sessions::split_user(s("session.target"), "");
        if host.is_empty() {
            continue;
        }
        let port = v
            .get("session.port")
            .and_then(Value::as_i64)
            .and_then(|p| i32::try_from(p).ok())
            .unwrap_or(0);
        let keys: Vec<String> = KEY_FIELDS.iter().map(|k| s(k).to_string()).collect();
        let params = sessions::ssh_params(host, port, user, &keys, import_key);
        conns.push(Connection {
            name: s("session.label").to_string(),
            group: s("session.group")
                .split('.')
                .map(str::trim)
                .filter(|g| !g.is_empty())
                .collect::<Vec<_>>()
                .join("/"),
            params: ConnParams::Ssh(params),
            ..Connection::default()
        });
    }
    Ok(sessions::finish(conns, "WindTerm"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::AuthType;
    use crate::model::tests::ssh_of;

    #[test]
    fn parses_ssh_sessions() {
        let text = r#"[
  { "session.label": "shell", "session.protocol": "Shell", "session.target": "C:/WINDOWS/system32/cmd.exe" },
  { "session.group": "生产.数据库", "session.label": "db", "session.port": 2222, "session.protocol": "SSH",
    "session.target": "root@10.0.0.1", "ssh.identityFilePath": "C:/keys/id_rsa" },
  { "session.label": "web", "session.protocol": "SSH", "session.target": "10.0.0.2" }
]"#;
        let conns = parse(text, &mut |p: &str| {
            (p == "C:/keys/id_rsa").then(|| "k1".into())
        })
        .unwrap();
        assert_eq!(conns.len(), 2);
        assert_eq!(
            (conns[0].name.as_str(), conns[0].group.as_str()),
            ("db", "生产/数据库")
        );
        let db = ssh_of(&conns[0]);
        assert_eq!(
            (db.host.as_str(), db.port, db.user.as_str()),
            ("10.0.0.1", 2222, "root")
        );
        assert_eq!((db.auth, db.key_id.as_str()), (AuthType::Key, "k1"));
        let web = ssh_of(&conns[1]);
        assert_eq!((web.port, web.auth), (22, AuthType::Password));
        assert!(
            !web.user.is_empty() || sessions::default_user().is_empty(),
            "没有用户名时用本机登录名"
        );

        let none = &mut |_: &str| None;
        assert!(parse("[]", none).unwrap().is_empty());
        assert_eq!(
            parse(r#"[{"a":1}]"#, none).unwrap_err().i18n,
            "err.import.invalidFile"
        );
        assert_eq!(
            parse("{}", none).unwrap_err().i18n,
            "err.import.invalidFile"
        );
    }
}
