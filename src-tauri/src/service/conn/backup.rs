//! 导出和导入本应用的数据：连接、密钥、登录用户、隧道、工具配置和系统设置合在一个 JSON 文件里，按英文 key 分开存放。
//! 连接密码、用户密码、私钥、私钥密码和隧道的代理密码用导出时设置的密码加密后放在 secrets 里，其余内容是明文。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::num::NonZeroU32;
use std::path::Path;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use chrono::{DateTime, Local};
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use ring::digest::{SHA256, digest};
use ring::pbkdf2;
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use super::{ConnService, ImportSource};
use crate::config::{
    AppConfig, ProxyConfig, SHELLS, TerminalConfig, ToolsConfig, TunnelConfig, UiConfig,
};
use crate::core::ssh::keyfile;
use crate::error::{self, ApiError, ApiResult};
use crate::i18n::Param;
use crate::model::tunnel::Tunnel;
use crate::model::{Account, AuthType, ConnKind, ConnParams, Connection, SshKey, validate_refs};
use crate::secrets::random;

const EXPORT_APP: &str = "rain-term";
const EXPORT_VERSION: u32 = 2;
const KDF: &str = "pbkdf2-sha256";
/// debug 构建下 PBKDF2 很慢，测试用很小的次数。
const KDF_ITERATIONS: u32 = if cfg!(test) { 1_000 } else { 600_000 };
/// 导入时不接受更大的次数，免得改坏的文件让程序长时间卡住。
const MAX_KDF_ITERATIONS: u32 = 10_000_000;
const SALT_LEN: usize = 16;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExportFile {
    app: String,
    version: u32,
    exported_at: DateTime<Local>,
    connections: Vec<Connection>,
    keys: Vec<SshKey>,
    accounts: Vec<Account>,
    /// 只在导出全部时写入，单独导出连接时没有。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tools: Option<ToolsConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    settings: Option<Settings>,
    /// 只在导出全部时写入。connId 是文件里连接的 ID。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tunnels: Option<Vec<Tunnel>>,
    secrets: Sealed,
}

/// 系统设置：界面、终端、隧道和代理。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    pub ui: UiConfig,
    pub terminal: TerminalConfig,
    /// 旧版本导出的文件没有；终端类型在本机不可用时导入时忽略。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tunnel: Option<TunnelConfig>,
    /// 旧版本导出的文件没有，导入时保持本机设置；密码在 secrets 里。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy: Option<ProxyConfig>,
}

/// 加密后的 [`SecretPayload`]：用 PBKDF2 从导出密码得到密钥，再做 AES-256-GCM 加密。
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Sealed {
    kdf: String,
    iterations: u32,
    salt: String,
    nonce: String,
    data: String,
}

/// 按导出文件里的 ID 对应的密码和私钥。
#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct SecretPayload {
    /// 连接 ID → 密码
    connections: BTreeMap<String, String>,
    keys: BTreeMap<String, KeySecret>,
    /// 登录用户 ID → 密码
    accounts: BTreeMap<String, String>,
    /// 隧道 ID → 代理密码
    tunnels: BTreeMap<String, String>,
    /// 设置里的代理密码
    #[serde(skip_serializing_if = "String::is_empty")]
    proxy: String,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct KeySecret {
    private_key: String,
    passphrase: String,
}

/// 导出或导入的数量。导入时密钥和用户只算新增的，已经存在的直接使用。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Counts {
    pub connections: usize,
    pub keys: usize,
    pub accounts: usize,
    pub tunnels: usize,
}

/// 只在当前进程记住已提交的 ID 和数量。重试仍需用密码重新打开同一份备份。
#[derive(Default)]
pub(super) struct Progress {
    counts: Counts,
    key_ids: HashMap<String, String>,
    account_ids: Option<HashMap<String, String>>,
    conn_ids: Option<HashMap<String, String>>,
    tunnels_saved: bool,
}

/// 导入的结果。文件里带的工具配置、系统设置和隧道已经校验过，由调用方保存。
#[derive(Debug)]
pub struct Imported {
    pub counts: Counts,
    pub tools: Option<ToolsConfig>,
    pub settings: Option<Settings>,
    /// connId 已换成本机新导入的连接，带代理密码。
    pub tunnels: Vec<Tunnel>,
    /// 设置里的代理密码，只在 settings 带有代理时才有。
    pub proxy_pass: Option<String>,
}

fn invalid_file() -> ApiError {
    error::IMPORT_FAILED.msg(msg!("err.import.invalidFile", "文件格式不正确"))
}

