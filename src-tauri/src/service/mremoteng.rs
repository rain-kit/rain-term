//! mRemoteNG 连接文件（`confCons.xml`）导入。
//!
//! 连接是嵌套的 `Node`：`Type="Container"` 是文件夹（作为分组），`Type="Connection"` 是连接，导入其中的 SSH 和远程桌面。
//! 用户名、密码和域可以继承上一级文件夹（`InheritUsername="true"` 等）。
//!
//! 密码默认用 AES-GCM 加密：密钥由主密码经 PBKDF2-HMAC-SHA1 派生，内容是 盐(16) + 随机数(16) + 密文 + 标签(16)
//! 的 Base64，盐同时作为附加数据。旧版本（没有 EncryptionEngine 属性）用 AES-CBC，密钥是主密码的 MD5，
//! 内容是 IV(16) + 密文。没改过主密码时用默认的 `mR3m` 就能解开；改过时根节点的 Protected 解不开，
//! 只导入连接不导入密码。整份文件加密（FullFileEncryption）且改过主密码时无法读取。

use std::num::NonZeroU32;
use std::path::Path;

use aes_gcm::aead::consts::U16;
use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::aes::cipher::BlockCipherDecrypt;
use aes_gcm::aes::{Aes128, Aes256};
use aes_gcm::{AesGcm, Nonce};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use md5::{Digest, Md5};
use roxmltree::{Document, Node};

use super::sessions;
use crate::i18n::Msg;
use crate::model::{ConnParams, Connection, RdpParams};

const DEFAULT_PASSWORD: &str = "mR3m";
const DEFAULT_ITERATIONS: u32 = 1000;

pub(crate) fn load(path: &Path) -> Result<Vec<Connection>, Msg> {
    let text = sessions::read_text(path).ok_or_else(sessions::invalid_file)?;
    parse(&text)
}

fn parse(text: &str) -> Result<Vec<Connection>, Msg> {
    let doc = Document::parse(text).map_err(|_| sessions::invalid_file())?;
    let root = doc.root_element();
    if root.tag_name().name() != "Connections" {
        return Err(sessions::invalid_file());
    }
    let crypto = Crypto::of(root);
    let mut out = Vec::new();
    if root
        .attribute("FullFileEncryption")
        .is_some_and(|v| v.eq_ignore_ascii_case("true"))
    {
        let inner = crypto
            .as_ref()
            .and_then(|c| c.decrypt(root.text().unwrap_or("")))
            .ok_or_else(sessions::encrypted)?;
        let wrapped = format!("<Nodes>{inner}</Nodes>");
        let doc = Document::parse(&wrapped).map_err(|_| sessions::invalid_file())?;
        walk(
            doc.root_element(),
            "",
            &Inherit::default(),
            crypto.as_ref(),
            &mut out,
        );
    } else {
        walk(root, "", &Inherit::default(), crypto.as_ref(), &mut out);
    }
    Ok(sessions::finish(out, "mRemoteNG"))
}

/// 能用默认主密码解开时返回解密方式；改过主密码或用了不支持的算法时返回 None。
struct Crypto {
    gcm: bool,
    iterations: u32,
}

impl Crypto {
    fn of(root: Node) -> Option<Crypto> {
        let crypto = match root.attribute("EncryptionEngine") {
            None => Crypto {
                gcm: false,
                iterations: 0,
            },
            Some(engine) => {
                let mode = root.attribute("BlockCipherMode").unwrap_or("GCM");
                if !engine.eq_ignore_ascii_case("AES") || !mode.eq_ignore_ascii_case("GCM") {
                    return None;
                }
                let iterations = root
                    .attribute("KdfIterations")
                    .and_then(|v| v.trim().parse().ok())
                    .unwrap_or(DEFAULT_ITERATIONS);
                Crypto {
                    gcm: true,
                    iterations,
                }
            }
        };
        match root.attribute("Protected") {
            Some(p) if !p.trim().is_empty() => crypto.decrypt(p).map(|_| crypto),
            _ => Some(crypto),
        }
    }

    fn decrypt(&self, text: &str) -> Option<String> {
        let data = BASE64.decode(text.trim()).ok()?;
        let plain = if self.gcm {
            decrypt_gcm(&data, DEFAULT_PASSWORD, self.iterations)?
        } else {
            decrypt_cbc(&data, DEFAULT_PASSWORD)?
        };
        String::from_utf8(plain).ok()
    }
}

fn decrypt_gcm(data: &[u8], password: &str, iterations: u32) -> Option<Vec<u8>> {
    if data.len() < 48 {
        return None;
    }
    let (salt, rest) = data.split_at(16);
    let (nonce, msg) = rest.split_at(16);
    let mut key = [0u8; 32];
    ring::pbkdf2::derive(
        ring::pbkdf2::PBKDF2_HMAC_SHA1,
        NonZeroU32::new(iterations)?,
        salt,
        password.as_bytes(),
        &mut key,
    );
    let cipher = AesGcm::<Aes256, U16>::new(&key.into());
    let nonce = Nonce::<U16>::try_from(nonce).ok()?;
    cipher.decrypt(&nonce, Payload { msg, aad: salt }).ok()
}

