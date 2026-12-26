//! electerm 书签导入。
//!
//! 支持 electerm 书签「导出」得到的 JSON（`{ bookmarks, bookmarkGroups }`，或只有书签的数组），
//! 也支持旧版本数据目录里的 `electerm.bookmarks.nedb`（每行一个 JSON）。导入 SSH 和远程桌面。
//! 导出的密码是明文；带 `passwordEncrypted` 的旧数据按 electerm 的字符位移解开。私钥一般直接写在书签里，
//! 也可能是私钥文件路径，导入密钥管理。`connectionHoppings` 是依次经过的跳板机。
//! 分组是 `bookmarkGroups` 里的 `bookmarkIds` / `bookmarkGroupIds`，默认分组 `default` 当作不分组。

use std::collections::HashMap;
use std::path::Path;

use serde_json::Value;

use super::finalshell::ImportKey;
use super::sessions::{self, Hops};
use crate::core::ssh::keyfile::MAX_KEY_SIZE;
use crate::i18n::Msg;
use crate::model::{AuthType, ConnParams, Connection, RdpParams, SshParams};

const DEFAULT_GROUP: &str = "default";
/// 书签有跳板机但还没处理到时先填这个，免得被当成直接连接的跳板复用。
const PENDING_JUMP: &str = "electerm-pending";

pub(crate) fn load(path: &Path, import_key: &mut ImportKey) -> Result<Vec<Connection>, Msg> {
    let text = sessions::read_text(path).ok_or_else(sessions::invalid_file)?;
    parse(&text, import_key)
}

fn parse(text: &str, import_key: &mut ImportKey) -> Result<Vec<Connection>, Msg> {
    // 导出文件的书签可以是空的；按行读的 nedb 至少要有一条像书签的记录。
    let (bookmarks, groups, known) = match serde_json::from_str::<Value>(text) {
        Ok(Value::Array(list)) => {
            let empty = list.is_empty();
            (list, Vec::new(), empty)
        }
        Ok(Value::Object(mut o)) if o.contains_key("bookmarks") => {
            let mut take = |k: &str| match o.remove(k) {
                Some(Value::Array(a)) => a,
                _ => Vec::new(),
            };
            (take("bookmarks"), take("bookmarkGroups"), true)
        }
        _ => {
            let lines: Vec<Value> = text
                .lines()
                .filter_map(|l| serde_json::from_str::<Value>(l.trim()).ok())
                .filter(Value::is_object)
                .collect();
            let known = lines.iter().any(|b| b.get("host").is_some());
            (latest_records(lines), Vec::new(), known)
        }
    };
    if !known && !bookmarks.iter().any(|b| b.get("host").is_some()) {
        return Err(sessions::invalid_file());
    }
    let groups = Groups::of(&groups);
    let mut conns = Vec::new();
    let mut hoppings = Vec::new();
    for b in &bookmarks {
        let kind = str_of(b, "type");
        let host = str_of(b, "host");
        if host.is_empty() {
            continue;
        }
        let id = format!("electerm-{}", conns.len());
        let group = [str_of(b, "id"), str_of(b, "_id")]
            .into_iter()
            .find(|i| !i.is_empty())
            .map(|i| groups.path_of_bookmark(i))
            .unwrap_or_default();
        let params = match kind {
            "" | "ssh" => {
                let mut p = ssh(b, &title(b), import_key);
                p.init_dir = str_of(b, "startDirectoryRemote").to_string();
                let mut hops = b
                    .get("connectionHoppings")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                hops.retain(|h| !str_of(h, "host").is_empty());
                if !hops.is_empty() {
                    p.jump_id = PENDING_JUMP.into();
                    hoppings.push((conns.len(), hops));
                }
                ConnParams::Ssh(p)
            }
            "rdp" => ConnParams::Rdp(RdpParams {
                host: host.to_string(),
                port: port(b),
                user: match (str_of(b, "domain"), str_of(b, "username")) {
                    ("", u) | (_, u @ "") => u.to_string(),
                    (d, u) => format!("{d}\\{u}"),
                },
                password: password(b, "password"),
                ..RdpParams::default()
            }),
            _ => continue,
        };
        conns.push(Connection {
            id,
            name: title(b),
            group,
            note: str_of(b, "description").to_string(),
            params,
            ..Connection::default()
        });
    }
    // 跳数少的先处理，跳数多的才能复用它们。
    hoppings.sort_by_key(|(_, hops)| hops.len());
    let mut extra = Hops::default();
    for (idx, hops) in hoppings {
        let mut previous = String::new();
        for h in &hops {
            let mut p = ssh(
                h,
                &format!("{}@{}", str_of(h, "username"), str_of(h, "host")),
                import_key,
            );
            p.jump_id = previous.clone();
            let id = extra.id_for(&conns, p);
            previous = id;
        }
        *conns[idx].jump_ref_mut() = previous;
    }
    conns.extend(extra.into_inner());
    Ok(sessions::finish(conns, "electerm"))
}