impl ConnService {
    /// 导出为一个 JSON 文件。ids 为空时导出全部连接、密钥、用户、隧道（tunnels，需带代理密码）、工具配置和系统设置；
    /// 导出部分连接时只带上它们的跳板机，以及这些连接用到的密钥和用户，不带隧道。
    pub fn export(
        &self,
        ids: &[String],
        cfg: &AppConfig,
        password: &str,
        tunnels: Vec<Tunnel>,
    ) -> ApiResult<(String, Counts)> {
        if password.is_empty() {
            return Err(
                error::EXPORT_FAILED.msg(msg!("err.export.passwordRequired", "请设置导出密码"))
            );
        }
        let conns = self.with_jumps(ids)?;
        let mut accounts = self.accounts.list()?;
        let mut keys = self.keys.list()?;
        if !ids.is_empty() {
            let used: HashSet<&str> = conns.iter().filter_map(|c| c.account_ref()).collect();
            accounts.retain(|a| used.contains(a.id.as_str()));
            let used: HashSet<&str> = conns
                .iter()
                .filter_map(|c| c.key_ref())
                .chain(
                    accounts
                        .iter()
                        .filter(|a| a.auth == AuthType::Key)
                        .map(|a| a.key_id.as_str()),
                )
                .collect();
            keys.retain(|k| used.contains(k.id.as_str()));
        }

        let mut payload = SecretPayload::default();
        let mut connections = Vec::with_capacity(conns.len());
        for mut c in conns {
            self.secrets
                .fill(&mut c)
                .map_err(|e| error::SECRET_READ_FAILED.cause(e))?;
            let password = std::mem::take(c.password_mut());
            if !password.is_empty() {
                payload.connections.insert(c.id.clone(), password);
            }
            c.clear_secrets();
            connections.push(c);
        }
        for a in &mut accounts {
            a.password.clear();
            if a.auth == AuthType::Password {
                let password = self.accounts.password(&a.id)?;
                if !password.is_empty() {
                    payload.accounts.insert(a.id.clone(), password);
                }
            }
        }
        for k in &keys {
            let (private_key, passphrase) = self.keys.material(&k.id)?;
            payload.keys.insert(
                k.id.clone(),
                KeySecret {
                    private_key,
                    passphrase,
                },
            );
        }

        let all = ids.is_empty();
        if all {
            payload.proxy = self.proxy.password()?;
        }
        let mut tunnels = if all { tunnels } else { Vec::new() };
        for t in &mut tunnels {
            let pass = std::mem::take(&mut t.proxy_pass);
            if !pass.is_empty() {
                payload.tunnels.insert(t.id.clone(), pass);
            }
            t.clear_secrets();
        }

        let counts = Counts {
            connections: connections.len(),
            keys: keys.len(),
            accounts: accounts.len(),
            tunnels: tunnels.len(),
        };
        let file = ExportFile {
            app: EXPORT_APP.into(),
            version: EXPORT_VERSION,
            exported_at: Local::now(),
            connections,
            keys,
            accounts,
            tools: all.then(|| cfg.tools.clone()),
            settings: all.then(|| Settings {
                ui: cfg.ui.clone(),
                terminal: cfg.terminal.clone(),
                tunnel: Some(cfg.tunnel.clone()),
                proxy: Some(cfg.proxy.clone()),
            }),
            tunnels: all.then_some(tunnels),
            secrets: seal(password, &payload)?,
        };
        let text =
            serde_json::to_string_pretty(&file).map_err(|e| error::EXPORT_FAILED.cause(e))?;
        Ok((text, counts))
    }

    /// ids 指定的连接和它们的整条跳板链，按列表顺序；ids 为空时返回全部。
    fn with_jumps(&self, ids: &[String]) -> ApiResult<Vec<Connection>> {
        let list = self.store.list()?;
        if ids.is_empty() {
            return Ok(list);
        }
        let by_id: HashMap<&str, &Connection> = list.iter().map(|c| (c.id.as_str(), c)).collect();
        let mut keep: HashSet<&str> = HashSet::new();
        for id in ids {
            let mut cur = Some(id.as_str());
            while let Some(id) = cur {
                let Some(c) = by_id.get(id) else { break };
                if !keep.insert(id) {
                    break;
                }
                cur = c.jump_ref();
            }
        }
        Ok(list
            .iter()
            .filter(|c| keep.contains(c.id.as_str()))
            .cloned()
            .collect())
    }

    /// 读取要导入的文件并检查是不是本应用导出的，不需要密码，用于选好文件后再询问密码。
    pub fn read_import_file(path: &Path) -> ApiResult<String> {
        let bytes = std::fs::read(path).map_err(|e| error::IMPORT_FAILED.cause(e))?;
        let text = String::from_utf8(bytes).map_err(|_| invalid_file())?;
        parse(&text)?;
        Ok(text)
    }

    /// 同一份文件在失败后可重新选择，也可用 resume 明确续传；成功后再导入则按用户意图新增。
    pub fn import_backup(
        &self,
        text: &str,
        password: &str,
        resume: Option<&str>,
        save_tunnels: impl FnOnce(Vec<Tunnel>) -> ApiResult<usize>,
        save_config: impl FnOnce(Option<ToolsConfig>, Option<Settings>, Option<String>) -> ApiResult<()>,
    ) -> ApiResult<(Counts, bool)> {
        let id = B64.encode(digest(&SHA256, text.as_bytes()));
        // 锁覆盖整次导入，避免两次重试同时执行尚未提交的步骤。
        let mut pending = self.pending_imports.lock().unwrap();
        if resume.is_some_and(|r| r != id || !pending.contains_key(r)) {
            return Err(error::IMPORT_FAILED.msg(msg!(
                "backup.resumeUnavailable",
                "备份文件已改变或导入已完成，无法继续。请核对已导入的内容。"
            )));
        }
        let mut progress = pending.remove(&id).unwrap_or_default();
        let result = self
            .import_parts(text, password, &mut progress)
            .and_then(|r| {
                if !progress.tunnels_saved {
                    progress.counts.tunnels = save_tunnels(r.tunnels)?;
                    progress.tunnels_saved = true;
                }
                let settings = r.tools.is_some() || r.settings.is_some();
                if settings {
                    save_config(r.tools, r.settings, r.proxy_pass)?;
                }
                Ok((progress.counts, settings))
            });
        let counts = progress.counts;
        match result {
            Err(e) if counts != Counts::default() => {
                pending.insert(id.clone(), progress);
                if e.code == error::IMPORT_WRONG_PASSWORD.0 {
                    return Err(e);
                }
                let mut msg = msg!(
                    "backup.partial",
                    "已导入 {connections} 个连接、{keys} 个密钥、{accounts} 个用户、{tunnels} 条隧道。退出应用前可重试未完成的部分。失败原因：{reason}",
                    connections = counts.connections,
                    keys = counts.keys,
                    accounts = counts.accounts,
                    tunnels = counts.tunnels,
                    reason = e.msg
                );
                msg.params.insert("resume", Param::Text(id));
                Err(error::IMPORT_FAILED.msg(msg))
            }
            other => other,
        }
    }