fn decrypt_cbc(data: &[u8], password: &str) -> Option<Vec<u8>> {
    if data.len() < 32 || data.len() % 16 != 0 {
        return None;
    }
    let key: [u8; 16] = Md5::digest(password.as_bytes()).into();
    let aes = Aes128::new(&key.into());
    let mut out = Vec::with_capacity(data.len() - 16);
    for (prev, block) in data.chunks_exact(16).zip(data[16..].chunks_exact(16)) {
        let mut b: [u8; 16] = block.try_into().ok()?;
        let mut arr = b.into();
        aes.decrypt_block(&mut arr);
        b = arr.into();
        out.extend(b.iter().zip(prev).map(|(x, p)| x ^ p));
    }
    let pad = usize::from(*out.last()?);
    if pad == 0 || pad > 16 || !out.ends_with(&vec![pad as u8; pad]) {
        return None;
    }
    out.truncate(out.len() - pad);
    Some(out)
}

/// 上一级文件夹解析出的用户名、密码和域，供 `Inherit*="true"` 的子节点使用。
#[derive(Default, Clone)]
struct Inherit {
    user: String,
    password: String,
    domain: String,
}

impl Inherit {
    fn of(node: Node, parent: &Inherit, crypto: Option<&Crypto>) -> Inherit {
        let inherits = |name: &str| {
            node.attribute(format!("Inherit{name}").as_str())
                .is_some_and(|v| v.eq_ignore_ascii_case("true"))
        };
        let attr = |name: &str| node.attribute(name).unwrap_or("").trim().to_string();
        Inherit {
            user: if inherits("Username") {
                parent.user.clone()
            } else {
                attr("Username")
            },
            password: if inherits("Password") {
                parent.password.clone()
            } else {
                crypto
                    .zip(node.attribute("Password"))
                    .and_then(|(c, p)| c.decrypt(p))
                    .unwrap_or_default()
            },
            domain: if inherits("Domain") {
                parent.domain.clone()
            } else {
                attr("Domain")
            },
        }
    }
}

