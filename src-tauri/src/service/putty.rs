//! PuTTY 和 KiTTY 会话导入。
//!
//! 会话保存在注册表 `HKCU\Software\SimonTatham\PuTTY\Sessions`（KiTTY 是 `HKCU\Software\9bis.com\KiTTY\Sessions`），
//! 每个会话一个子项，也可以导出成 `.reg` 文件。会话名里的空格、非 ASCII 字符等转义成 `%XX`。
//! 只导入 SSH 会话；PuTTY 不保存密码。代理类型是 SSH（PuTTY 0.77 起）时，代理主机作为跳板机。

use std::path::Path;

use super::regfile::{self, RegKey};
use super::sessions::{self, Hops, ImportKey};
use crate::i18n::Msg;
use crate::model::{ConnParams, Connection};

#[cfg(windows)]
const REGISTRY: [&str; 2] = [
    r"HKCU\Software\SimonTatham\PuTTY\Sessions",
    r"HKCU\Software\9bis.com\KiTTY\Sessions",
];
/// PuTTY 的 ProxyMethod：经另一台 SSH 服务器转发。
const PROXY_SSH: i64 = 6;

/// 读取注册表导出的 `.reg` 文件。
pub(crate) fn load_file(path: &Path, import_key: &mut ImportKey) -> Result<Vec<Connection>, Msg> {
    let text = sessions::read_text(path).ok_or_else(sessions::invalid_file)?;
    let keys = regfile::parse(&text).ok_or_else(sessions::invalid_file)?;
    Ok(from_keys(&keys, import_key))
}

/// 读取本机注册表里 PuTTY 和 KiTTY 保存的会话。
#[cfg(windows)]
pub(crate) fn load_local(import_key: &mut ImportKey) -> Result<Vec<Connection>, Msg> {
    let keys: Vec<RegKey> = REGISTRY
        .iter()
        .filter_map(|k| regfile::export(k))
        .flatten()
        .collect();
    if !keys.iter().any(|k| k.child_of("Sessions").is_some()) {
        return Err(sessions::no_local());
    }
    Ok(from_keys(&keys, import_key))
}

struct Proxy {
    conn: usize,
    host: String,
    port: i32,
    user: String,
}

fn from_keys(keys: &[RegKey], import_key: &mut ImportKey) -> Vec<Connection> {
    let mut conns = Vec::new();
    let mut proxies = Vec::new();
    for (i, k) in keys.iter().enumerate() {
        let Some(name) = k.child_of("Sessions") else {
            continue;
        };
        // WinSCP 也使用 Sessions，只检查该分支所属的软件，不检查会话名。
        let product = k.path.rsplit('\\').nth(2).unwrap_or_default();
        if !product.eq_ignore_ascii_case("PuTTY") && !product.eq_ignore_ascii_case("KiTTY") {
            continue;
        }
        let name = regfile::unmunge(name);
        let protocol = k.get("Protocol");
        if name == "Default Settings"
            || !(protocol.is_empty() || protocol.eq_ignore_ascii_case("ssh"))
        {
            continue;
        }
        let (user, host) = sessions::split_user(k.get("HostName"), k.get("UserName"));
        if host.is_empty() {
            continue;
        }
        let params = sessions::ssh_params(
            host,
            port(k, "PortNumber"),
            user,
            &[k.get("PublicKeyFile").to_string()],
            import_key,
        );
        if k.num("ProxyMethod") == Some(PROXY_SSH) && !k.get("ProxyHost").trim().is_empty() {
            proxies.push(Proxy {
                conn: conns.len(),
                host: k.get("ProxyHost").trim().to_string(),
                port: port(k, "ProxyPort"),
                user: k.get("ProxyUsername").to_string(),
            });
        }
        conns.push(Connection {
            id: format!("putty-{i}"),
            name,
            group: folder(k.get("Folder")),
            params: ConnParams::Ssh(params),
            ..Connection::default()
        });
    }
    let mut hops = Hops::default();
    for p in proxies {
        // 代理主机可以写成另一个已保存会话的名字。
        let jump = match conns.iter().find(|c| c.name == p.host) {
            Some(c) => c.id.clone(),
            None => {
                let (user, host) = sessions::split_user(&p.host, &p.user);
                hops.id_for(
                    &conns,
                    sessions::ssh_params(host, p.port, user, &[], import_key),
                )
            }
        };
        *conns[p.conn].jump_ref_mut() = jump;
    }
    conns.extend(hops.into_inner());
    sessions::finish(conns, "PuTTY")
}