    /// 仅导入连接相关数据，隧道和设置交给调用方。
    pub fn import(&self, text: &str, password: &str) -> ApiResult<Imported> {
        self.import_parts(text, password, &mut Progress::default())
    }

    /// 密钥和用户先导入，连接里对它们的引用随之换成本机的 ID；
    /// 写入前先检查全部内容，有一项无效时什么都不导入。
    fn import_parts(
        &self,
        text: &str,
        password: &str,
        progress: &mut Progress,
    ) -> ApiResult<Imported> {
        let mut file = parse(text)?;
        let mut cfg = AppConfig {
            tools: file.tools.clone().unwrap_or_default(),
            ..Default::default()
        };
        if let Some(s) = &mut file.settings {
            // 其他系统导出的终端类型（比如 Windows 的 powershell）在本机不可用时保持本机设置。
            if s.tunnel
                .as_ref()
                .is_some_and(|t| !SHELLS.contains(&t.shell.as_str()))
            {
                s.tunnel = None;
            }
            cfg.ui = s.ui.clone();
            cfg.terminal = s.terminal.clone();
            cfg.tunnel = s.tunnel.clone().unwrap_or_default();
            cfg.proxy = s.proxy.clone().unwrap_or_default();
        }
        cfg.validate().map_err(|reason| {
            error::IMPORT_FAILED.msg(msg!(
                "err.import.invalidSettings",
                "系统设置无效：{reason}",
                reason
            ))
        })?;
        let mut payload = open(password, &file.secrets)?;

        let mut key_secrets = Vec::with_capacity(file.keys.len());
        for k in &file.keys {
            let s = payload.keys.remove(&k.id).unwrap_or_default();
            keyfile::decode(&s.private_key, &s.passphrase).map_err(|reason| {
                let name = &k.name;
                error::IMPORT_FAILED.msg(msg!(
                    "err.import.invalidKey",
                    "密钥“{name}”无效：{reason}",
                    name,
                    reason
                ))
            })?;
            key_secrets.push(s);
        }
        let file_keys: HashSet<&str> = file.keys.iter().map(|k| k.id.as_str()).collect();
        for a in &mut file.accounts {
            a.normalize();
            let checked = a.validate().and_then(|_| {
                let known = a.auth != AuthType::Key
                    || file_keys.contains(a.key_id.as_str())
                    || self.keys.get(&a.key_id).is_ok();
                if known {
                    Ok(())
                } else {
                    Err(msg!("err.conn.keyNotFound", "所选密钥不存在，可能已被删除"))
                }
            });
            checked.map_err(|reason| {
                let name = &a.name;
                error::IMPORT_FAILED.msg(msg!(
                    "err.import.invalidAccount",
                    "用户“{name}”无效：{reason}",
                    name,
                    reason
                ))
            })?;
        }
        let snapshot = file.connections.clone();
        for c in &mut file.connections {
            c.clear_secrets();
            c.normalize();
            c.validate()
                .and_then(|_| validate_refs(c, &snapshot))
                .map_err(|reason| {
                    let name = &c.name;
                    error::IMPORT_FAILED.msg(msg!(
                        "err.import.invalidConn",
                        "连接“{name}”无效：{reason}",
                        name,
                        reason
                    ))
                })?;
        }
        let tunnels = check_import_tunnels(
            file.tunnels.take().unwrap_or_default(),
            &file.connections,
            &mut payload,
        )?;

        let counts = &mut progress.counts;
        let key_ids = &mut progress.key_ids;
        for (k, s) in file.keys.iter().zip(key_secrets) {
            if key_ids.contains_key(&k.id) {
                continue;
            }
            let (saved, existed) = self.keys.add(&k.name, &s.private_key, &s.passphrase)?;
            if !existed {
                counts.keys += 1;
            }
            key_ids.insert(k.id.clone(), saved.id);
        }
        let account_ids = match &progress.account_ids {
            Some(ids) => ids,
            None => {
                let accounts = file
                    .accounts
                    .into_iter()
                    .map(|mut a| {
                        if let Some(id) = key_ids.get(&a.key_id) {
                            a.key_id = id.clone();
                        }
                        let password = payload.accounts.remove(&a.id).unwrap_or_default();
                        (a, password)
                    })
                    .collect();
                let (ids, added) = self.accounts.import(accounts)?;
                counts.accounts = added;
                progress.account_ids.insert(ids)
            }
        };

        if progress.conn_ids.is_none() && !file.connections.is_empty() {
            let mut conns = file.connections;
            for c in &mut conns {
                let account = c.account_ref_mut();
                if let Some(id) = account_ids.get(account.as_str()) {
                    *account = id.clone();
                }
                if let ConnParams::Ssh(p) = &mut c.params
                    && let Some(id) = key_ids.get(&p.key_id)
                {
                    p.key_id = id.clone();
                }
                if let Some(password) = payload.connections.remove(&c.id) {
                    *c.password_mut() = password;
                }
            }
            let (count, conn_ids) = self.commit_import_ids(conns, ImportSource::Rain)?;
            counts.connections = count;
            progress.conn_ids = Some(conn_ids);
        }
        let mut tunnels = tunnels;
        if let Some(conn_ids) = &progress.conn_ids {
            for t in &mut tunnels {
                t.conn_id = conn_ids.get(&t.conn_id).cloned().unwrap_or_default();
            }
        }
        tunnels.retain(|t| !t.conn_id.is_empty());
        info!(
            keys = counts.keys,
            accounts = counts.accounts,
            "连接数据已导入"
        );
        let proxy_pass = file
            .settings
            .as_ref()
            .and_then(|s| s.proxy.as_ref())
            .map(|_| std::mem::take(&mut payload.proxy));
        Ok(Imported {
            counts: *counts,
            tools: file.tools,
            settings: file.settings,
            tunnels,
            proxy_pass,
        })
    }
}