/// nedb 文件只追加不修改：同一个 `_id` 以最后一条为准，最后一条带 `$$deleted` 的已经删除。
fn latest_records(lines: Vec<Value>) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::with_capacity(lines.len());
    let mut index: HashMap<String, usize> = HashMap::new();
    for v in lines {
        let id = str_of(&v, "_id").to_string();
        if id.is_empty() {
            out.push(v);
        } else if let Some(&i) = index.get(&id) {
            out[i] = v;
        } else {
            index.insert(id, out.len());
            out.push(v);
        }
    }
    out.retain(|v| v.get("$$deleted").and_then(Value::as_bool) != Some(true));
    out
}

fn str_of<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("").trim()
}

fn title(b: &Value) -> String {
    str_of(b, "title").to_string()
}

fn port(b: &Value) -> i32 {
    match b.get("port") {
        Some(Value::Number(n)) => n.as_i64().and_then(|p| i32::try_from(p).ok()).unwrap_or(0),
        Some(Value::String(s)) => s.trim().parse().unwrap_or(0),
        _ => 0,
    }
}

/// 书签和跳板机共用：地址、用户、密码和私钥。私钥导入不了时改用密码认证。
fn ssh(b: &Value, key_name: &str, import_key: &mut ImportKey) -> SshParams {
    let mut p = sessions::ssh_params(
        str_of(b, "host").to_string(),
        port(b),
        str_of(b, "username").to_string(),
        &[],
        &mut |_: &str| None,
    );
    p.password = password(b, "password");
    let key = str_of(b, "privateKey");
    if str_of(b, "authType") != "password" && !key.is_empty() {
        let text = if looks_like_key(key) {
            Some(key.to_string())
        } else {
            read_key_file(key)
        };
        let raw = b.get("passphrase").and_then(Value::as_str).unwrap_or("");
        let id = text.and_then(|t| {
            import_key(key_name, &t, raw).or_else(|| {
                encrypted(b)
                    .then(|| import_key(key_name, &t, &decode(raw)))
                    .flatten()
            })
        });
        if let Some(id) = id {
            p.auth = AuthType::Key;
            p.key_id = id;
        }
    }
    p
}

fn looks_like_key(s: &str) -> bool {
    s.contains("-----BEGIN") || s.starts_with("PuTTY-User-Key-File")
}

fn read_key_file(path: &str) -> Option<String> {
    let path = crate::util::expand_home(path);
    if std::fs::metadata(&path).ok()?.len() > MAX_KEY_SIZE as u64 {
        return None;
    }
    std::fs::read_to_string(path).ok()
}

fn encrypted(b: &Value) -> bool {
    b.get("passwordEncrypted").and_then(Value::as_bool) == Some(true)
}

fn password(b: &Value, key: &str) -> String {
    let raw = b.get(key).and_then(Value::as_str).unwrap_or("");
    if encrypted(b) {
        decode(raw)
    } else {
        raw.to_string()
    }
}

/// electerm 旧数据的密码：第 i 个 UTF-16 码元加了 i+1。
fn decode(s: &str) -> String {
    let units: Vec<u16> = s
        .encode_utf16()
        .enumerate()
        .map(|(i, u)| u.wrapping_sub(i as u16).wrapping_sub(1))
        .collect();
    String::from_utf16_lossy(&units)
}

/// 书签 ID 到所在分组，分组 ID 到 (名字, 上级分组)。
struct Groups {
    bookmark: HashMap<String, String>,
    group: HashMap<String, (String, String)>,
}

impl Groups {
    fn of(list: &[Value]) -> Groups {
        let mut bookmark = HashMap::new();
        let mut group: HashMap<String, (String, String)> = HashMap::new();
        let ids = |g: &Value, key: &str| -> Vec<String> {
            g.get(key)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        };
        for g in list {
            let id = str_of(g, "id").to_string();
            group.entry(id.clone()).or_default().0 = str_of(g, "title").to_string();
            for b in ids(g, "bookmarkIds") {
                bookmark.entry(b).or_insert_with(|| id.clone());
            }
            for child in ids(g, "bookmarkGroupIds") {
                group.entry(child).or_default().1 = id.clone();
            }
        }
        Groups { bookmark, group }
    }

