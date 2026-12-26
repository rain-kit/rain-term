//! Tabby（原 Terminus）配置文件（`config.yaml`）导入。
//!
//! 现在的版本是 `profiles` 里 `type: ssh` 的配置，连接参数在 `options` 下，分组是 `groups` 里的 ID
//! （可以用 `parentGroupId` 嵌套，更早的版本直接写分组名），跳板是另一个配置的 ID。
//! 很早的版本是 `ssh.connections`，字段直接写在每一项上。密码一般存在系统钥匙串或保险库里，
//! 只有直接写在配置里的才会导入；整份配置加密时无法读取。

use std::collections::HashMap;
use std::path::Path;

use serde_yaml::Value;

use super::sessions::{self, ImportKey};
use crate::i18n::Msg;
use crate::model::{ConnParams, Connection};

pub(crate) fn load(path: &Path, import_key: &mut ImportKey) -> Result<Vec<Connection>, Msg> {
    let text = sessions::read_text(path).ok_or_else(sessions::invalid_file)?;
    parse(&text, import_key)
}

/// 一个 SSH 配置，字段已经从新旧两种格式里取出来。
struct Raw<'a> {
    id: &'a str,
    name: &'a str,
    group: &'a str,
    jump: &'a str,
    opts: &'a Value,
}

fn parse(text: &str, import_key: &mut ImportKey) -> Result<Vec<Connection>, Msg> {
    let doc: Value = serde_yaml::from_str(text).map_err(|_| sessions::invalid_file())?;
    let profiles = doc.get("profiles").and_then(Value::as_sequence);
    let legacy = doc
        .get("ssh")
        .and_then(|s| s.get("connections"))
        .and_then(Value::as_sequence);
    if profiles.is_none() && legacy.is_none() {
        return Err(
            if doc.get("encrypted").and_then(Value::as_bool) == Some(true) {
                sessions::encrypted()
            } else {
                sessions::invalid_file()
            },
        );
    }
    let mut raws = Vec::new();
    for p in profiles.into_iter().flatten() {
        if str_of(p, "type") != "ssh" || p.get("isTemplate").and_then(Value::as_bool) == Some(true)
        {
            continue;
        }
        let Some(opts) = p.get("options") else {
            continue;
        };
        raws.push(Raw {
            id: str_of(p, "id"),
            name: str_of(p, "name"),
            group: str_of(p, "group"),
            jump: str_of(opts, "jumpHost"),
            opts,
        });
    }
    for c in legacy.into_iter().flatten() {
        raws.push(Raw {
            id: str_of(c, "name"),
            name: str_of(c, "name"),
            group: str_of(c, "group"),
            jump: str_of(c, "jumpHost"),
            opts: c,
        });
    }
    let groups = Groups::of(&doc);
    let mut conns: Vec<Connection> = Vec::new();
    for (i, r) in raws.iter().enumerate() {
        let host = str_of(r.opts, "host");
        if host.is_empty() {
            continue;
        }
        let port = r
            .opts
            .get("port")
            .and_then(Value::as_i64)
            .and_then(|p| i32::try_from(p).ok())
            .unwrap_or(0);
        let mut keys: Vec<String> = r
            .opts
            .get("privateKeys")
            .and_then(Value::as_sequence)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(key_path)
            .collect();
        keys.push(key_path(str_of(r.opts, "privateKey")));
        let mut params = sessions::ssh_params(
            host.to_string(),
            port,
            str_of(r.opts, "user").to_string(),
            &keys,
            import_key,
        );
        params.password = str_of(r.opts, "password").to_string();
        params.init_dir = str_of(r.opts, "cwd").to_string();
        let jump = raws
            .iter()
            .position(|j| !r.jump.is_empty() && (j.id == r.jump || j.name == r.jump))
            .map(|j| format!("tabby-{j}"))
            .unwrap_or_default();
        params.jump_id = jump;
        conns.push(Connection {
            id: format!("tabby-{i}"),
            name: r.name.to_string(),
            group: groups.path(r.group),
            params: ConnParams::Ssh(params),
            ..Connection::default()
        });
    }
    Ok(sessions::finish(conns, "Tabby"))
}

fn str_of<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("").trim()
}