/// 校验文件里的隧道并填入代理密码。使用的连接不在文件里或不是 SSH 连接时跳过这条隧道，其他问题整体不导入。
fn check_import_tunnels(
    list: Vec<Tunnel>,
    conns: &[Connection],
    payload: &mut SecretPayload,
) -> ApiResult<Vec<Tunnel>> {
    let ssh: HashSet<&str> = conns
        .iter()
        .filter(|c| c.kind() == ConnKind::Ssh)
        .map(|c| c.id.as_str())
        .collect();
    let mut out = Vec::with_capacity(list.len());
    for mut t in list {
        if !ssh.contains(t.conn_id.as_str()) {
            warn!(tunnel = %t.name, conn_id = %t.conn_id, "隧道使用的 SSH 连接不在导入文件里，跳过");
            continue;
        }
        t.clear_secrets();
        t.proxy_pass = payload.tunnels.remove(&t.id).unwrap_or_default();
        t.normalize();
        t.validate().map_err(|reason| {
            let name = &t.name;
            error::IMPORT_FAILED.msg(msg!(
                "err.import.invalidTunnel",
                "隧道“{name}”无效：{reason}",
                name,
                reason
            ))
        })?;
        out.push(t);
    }
    Ok(out)
}

fn is_our_app(app: &str) -> bool {
    app == EXPORT_APP
}

/// 只接受本应用当前的导出格式。
fn parse(text: &str) -> ApiResult<ExportFile> {
    let text = text.trim_start_matches('\u{feff}');
    let value: serde_json::Value = serde_json::from_str(text).map_err(|_| invalid_file())?;
    let ours = value
        .get("app")
        .and_then(|v| v.as_str())
        .is_some_and(is_our_app)
        && value.get("version").and_then(|v| v.as_u64()) == Some(EXPORT_VERSION as u64);
    if !ours {
        return Err(invalid_file());
    }
    serde_json::from_value(value).map_err(|e| {
        error::IMPORT_FAILED.msg(msg!("err.import.invalidFile", "文件格式不正确").with_cause(e))
    })
}

fn derive_key(password: &str, salt: &[u8], iterations: NonZeroU32) -> LessSafeKey {
    let mut key = [0u8; 32];
    pbkdf2::derive(
        pbkdf2::PBKDF2_HMAC_SHA256,
        iterations,
        salt,
        password.as_bytes(),
        &mut key,
    );
    LessSafeKey::new(UnboundKey::new(&AES_256_GCM, &key).expect("AES-256 密钥长度固定为 32"))
}

fn seal(password: &str, payload: &SecretPayload) -> ApiResult<Sealed> {
    let failed = |e: String| error::EXPORT_FAILED.cause(e);
    let salt = random::<SALT_LEN>().map_err(failed)?;
    let nonce = random::<NONCE_LEN>().map_err(failed)?;
    let iterations = NonZeroU32::new(KDF_ITERATIONS).expect("次数大于 0");
    let key = derive_key(password, &salt, iterations);
    let mut buf = serde_json::to_vec(payload).map_err(|e| error::EXPORT_FAILED.cause(e))?;
    key.seal_in_place_append_tag(Nonce::assume_unique_for_key(nonce), Aad::empty(), &mut buf)
        .map_err(|_| failed("加密失败".into()))?;
    Ok(Sealed {
        kdf: KDF.into(),
        iterations: KDF_ITERATIONS,
        salt: B64.encode(salt),
        nonce: B64.encode(nonce),
        data: B64.encode(buf),
    })
}

fn open(password: &str, sealed: &Sealed) -> ApiResult<SecretPayload> {
    let iterations = NonZeroU32::new(sealed.iterations)
        .filter(|n| sealed.kdf == KDF && n.get() <= MAX_KDF_ITERATIONS)
        .ok_or_else(invalid_file)?;
    let salt = B64.decode(&sealed.salt).map_err(|_| invalid_file())?;
    let nonce: [u8; NONCE_LEN] = B64
        .decode(&sealed.nonce)
        .ok()
        .and_then(|n| n.try_into().ok())
        .ok_or_else(invalid_file)?;
    let mut buf = B64.decode(&sealed.data).map_err(|_| invalid_file())?;
    let key = derive_key(password, &salt, iterations);
    let plain = key
        .open_in_place(Nonce::assume_unique_for_key(nonce), Aad::empty(), &mut buf)
        .map_err(|_| error::IMPORT_WRONG_PASSWORD.err())?;
    serde_json::from_slice(plain).map_err(|_| invalid_file())
}

#[cfg(test)]
mod tests {
    use super::super::tests::{Fixture, create, fixture, with_jump, write_file};
    use super::*;
    use crate::core::ssh::keyfile::KeyKind;
    use crate::model::tests::{rdp, rdp_of, ssh, ssh_of, ssh_of_mut};
    use crate::model::{AccountScope, KeyImportReq, SaveAccountReq};

    fn import_key(f: &Fixture, passphrase: &str) -> SshKey {
        f.svc
            .keys
            .import(KeyImportReq {
                name: "k".into(),
                content: keyfile::generate(KeyKind::Ed25519, "", passphrase).unwrap(),
                passphrase: passphrase.into(),
            })
            .unwrap()
    }