    fn path_of_bookmark(&self, id: &str) -> String {
        let mut names = Vec::new();
        let mut cur = self.bookmark.get(id).map(String::as_str);
        while let Some(g) = cur {
            if g == DEFAULT_GROUP || names.len() > 16 {
                break;
            }
            let Some((name, parent)) = self.group.get(g) else {
                break;
            };
            names.push(name.trim());
            cur = (!parent.is_empty()).then_some(parent.as_str());
        }
        names.reverse();
        names.retain(|n| !n.is_empty());
        names.join("/")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::tests::{rdp_of, ssh_of};

    fn encode(s: &str) -> String {
        let units: Vec<u16> = s
            .encode_utf16()
            .enumerate()
            .map(|(i, u)| u.wrapping_add(i as u16 + 1))
            .collect();
        String::from_utf16_lossy(&units)
    }

    #[test]
    fn decodes_legacy_passwords() {
        assert_eq!(encode("123456"), "2468:<");
        assert_eq!(decode("2468:<"), "123456");
        assert_eq!(decode(&encode("密码 pw")), "密码 pw");
    }

    #[test]
    fn parses_export_with_groups_hops_and_rdp() {
        let text = r#"{
  "bookmarkGroups": [
    { "id": "default", "title": "default", "bookmarkIds": ["b3"], "bookmarkGroupIds": ["g1"] },
    { "id": "g1", "title": "生产", "bookmarkIds": ["b1"], "bookmarkGroupIds": ["g2"] },
    { "id": "g2", "title": "数据库", "bookmarkIds": ["b2"] }
  ],
  "bookmarks": [
    { "id": "b1", "title": "web", "host": "10.0.0.1", "port": 2222, "username": "root", "password": "pw",
      "authType": "privateKey", "privateKey": "-----BEGIN OPENSSH PRIVATE KEY-----\nabc\n-----END OPENSSH PRIVATE KEY-----",
      "description": "主站", "startDirectoryRemote": "/srv" },
    { "id": "b2", "title": "db", "host": "10.0.0.2", "username": "dba", "password": "2468:<", "passwordEncrypted": true,
      "connectionHoppings": [ { "host": "10.9.0.1", "username": "a" }, { "host": "10.9.0.2", "port": 2200, "username": "b", "password": "hp" } ] },
    { "id": "b3", "type": "rdp", "title": "win", "host": "10.0.0.3", "port": 3389, "username": "admin", "domain": "CORP", "password": "rp" },
    { "id": "b4", "type": "telnet", "host": "10.0.0.4" }
  ]
}"#;
        let conns = parse(text, &mut |name: &str, key: &str, _: &str| {
            (name == "web" && key.contains("abc")).then(|| "k1".into())
        })
        .unwrap();
        let by = |n: &str| {
            conns
                .iter()
                .find(|c| c.name == n)
                .unwrap_or_else(|| panic!("{n}"))
        };
        let web = by("web");
        assert_eq!((web.group.as_str(), web.note.as_str()), ("生产", "主站"));
        let p = ssh_of(web);
        assert_eq!(
            (p.port, p.auth, p.key_id.as_str(), p.init_dir.as_str()),
            (2222, AuthType::Key, "k1", "/srv")
        );
        let db = by("db");
        assert_eq!(db.group, "生产/数据库");
        assert_eq!(ssh_of(db).password, "123456");
        let hop2 = by("b@10.9.0.2");
        assert_eq!(
            (ssh_of(hop2).port, ssh_of(hop2).password.as_str()),
            (2200, "hp")
        );
        assert_eq!(db.jump_ref(), Some(hop2.id.as_str()));
        assert_eq!(hop2.jump_ref(), Some(by("a@10.9.0.1").id.as_str()));
        let win = by("win");
        assert_eq!(win.group, "", "默认分组当作不分组");
        assert_eq!(
            (rdp_of(win).user.as_str(), rdp_of(win).password.as_str()),
            (r"CORP\admin", "rp")
        );
        assert_eq!(conns.len(), 5);
    }