fn walk(
    parent: Node,
    group: &str,
    inherit: &Inherit,
    crypto: Option<&Crypto>,
    out: &mut Vec<Connection>,
) {
    for node in parent.children().filter(|n| n.has_tag_name("Node")) {
        let name = node.attribute("Name").unwrap_or("").trim();
        let values = Inherit::of(node, inherit, crypto);
        if node
            .attribute("Type")
            .is_some_and(|t| t.eq_ignore_ascii_case("Container"))
        {
            let sub = if group.is_empty() {
                name.to_string()
            } else {
                format!("{group}/{name}")
            };
            walk(node, &sub, &values, crypto, out);
            continue;
        }
        let host = node.attribute("Hostname").unwrap_or("").trim();
        let protocol = node.attribute("Protocol").unwrap_or("");
        let port = node
            .attribute("Port")
            .and_then(|p| p.trim().parse().ok())
            .unwrap_or(0);
        let params = match protocol.to_ascii_uppercase().as_str() {
            _ if host.is_empty() => continue,
            "SSH2" | "SSH1" => {
                let mut p = sessions::ssh_params(
                    host.to_string(),
                    port,
                    values.user,
                    &[],
                    &mut |_: &str| None,
                );
                p.password = values.password;
                ConnParams::Ssh(p)
            }
            "RDP" => ConnParams::Rdp(RdpParams {
                host: host.to_string(),
                port: if port > 0 {
                    port
                } else {
                    RdpParams::default().port
                },
                user: match (values.domain.as_str(), values.user.as_str()) {
                    ("", u) | (_, u @ "") => u.to_string(),
                    (d, u) => format!("{d}\\{u}"),
                },
                password: values.password,
                ..RdpParams::default()
            }),
            _ => continue,
        };
        out.push(Connection {
            id: format!("mrng-{}", out.len()),
            name: name.to_string(),
            group: group.to_string(),
            note: node.attribute("Descr").unwrap_or("").to_string(),
            params,
            ..Connection::default()
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::tests::{rdp_of, ssh_of};
    use aes_gcm::aes::cipher::BlockCipherEncrypt;

    fn encrypt_gcm(plain: &str, password: &str, iterations: u32) -> String {
        let salt = [7u8; 16];
        let nonce = [9u8; 16];
        let mut key = [0u8; 32];
        ring::pbkdf2::derive(
            ring::pbkdf2::PBKDF2_HMAC_SHA1,
            NonZeroU32::new(iterations).unwrap(),
            &salt,
            password.as_bytes(),
            &mut key,
        );
        let cipher = AesGcm::<Aes256, U16>::new(&key.into());
        let ct = cipher
            .encrypt(
                &Nonce::<U16>::from(nonce),
                Payload {
                    msg: plain.as_bytes(),
                    aad: &salt,
                },
            )
            .unwrap();
        BASE64.encode([&salt[..], &nonce[..], &ct].concat())
    }

    fn encrypt_cbc(plain: &str) -> String {
        let key: [u8; 16] = Md5::digest(DEFAULT_PASSWORD.as_bytes()).into();
        let aes = Aes128::new(&key.into());
        let mut data = plain.as_bytes().to_vec();
        let pad = 16 - data.len() % 16;
        data.extend(std::iter::repeat_n(pad as u8, pad));
        let mut prev = [5u8; 16];
        let mut out = prev.to_vec();
        for block in data.chunks_exact(16) {
            let mut b: [u8; 16] = std::array::from_fn(|i| block[i] ^ prev[i]);
            let mut arr = b.into();
            aes.encrypt_block(&mut arr);
            b = arr.into();
            out.extend(b);
            prev = b;
        }
        BASE64.encode(out)
    }

    fn doc(head: &str, body: &str) -> String {
        format!(
            r#"<?xml version="1.0" encoding="utf-8"?><mrng:Connections xmlns:mrng="http://mremoteng.org" Name="Connections" {head}>{body}</mrng:Connections>"#
        )
    }

    fn body(enc: impl Fn(&str) -> String) -> String {
        format!(
            r#"<Node Name="生产" Type="Container" Username="ops" Password="{}" Domain="CORP">
  <Node Name="web" Type="Connection" Descr="主站" Hostname="10.0.0.1" Protocol="SSH2" Port="2222" InheritUsername="true" InheritPassword="true" Username="x" />
  <Node Name="win" Type="Connection" Hostname="10.0.0.2" Protocol="RDP" Port="3389" Username="admin" Password="{}" InheritDomain="true" />
  <Node Name="vnc" Type="Connection" Hostname="10.0.0.3" Protocol="VNC" Port="5900" />
</Node>
<Node Name="db" Type="Connection" Hostname="10.0.0.4" Protocol="SSH2" Port="22" Username="root" Password="" />"#,
            enc("folder-pw"),
            enc("rdp-pw")
        )
    }

    fn check(conns: &[Connection], passwords: bool) {
        let names: Vec<_> = conns
            .iter()
            .map(|c| (c.name.as_str(), c.group.as_str()))
            .collect();
        assert_eq!(names, [("web", "生产"), ("win", "生产"), ("db", "")]);
        let web = ssh_of(&conns[0]);
        assert_eq!(
            (web.host.as_str(), web.port, web.user.as_str()),
            ("10.0.0.1", 2222, "ops")
        );
        assert_eq!(conns[0].note, "主站");
        let win = rdp_of(&conns[1]);
        assert_eq!((win.port, win.user.as_str()), (3389, r"CORP\admin"));
        if passwords {
            assert_eq!(web.password, "folder-pw", "继承文件夹的密码");
            assert_eq!(win.password, "rdp-pw");
        } else {
            assert!(web.password.is_empty() && win.password.is_empty());
        }
        assert!(ssh_of(&conns[2]).password.is_empty());
    }

    #[test]
    fn parses_gcm_file_with_default_password() {
        let enc = |s: &str| encrypt_gcm(s, DEFAULT_PASSWORD, 1000);
        let head = format!(
            r#"EncryptionEngine="AES" BlockCipherMode="GCM" KdfIterations="1000" FullFileEncryption="false" Protected="{}" ConfVersion="2.6""#,
            enc("ThisIsNotProtected")
        );
        check(&parse(&doc(&head, &body(enc))).unwrap(), true);

        let custom = |s: &str| encrypt_gcm(s, "my-secret", 1000);
        let head = format!(
            r#"EncryptionEngine="AES" BlockCipherMode="GCM" KdfIterations="1000" Protected="{}""#,
            custom("ThisIsProtected")
        );
        check(&parse(&doc(&head, &body(custom))).unwrap(), false);
    }

    #[test]
    fn parses_legacy_cbc_and_full_file_encryption() {
        let head = format!(
            r#"Protected="{}" ConfVersion="2.5""#,
            encrypt_cbc("ThisIsNotProtected")
        );
        check(&parse(&doc(&head, &body(encrypt_cbc))).unwrap(), true);

        let enc = |s: &str| encrypt_gcm(s, DEFAULT_PASSWORD, 10000);
        let head = r#"EncryptionEngine="AES" BlockCipherMode="GCM" KdfIterations="10000" FullFileEncryption="true""#;
        let file = doc(head, &enc(&body(enc)));
        check(&parse(&file).unwrap(), true);

        let custom = |s: &str| encrypt_gcm(s, "x", 1000);
        let head = format!(
            r#"EncryptionEngine="AES" BlockCipherMode="GCM" FullFileEncryption="true" Protected="{}""#,
            custom("ThisIsProtected")
        );
        let file = doc(&head, &custom(&body(custom)));
        assert_eq!(parse(&file).unwrap_err().i18n, "err.import.encrypted");
        assert_eq!(parse("<a/>").unwrap_err().i18n, "err.import.invalidFile");
        assert_eq!(parse("hello").unwrap_err().i18n, "err.import.invalidFile");
    }
}