/// 私钥写成 `file:///C:/keys/id_rsa` 这样的地址时取出文件路径。
fn key_path(value: &str) -> String {
    let value = value.trim();
    let Some(path) = value.strip_prefix("file://") else {
        return value.to_string();
    };
    let b = path.as_bytes();
    let path = if b.len() > 2 && b[0] == b'/' && b[2] == b':' {
        &path[1..]
    } else {
        path
    };
    super::regfile::unmunge(path)
}

/// 分组 ID 到 (名字, 上级分组 ID)。
struct Groups<'a>(HashMap<&'a str, (&'a str, &'a str)>);

impl<'a> Groups<'a> {
    fn of(doc: &'a Value) -> Self {
        let map = doc
            .get("groups")
            .and_then(Value::as_sequence)
            .into_iter()
            .flatten()
            .map(|g| {
                (
                    str_of(g, "id"),
                    (str_of(g, "name"), str_of(g, "parentGroupId")),
                )
            })
            .filter(|(id, _)| !id.is_empty())
            .collect();
        Groups(map)
    }

    /// 分组 ID 换成 `上级/下级` 的名字；找不到这个 ID 时它本身就是分组名（旧版本）。
    fn path(&self, id: &str) -> String {
        let mut names = Vec::new();
        let mut cur = id;
        while let Some((name, parent)) = self.0.get(cur) {
            if names.len() > 16 {
                break;
            }
            names.push(*name);
            cur = parent;
        }
        if names.is_empty() {
            return id.to_string();
        }
        names.reverse();
        names.join("/")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::AuthType;
    use crate::model::tests::ssh_of;

    #[test]
    fn parses_profiles_groups_and_jumps() {
        let text = r#"
version: 3
groups:
  - id: g1
    name: 生产
  - id: g2
    name: 数据库
    parentGroupId: g1
profiles:
  - type: local
    name: PowerShell
    options: { command: powershell }
  - type: ssh
    id: "ssh:custom:bastion:1"
    name: bastion
    group: g1
    options:
      host: 10.0.0.1
      user: ops
      auth: publicKey
      privateKeys:
        - file:///C:/Users/me/.ssh/id_rsa
  - type: ssh
    id: "ssh:custom:db:2"
    name: db
    group: g2
    options:
      host: 10.0.0.2
      port: 2222
      user: root
      password: pw
      jumpHost: "ssh:custom:bastion:1"
  - type: ssh
    name: old-group
    group: 测试
    options: { host: 10.0.0.3, user: t }
"#;
        let conns = parse(text, &mut |p: &str| {
            (p == "C:/Users/me/.ssh/id_rsa").then(|| "k1".into())
        })
        .unwrap();
        let got: Vec<_> = conns
            .iter()
            .map(|c| (c.name.as_str(), c.group.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                ("bastion", "生产"),
                ("db", "生产/数据库"),
                ("old-group", "测试")
            ]
        );
        assert_eq!(
            (ssh_of(&conns[0]).auth, ssh_of(&conns[0]).key_id.as_str()),
            (AuthType::Key, "k1")
        );
        let db = ssh_of(&conns[1]);
        assert_eq!(
            (db.port, db.user.as_str(), db.password.as_str()),
            (2222, "root", "pw")
        );
        assert_eq!(conns[1].jump_ref(), Some(conns[0].id.as_str()));
    }

    #[test]
    fn parses_legacy_connections_and_rejects_others() {
        let text = "ssh:\n  connections:\n    - name: a\n      host: 10.0.0.1\n      user: u\n      group: G\n    - name: b\n      host: 10.0.0.2\n      user: u\n      jumpHost: a\n";
        let conns = parse(text, &mut |_: &str| None).unwrap();
        assert_eq!(conns.len(), 2);
        assert_eq!(conns[0].group, "G");
        assert_eq!(conns[1].jump_ref(), Some(conns[0].id.as_str()));

        let none = &mut |_: &str| None;
        assert_eq!(
            parse("encrypted: true\nvault: {}\n", none)
                .unwrap_err()
                .i18n,
            "err.import.encrypted"
        );
        assert_eq!(
            parse("hello", none).unwrap_err().i18n,
            "err.import.invalidFile"
        );
        assert_eq!(
            parse("a: [", none).unwrap_err().i18n,
            "err.import.invalidFile"
        );
    }
}