    #[test]
    fn nedb_keeps_only_latest_records() {
        let none = &mut |_: &str, _: &str, _: &str| None;
        let nedb = r#"{"_id":"a","title":"a","host":"10.0.0.1","username":"u","password":"old"}
{"_id":"b","title":"b","host":"10.0.0.2","username":"u"}
{"_id":"c","title":"c","host":"10.0.0.3","username":"u"}
{"_id":"a","title":"a2","host":"10.0.0.9","username":"u","password":"new"}
{"$$deleted":true,"_id":"b"}
{"title":"no id","host":"10.0.0.4","username":"u"}
"#;
        let conns = parse(nedb, none).unwrap();
        let got: Vec<_> = conns
            .iter()
            .map(|c| (c.name.as_str(), ssh_of(c).host.as_str()))
            .collect();
        assert_eq!(
            got,
            [("a2", "10.0.0.9"), ("c", "10.0.0.3"), ("no id", "10.0.0.4")]
        );
        assert_eq!(ssh_of(&conns[0]).password, "new");

        let all_deleted = "{\"_id\":\"a\",\"host\":\"h\"}\n{\"_id\":\"a\",\"$$deleted\":true}\n";
        assert!(
            parse(all_deleted, none).unwrap().is_empty(),
            "全部删除时是空的，不是格式不对"
        );
    }

    #[test]
    fn saved_bookmark_is_a_hop_only_when_its_route_matches() {
        let hop = |h: &str| serde_json::json!({ "host": h, "username": "u" });
        let mark = |t: &str, host: &str, hops: &[&str]| {
            serde_json::json!({ "title": t, "host": host, "username": "u",
                "connectionHoppings": hops.iter().map(|h| hop(h)).collect::<Vec<_>>() })
        };
        // t1 经 a、b；b 另存为直接连接，inner 经 a 连接，t3 直接连 inner 的地址当跳板。
        let list = serde_json::json!([
            mark("t1", "10.0.0.1", &["10.9.0.1", "10.9.0.2"]),
            mark("t2", "10.0.0.2", &["10.9.0.1", "10.9.0.3"]),
            mark("t3", "10.0.0.3", &["10.9.0.3"]),
            mark("a", "10.9.0.1", &[]),
            mark("b", "10.9.0.2", &[]),
            mark("inner", "10.9.0.3", &["10.9.0.1"]),
        ]);
        let conns = parse(&list.to_string(), &mut |_: &str, _: &str, _: &str| None).unwrap();
        let by = |n: &str| conns.iter().find(|c| c.name == n).unwrap();
        let jump = |c: &Connection| {
            c.jump_ref()
                .map(|id| conns.iter().find(|c| c.id == id).unwrap())
        };

        let hop = jump(by("t1")).unwrap();
        assert_eq!(
            (hop.name.as_str(), ssh_of(hop).host.as_str()),
            ("u@10.9.0.2", "10.9.0.2")
        );
        assert_eq!(jump(hop).unwrap().id, by("a").id, "跳板 b 要经过 a");
        assert!(by("b").jump_ref().is_none(), "已保存的直接连接不变");
        assert_eq!(
            jump(by("t2")).unwrap().id,
            by("inner").id,
            "跳板对得上时直接用"
        );
        let direct = jump(by("t3")).unwrap();
        assert_ne!(direct.id, by("inner").id);
        assert!(direct.jump_ref().is_none(), "第一跳是直接连接");
        assert_eq!(jump(by("inner")).unwrap().id, by("a").id);
    }

    #[test]
    fn parses_bare_array_and_nedb_lines() {
        let none = &mut |_: &str, _: &str, _: &str| None;
        let conns = parse(r#"[{"title":"a","host":"10.0.0.1","username":"u"}]"#, none).unwrap();
        assert_eq!(conns.len(), 1);
        let nedb = "{\"_id\":\"x\",\"host\":\"10.0.0.1\",\"username\":\"root\",\"password\":\"2468:<\",\"passwordEncrypted\":true}\n{\"$$indexCreated\":{}}\n";
        let conns = parse(nedb, none).unwrap();
        assert_eq!(
            (conns[0].name.as_str(), ssh_of(&conns[0]).password.as_str()),
            ("root@10.0.0.1", "123456")
        );
        assert_eq!(
            parse("hello", none).unwrap_err().i18n,
            "err.import.invalidFile"
        );
        assert_eq!(
            parse(r#"{"a":1}"#, none).unwrap_err().i18n,
            "err.import.invalidFile"
        );
    }
}