    fn save_account(f: &Fixture, a: Account) -> Account {
        f.svc
            .save_account(SaveAccountReq {
                account: a,
                ..Default::default()
            })
            .unwrap()
            .account
    }

    /// 准备一份数据：跳板机 a、用登录用户 ops（带密码）经 a 登录的 b、用密钥的 k，以及无关的 x。
    fn sample(f: &Fixture) -> (Connection, Connection, Connection, SshKey) {
        let key = import_key(f, "kp");
        let ops = save_account(
            f,
            Account {
                user: "ops".into(),
                password: "apw".into(),
                ..Default::default()
            },
        );
        save_account(
            f,
            Account {
                user: "unused".into(),
                ..Default::default()
            },
        );
        let a = create(&f.svc, ssh("a", "")).conn;
        let mut b = with_jump(ssh("b", ""), &a.id);
        ssh_of_mut(&mut b).account_id = ops.id.clone();
        let b = create(&f.svc, b).conn;
        let mut k = ssh("k", "");
        let p = ssh_of_mut(&mut k);
        p.auth = AuthType::Key;
        p.key_id = key.id.clone();
        let k = create(&f.svc, k).conn;
        create(&f.svc, rdp("x", ""));
        (a, b, k, key)
    }

    #[test]
    fn export_all_and_import_elsewhere() {
        let src = fixture();
        let (_, _, _, key) = sample(&src);
        let mut cfg = AppConfig::default();
        cfg.ui.theme = "dark".into();
        cfg.terminal.font_size = 16;
        cfg.tools.sftp.sudo = true;
        let (text, counts) = src.svc.export(&[], &cfg, "export-pw", Vec::new()).unwrap();
        assert_eq!(
            counts,
            Counts {
                connections: 4,
                keys: 1,
                accounts: 2,
                tunnels: 0
            }
        );
        for secret in ["\"pw\"", "\"apw\"", "PRIVATE KEY", "\"kp\""] {
            assert!(!text.contains(secret), "导出文件里没有明文 {secret}");
        }
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        for k in [
            "connections",
            "keys",
            "accounts",
            "tools",
            "settings",
            "secrets",
        ] {
            assert!(value.get(k).is_some(), "导出文件有 {k}");
        }

        let dst = fixture();
        let err = dst.svc.import(&text, "wrong").unwrap_err();
        assert_eq!(err.code, error::IMPORT_WRONG_PASSWORD.0);
        assert!(dst.svc.list().unwrap().is_empty(), "密码不对时什么都不导入");

        let r = dst.svc.import(&text, "export-pw").unwrap();
        assert_eq!(r.counts, counts);
        assert_eq!(r.tools, Some(cfg.tools.clone()));
        let settings = r.settings.unwrap();
        assert_eq!(settings.ui.theme, "dark");
        assert_eq!(settings.terminal.font_size, 16);

        let list = dst.svc.list().unwrap();
        let by_name = |n: &str| list.iter().find(|v| v.conn.name == n).unwrap().conn.clone();
        let (a2, b2, k2) = (by_name("a"), by_name("b"), by_name("k"));
        assert_eq!(b2.jump_ref(), Some(a2.id.as_str()));
        let got = dst.svc.resolve(&b2.id).unwrap();
        assert_eq!(
            (ssh_of(&got).user.as_str(), ssh_of(&got).password.as_str()),
            ("ops", "apw"),
            "登录用户和密码一起导入"
        );
        assert_eq!(
            ssh_of(&dst.svc.resolve(&a2.id).unwrap()).password,
            "pw",
            "连接密码一起导入"
        );
        assert_eq!(
            rdp_of(&dst.svc.resolve(&by_name("x").id).unwrap()).password,
            "pw"
        );
        let got = dst.svc.resolve(&k2.id).unwrap();
        let p = ssh_of(&got);
        assert_eq!(p.key_passphrase, "kp");
        assert_eq!(
            p.key_data,
            src.svc.keys.material(&key.id).unwrap().0,
            "私钥一起导入"
        );
        assert_eq!(
            dst.svc.keys.get(&p.key_id).unwrap().fingerprint,
            key.fingerprint
        );

        // 再导入一次：连接照常新增，同一个密钥和相同的用户不重复添加。
        let r = dst.svc.import(&text, "export-pw").unwrap();
        assert_eq!(
            r.counts,
            Counts {
                connections: 4,
                keys: 0,
                accounts: 0,
                tunnels: 0
            }
        );
        assert_eq!(dst.svc.accounts.list().unwrap().len(), 2);
        assert_eq!(dst.svc.keys.list().unwrap().len(), 1);
    }