fn port(k: &RegKey, name: &str) -> i32 {
    k.num(name).and_then(|n| i32::try_from(n).ok()).unwrap_or(0)
}

/// KiTTY 的会话文件夹，`Default` 表示没有分组。
fn folder(value: &str) -> String {
    let value = value.trim().replace('\\', "/");
    if value.eq_ignore_ascii_case("Default") {
        String::new()
    } else {
        value
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::AuthType;
    use crate::model::tests::ssh_of;

    const REG: &str = r#"Windows Registry Editor Version 5.00

[HKEY_CURRENT_USER\Software\SimonTatham\PuTTY\Sessions]

[HKEY_CURRENT_USER\Software\SimonTatham\PuTTY\Sessions\Default%20Settings]
"HostName"=""
"Protocol"="ssh"

[HKEY_CURRENT_USER\Software\SimonTatham\PuTTY\Sessions\bastion]
"HostName"="ops@10.0.0.1"
"PortNumber"=dword:00000016
"Protocol"="ssh"
"PublicKeyFile"="C:\\keys\\ops.ppk"

[HKEY_CURRENT_USER\Software\SimonTatham\PuTTY\Sessions\%C9%FA%B2%FA%20db]
"HostName"="10.0.0.2"
"PortNumber"=dword:000008ae
"Protocol"="ssh"
"UserName"="root"
"ProxyMethod"=dword:00000006
"ProxyHost"="bastion"
"ProxyPort"=dword:00000016

[HKEY_CURRENT_USER\Software\SimonTatham\PuTTY\Sessions\inner]
"HostName"="10.0.0.3"
"Protocol"="ssh"
"UserName"="app"
"ProxyMethod"=dword:00000006
"ProxyHost"="gw@10.9.9.9"
"ProxyPort"=dword:00000801

[HKEY_CURRENT_USER\Software\SimonTatham\PuTTY\Sessions\router]
"HostName"="10.0.0.4"
"Protocol"="telnet"

[HKEY_CURRENT_USER\Software\9bis.com\KiTTY\Sessions\kitty]
"HostName"="10.0.0.5"
"Protocol"="ssh"
"UserName"="k"
"Folder"="Prod\\Web"
"#;

    #[test]
    fn session_names_do_not_determine_the_registry_product() {
        let keys = regfile::parse(
            r#"REGEDIT4
[HKEY_CURRENT_USER\Software\SimonTatham\PuTTY\Sessions\web]
"HostName"="web"
"Protocol"="ssh"
[HKEY_CURRENT_USER\Software\SimonTatham\PUTTY\Sessions\WinSCP-DB]
"HostName"="db"
"Protocol"="SSH"
[HKEY_CURRENT_USER\Software\9bis.com\KiTTY\Sessions\winscp]
"HostName"="other"
[HKEY_CURRENT_USER\Software\Martin Prikryl\WinSCP 2\Sessions\PuTTY]
"HostName"="skip"
"Protocol"="ssh"
"#,
        )
        .unwrap();
        let conns = from_keys(&keys, &mut |_| None);
        let names: Vec<_> = conns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["web", "WinSCP-DB", "winscp"]);
    }

    #[test]
    fn parses_sessions_proxies_and_kitty_folders() {
        let keys = regfile::parse(REG).unwrap();
        let conns = from_keys(&keys, &mut |p: &str| {
            (p == r"C:\keys\ops.ppk").then(|| "k1".into())
        });
        let by = |n: &str| {
            conns
                .iter()
                .find(|c| c.name == n)
                .unwrap_or_else(|| panic!("{n}"))
        };
        let names: Vec<_> = conns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(
            names,
            ["bastion", "生产 db", "inner", "kitty", "gw@10.9.9.9"]
        );

        let b = ssh_of(by("bastion"));
        assert_eq!(
            (b.host.as_str(), b.port, b.user.as_str()),
            ("10.0.0.1", 22, "ops")
        );
        assert_eq!((b.auth, b.key_id.as_str()), (AuthType::Key, "k1"));

        let db = by("生产 db");
        assert_eq!((ssh_of(db).port, ssh_of(db).user.as_str()), (2222, "root"));
        assert_eq!(
            db.jump_ref(),
            Some(by("bastion").id.as_str()),
            "代理主机是已保存会话的名字"
        );

        let gw = by("gw@10.9.9.9");
        assert_eq!(ssh_of(gw).port, 2049);
        assert_eq!(by("inner").jump_ref(), Some(gw.id.as_str()));
        assert_eq!(by("kitty").group, "Prod/Web");
        assert!(regfile::parse("not a reg file").is_none());
    }
}