    #[test]
    fn retry_after_tunnel_and_settings_failures_keeps_committed_rows() {
        use crate::model::tunnel::TunnelType;
        use crate::model::tunnel::tests::tunnel;

        let src = fixture();
        let a = create(&src.svc, ssh("a", "")).conn;
        let mut t = tunnel(TunnelType::Dynamic, &a.id);
        t.id = "t1".into();
        t.proxy_user = "user".into();
        t.proxy_pass = "tunnel-secret".into();
        let mut cfg = AppConfig::default();
        cfg.ui.theme = "dark".into();
        let (text, expected) = src.svc.export(&[], &cfg, "p", vec![t]).unwrap();
        let dst = fixture();
        let svc = &dst.svc;
        let first = svc
            .import_backup(
                &text,
                "p",
                None,
                |_| Err(error::TUNNEL_FILE_IO.err()),
                |_, _, _| panic!("隧道失败后不改设置"),
            )
            .unwrap_err();
        assert_eq!(first.msg.i18n, "backup.partial");
        assert_eq!(first.msg.params["connections"].to_string(), "1");
        assert_eq!(first.msg.params["tunnels"].to_string(), "0");
        let retry = first.msg.params["resume"].to_string();
        let id = svc.list().unwrap()[0].conn.id.clone();
        assert_ne!(id, a.id);
        create(svc, ssh("unrelated", ""));

        // 原路径换了文件，或重试时密码错误，都不能提交新数据或丢掉原进度。
        let reject = |text: &str, password: &str| {
            svc.import_backup(
                text,
                password,
                Some(&retry),
                |_| unreachable!(),
                |_, _, _| unreachable!(),
            )
            .unwrap_err()
        };
        assert_eq!(
            reject(&format!("{text}\n"), "p").msg.i18n,
            "backup.resumeUnavailable"
        );
        assert_eq!(reject(&text, "wrong").code, error::IMPORT_WRONG_PASSWORD.0);

        let mut saved = Vec::new();
        let second = svc
            .import_backup(
                &text,
                "p",
                Some(&retry),
                |tunnels| {
                    saved.extend(tunnels);
                    Ok(saved.len())
                },
                |_, _, _| Err(error::SERVICE_ERROR.cause("write failed")),
            )
            .unwrap_err();
        assert_eq!(second.msg.params["tunnels"].to_string(), "1");
        assert!(second.msg.text().contains("write failed"));
        assert!(
            !serde_json::to_string(&second)
                .unwrap()
                .contains("tunnel-secret")
        );
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].conn_id, id);
        assert_eq!(saved[0].proxy_pass, "tunnel-secret");

        // 关闭对话框后重新选择原文件，也只重试设置。
        let result = svc
            .import_backup(
                &text,
                "p",
                None,
                |_| panic!("不能重复导入隧道"),
                |_, settings, _| {
                    assert_eq!(settings.unwrap().ui.theme, "dark");
                    Ok(())
                },
            )
            .unwrap();
        assert_eq!(result, (expected, true));
        assert_eq!(reject(&text, "p").msg.i18n, "backup.resumeUnavailable");
        assert_eq!(svc.list().unwrap().len(), 2);
        assert_eq!(svc.get(&id).unwrap().conn.name, "a");
        // 成功后主动再导入仍然新增。
        svc.import_backup(&text, "p", None, |t| Ok(t.len()), |_, _, _| Ok(()))
            .unwrap();
        assert_eq!(svc.list().unwrap().len(), 3);
    }

    #[test]
    fn retry_after_config_io_failure_preserves_connection_and_tunnel_ids() {
        use crate::config;
        use crate::model::tunnel::TunnelType;
        use crate::model::tunnel::tests::tunnel;
        use crate::service::tunnel::TunnelService;
        use crate::store::TunnelStore;

        let src = fixture();
        let conn = create(&src.svc, ssh("a", "")).conn;
        let mut cfg = AppConfig::default();
        cfg.ui.theme = "dark".into();
        let (text, counts) = src
            .svc
            .export(&[], &cfg, "p", vec![tunnel(TunnelType::Dynamic, &conn.id)])
            .unwrap();
        let dst = fixture();
        let tunnels = TunnelService::new(
            TunnelStore::new(dst.dir.join("tunnels.json")),
            dst.svc.clone(),
            dst.svc.events.clone(),
            Default::default(),
        );
        let import = |resume: Option<&str>| {
            dst.svc.import_backup(
                &text,
                "p",
                resume,
                |list| tunnels.import(list),
                |_, settings, _| {
                    let cfg = AppConfig {
                        ui: settings.unwrap().ui,
                        ..Default::default()
                    };
                    config::save(&dst.dir, &cfg).map_err(|e| error::SETTING_SAVE_FAILED.cause(e))
                },
            )
        };

        // 用目录占住配置文件路径，让真实写盘在连接和隧道保存之后失败。
        let path = config::config_file(&dst.dir);
        std::fs::create_dir_all(&path).unwrap();
        let err = import(None).unwrap_err();
        assert_eq!(err.msg.i18n, "backup.partial");
        let resume = err.msg.params["resume"].to_string();
        let before = tunnels.export().unwrap();
        assert_eq!(before.len(), 1);
        assert_eq!(before[0].conn_id, dst.svc.list().unwrap()[0].conn.id);

        std::fs::remove_dir(path).unwrap();
        assert_eq!(import(Some(&resume)).unwrap(), (counts, true));
        assert_eq!(config::load(&dst.dir).unwrap().ui.theme, "dark");
        let conns = dst.svc.list().unwrap();
        assert_eq!(conns.len(), 1);
        assert_eq!(conns[0].conn.id, before[0].conn_id);
        let after = tunnels.export().unwrap();
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].id, before[0].id);
        assert_eq!(after[0].conn_id, before[0].conn_id);
    }

    #[test]
    fn retry_after_connection_write_failure_keeps_key_and_account_mappings() {
        let src = fixture();
        sample(&src);
        let (text, expected) = src
            .svc
            .export(&[], &AppConfig::default(), "p", vec![])
            .unwrap();
        let dst = fixture();
        let blocked = dst.dir.join("connections.json");
        std::fs::create_dir_all(&blocked).unwrap();
        let import = || {
            dst.svc
                .import_backup(&text, "p", None, |t| Ok(t.len()), |_, _, _| Ok(()))
        };
        let failure = import().unwrap_err();
        assert_eq!(failure.msg.params["keys"].to_string(), "1");
        assert_eq!(failure.msg.params["accounts"].to_string(), "2");
        assert_eq!(failure.msg.params["connections"].to_string(), "0");
        std::fs::remove_dir(blocked).unwrap();
        assert_eq!(import().unwrap(), (expected, true));
        assert_eq!(dst.svc.keys.list().unwrap().len(), 1);
        assert_eq!(dst.svc.accounts.list().unwrap().len(), 2);
        let list = dst.svc.list().unwrap();
        let resolve = |name| {
            dst.svc
                .resolve(&list.iter().find(|v| v.conn.name == name).unwrap().conn.id)
                .unwrap()
        };
        assert_eq!(ssh_of(&resolve("b")).password, "apw");
        assert_eq!(ssh_of(&resolve("k")).key_passphrase, "kp");
    }

    #[test]
    fn lookalike_accounts_keep_their_passwords() {
        let src = fixture();
        for (name, password) in [("s1", "pw1"), ("s2", "pw2")] {
            let a = save_account(
                &src,
                Account {
                    user: "root".into(),
                    password: password.into(),
                    ..Default::default()
                },
            );
            let mut c = ssh(name, "");
            ssh_of_mut(&mut c).account_id = a.id;
            create(&src.svc, c);
        }
        let (text, _) = src
            .svc
            .export(&[], &AppConfig::default(), "p", Vec::new())
            .unwrap();

        let dst = fixture();
        assert_eq!(dst.svc.import(&text, "p").unwrap().counts.accounts, 2);
        assert_eq!(
            dst.svc.import(&text, "p").unwrap().counts.accounts,
            0,
            "再次导入不重复添加"
        );
        let list = dst.svc.list().unwrap();
        assert_eq!(list.len(), 4);
        for v in list {
            let got = dst.svc.resolve(&v.conn.id).unwrap();
            let want = if v.conn.name == "s1" { "pw1" } else { "pw2" };
            assert_eq!(ssh_of(&got).password, want, "{}", v.conn.name);
        }
    }

    #[test]
    fn export_selected_takes_what_it_uses() {
        let f = fixture();
        let (a, b, _, _) = sample(&f);
        let (text, counts) = f
            .svc
            .export(
                std::slice::from_ref(&b.id),
                &AppConfig::default(),
                "p",
                Vec::new(),
            )
            .unwrap();
        assert_eq!(
            counts,
            Counts {
                connections: 2,
                keys: 0,
                accounts: 1,
                tunnels: 0
            },
            "带上跳板机和用到的用户"
        );
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        let names: Vec<&str> = value["connections"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, [a.name.as_str(), b.name.as_str()]);
        assert_eq!(value["accounts"][0]["user"], "ops");
        assert!(
            value.get("tools").is_none() && value.get("settings").is_none(),
            "单独导出时不带工具配置和系统设置"
        );

        let dst = fixture();
        let r = dst.svc.import(&text, "p").unwrap();
        assert_eq!(r.counts, counts);
        assert_eq!((r.tools, r.settings), (None, None), "导入时不改设置");
        assert_eq!(
            ssh_of(
                &dst.svc
                    .resolve(&dst.svc.list().unwrap()[1].conn.id)
                    .unwrap()
            )
            .password,
            "apw",
            "用户密码一起导入"
        );

        assert_eq!(
            f.svc
                .export(&[], &AppConfig::default(), "", Vec::new())
                .unwrap_err()
                .msg
                .i18n,
            "err.export.passwordRequired"
        );
    }

    #[test]
    fn import_checks_everything_first() {
        let f = fixture();
        let a = create(&f.svc, ssh("a", "")).conn;
        let (text, _) = f
            .svc
            .export(&[], &AppConfig::default(), "p", Vec::new())
            .unwrap();
        let mut value: serde_json::Value = serde_json::from_str(&text).unwrap();

        let mut bad = value.clone();
        bad["connections"][0]["jumpId"] = "nope".into();
        let err = f.svc.import(&bad.to_string(), "p").unwrap_err();
        assert_eq!(err.msg.i18n, "err.import.invalidConn");

        let mut bad = value.clone();
        bad["settings"]["ui"]["theme"] = "neon".into();
        assert_eq!(
            f.svc.import(&bad.to_string(), "p").unwrap_err().msg.i18n,
            "err.import.invalidSettings"
        );

        bad = value.clone();
        bad["accounts"] = serde_json::json!([{ "id": "x", "name": "d", "user": "d", "auth": "key", "keyId": "missing", "scope": "ssh" }]);
        assert_eq!(
            f.svc.import(&bad.to_string(), "p").unwrap_err().msg.i18n,
            "err.import.invalidAccount"
        );
        assert_eq!(f.svc.list().unwrap().len(), 1, "有无效内容时什么都不导入");
        assert!(f.svc.accounts.list().unwrap().is_empty());

        // 文件里的明文密码不生效，只用加密的内容。
        value["connections"][0]["password"] = "plain".into();
        f.svc.import(&value.to_string(), "p").unwrap();
        let copy = f
            .svc
            .list()
            .unwrap()
            .into_iter()
            .find(|v| v.conn.id != a.id)
            .unwrap();
        assert_eq!(
            ssh_of(&f.svc.resolve(&copy.conn.id).unwrap()).password,
            "pw"
        );
    }

    #[test]
    fn import_rejects_other_formats() {
        let f = fixture();
        let other_app = r#"{"app":"other-app","version":2,"connections":[{"kind":"ssh","host":"h","user":"u"}]}"#;
        let wrong_version = r#"{"app":"rain-term","version":1,"connections":[{"kind":"ssh","host":"h","user":"u"}]}"#;
        let array = r#"[{"kind":"ssh","host":"h","user":"u"}]"#;
        let finalshell = r#"{"id":"h1","name":"db","host":"10.0.0.1","user_name":"root","authentication_type":1,"conection_type":100}"#;
        let moba = "[Bookmarks]\nSubRep=\nbastion=#109#0%10.0.0.1%22%ops%\n";
        for text in [other_app, wrong_version, array, finalshell, moba, "{}"] {
            let path = write_file(&f, "other.json", text);
            let err = ConnService::read_import_file(&path).unwrap_err();
            assert_eq!(err.msg.i18n, "err.import.invalidFile", "{text}");
            assert_eq!(
                f.svc.import(text, "p").unwrap_err().msg.i18n,
                "err.import.invalidFile"
            );
        }
        assert!(f.svc.list().unwrap().is_empty());
    }

    #[test]
    fn proxy_settings_and_password_round_trip() {
        let src = fixture();
        let mut a = ssh("a", "");
        *a.proxy_mut() = true;
        create(&src.svc, a);
        let mut cfg = AppConfig::default();
        cfg.proxy = ProxyConfig {
            kind: "http".into(),
            host: "10.0.0.9".into(),
            port: 3128,
            user: "pu".into(),
        };
        src.svc.proxy.store_password("proxy-pw", false).unwrap();
        let (text, _) = src.svc.export(&[], &cfg, "p", Vec::new()).unwrap();
        assert!(!text.contains("proxy-pw"), "代理密码加密保存");

        let dst = fixture();
        let r = dst.svc.import(&text, "p").unwrap();
        assert_eq!(r.settings.unwrap().proxy, Some(cfg.proxy.clone()));
        assert_eq!(r.proxy_pass.as_deref(), Some("proxy-pw"));
        assert!(
            dst.svc.list().unwrap()[0].conn.proxy(),
            "连接的经代理设置一起导入"
        );

        let mut value: serde_json::Value = serde_json::from_str(&text).unwrap();
        value["settings"].as_object_mut().unwrap().remove("proxy");
        let r = fixture().svc.import(&value.to_string(), "p").unwrap();
        assert_eq!(r.proxy_pass, None, "旧文件没有代理设置时不改本机代理");
    }

    #[test]
    fn tunnels_follow_their_connections() {
        use crate::model::tunnel::TunnelType;
        use crate::model::tunnel::tests::tunnel;

        let src = fixture();
        let a = create(&src.svc, ssh("a", "")).conn;
        let x = create(&src.svc, rdp("x", "")).conn;
        let mut t1 = tunnel(TunnelType::Dynamic, &a.id);
        t1.id = "t1".into();
        t1.proxy_user = "pu".into();
        t1.proxy_pass = "proxy-secret".into();
        let mut t2 = tunnel(TunnelType::Local, &x.id);
        t2.id = "t2".into();
        let mut t3 = tunnel(TunnelType::Local, "gone");
        t3.id = "t3".into();
        let mut cfg = AppConfig::default();
        cfg.tunnel.shell = "fish".into();
        let (text, counts) = src.svc.export(&[], &cfg, "p", vec![t1, t2, t3]).unwrap();
        assert_eq!(counts.tunnels, 3);
        assert!(!text.contains("proxy-secret"), "代理密码加密保存");
        let (part, _) = src
            .svc
            .export(std::slice::from_ref(&a.id), &cfg, "p", Vec::new())
            .unwrap();
        assert!(!part.contains("\"tunnels\""), "单独导出连接时不带隧道");

        let dst = fixture();
        let r = dst.svc.import(&text, "p").unwrap();
        assert_eq!(r.settings.unwrap().tunnel.unwrap().shell, "fish");
        assert_eq!(r.tunnels.len(), 1, "连接不在文件里或不是 SSH 的隧道跳过");
        let t = &r.tunnels[0];
        let a2 = dst
            .svc
            .list()
            .unwrap()
            .into_iter()
            .find(|v| v.conn.name == "a")
            .unwrap()
            .conn;
        assert_eq!(t.conn_id, a2.id, "connId 换成新导入的连接");
        assert_eq!(t.proxy_pass, "proxy-secret");

        // 其他系统的终端类型在本机不可用时忽略，不影响导入。
        let mut value: serde_json::Value = serde_json::from_str(&text).unwrap();
        value["settings"]["tunnel"]["shell"] = "zsh".into();
        let r = dst.svc.import(&value.to_string(), "p").unwrap();
        assert_eq!(r.settings.unwrap().tunnel, None);

        value["tunnels"][0]["listenPort"] = 70000.into();
        assert_eq!(
            dst.svc
                .import(&value.to_string(), "p")
                .unwrap_err()
                .msg
                .i18n,
            "err.import.invalidTunnel"
        );
    }

    #[test]
    fn key_account_survives_without_connections() {
        let src = fixture();
        let key = import_key(&src, "");
        save_account(
            &src,
            Account {
                user: "deploy".into(),
                auth: AuthType::Key,
                key_id: key.id.clone(),
                ..Default::default()
            },
        );
        let (text, counts) = src
            .svc
            .export(&[], &AppConfig::default(), "p", Vec::new())
            .unwrap();
        assert_eq!(
            counts,
            Counts {
                connections: 0,
                keys: 1,
                accounts: 1,
                tunnels: 0
            }
        );

        let dst = fixture();
        let r = dst.svc.import(&text, "p").unwrap();
        assert_eq!(r.counts, counts, "没有连接时也导入密钥和用户");
        let accounts = dst.svc.accounts.list().unwrap();
        let new_key = dst.svc.keys.list().unwrap().remove(0);
        assert_eq!(
            accounts[0].key_id, new_key.id,
            "用户引用的密钥换成本机的 ID"
        );
        assert_eq!(accounts[0].scope, AccountScope::Ssh);
    }
}
