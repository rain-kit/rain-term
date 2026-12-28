//! OpenSSH 客户端配置（通常是 `~/.ssh/config`）导入。
//!
//! 只读选中的文件和它 `Include` 到的文件，不执行 `ProxyCommand`，也不连服务器。
//! 不含通配符的 `Host` 名称各成一条连接；带 `*`、`?`、`!` 的块只当作默认值，填补具体主机没写的项。
//! 同一个别名写了几块时，后面的覆盖前面的。`Match` 块跳过。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use super::sessions::{self, ImportKey};
use crate::model::{ConnParams, Connection};

const MAX_INCLUDE_DEPTH: usize = 16;
/// 认得这些关键字才算是 ssh 配置；其他关键字照常解析，但只有它们时不算。
const KNOWN: [&str; 12] = [
    "hostname",
    "port",
    "user",
    "identityfile",
    "proxyjump",
    "proxycommand",
    "forwardagent",
    "serveraliveinterval",
    "stricthostkeychecking",
    "userknownhostsfile",
    "localforward",
    "identitiesonly",
];

struct Block {
    patterns: Vec<String>,
    /// 关键字已转成小写，参数已去掉引号。
    opts: Vec<(String, Vec<String>)>,
}

#[derive(Default)]
struct Parser {
    blocks: Vec<Block>,
    /// 后续的设置写进哪一块；在 Match 块里时为 None，设置被丢弃。
    current: Option<usize>,
    recognized: bool,
    visited: HashSet<PathBuf>,
}

/// 读取配置文件；不像 ssh 配置时返回 None。
pub(crate) fn load(path: &Path, import_key: &mut ImportKey) -> Option<Vec<Connection>> {
    let text = sessions::read_text(path)?;
    let mut p = Parser::default();
    p.visited
        .insert(path.canonicalize().unwrap_or_else(|_| path.to_path_buf()));
    let blocks = p.parse(&text, path.parent().unwrap_or(Path::new(".")))?;
    Some(build(&blocks, import_key))
}

impl Parser {
    fn parse(mut self, text: &str, dir: &Path) -> Option<Vec<Block>> {
        // 第一个 Host 之前的设置对所有主机生效。
        self.blocks.push(Block {
            patterns: vec!["*".into()],
            opts: Vec::new(),
        });
        self.current = Some(0);
        self.lines(text, dir, 0);
        self.recognized.then_some(self.blocks)
    }

    fn lines(&mut self, text: &str, dir: &Path, depth: usize) {
        for line in text.lines() {
            let Some((key, args)) = split_line(line) else {
                continue;
            };
            match key.as_str() {
                "host" => {
                    self.recognized = true;
                    self.blocks.push(Block {
                        patterns: args,
                        opts: Vec::new(),
                    });
                    self.current = Some(self.blocks.len() - 1);
                }
                "match" => {
                    self.recognized = true;
                    self.current = None;
                }
                "include" => {
                    self.recognized = true;
                    let current = self.current;
                    for arg in &args {
                        for file in include_files(arg, dir) {
                            self.include(&file, depth + 1);
                        }
                    }
                    self.current = current;
                }
                _ => {
                    self.recognized |= KNOWN.contains(&key.as_str());
                    if let Some(i) = self.current {
                        self.blocks[i].opts.push((key, args));
                    }
                }
            }
        }
    }

    fn include(&mut self, path: &Path, depth: usize) {
        let real = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        if depth > MAX_INCLUDE_DEPTH || !self.visited.insert(real) {
            return;
        }
        if let Some(text) = sessions::read_text(path) {
            self.lines(&text, path.parent().unwrap_or(Path::new(".")), depth);
        }
    }
}

/// 拆出关键字（小写）和参数。关键字和参数之间可以是空白或 =，参数可以用双引号括起来。
/// 参数开头的 # 到行尾是注释，参数中间和引号里的 # 照常保留。
fn split_line(line: &str) -> Option<(String, Vec<String>)> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let end = line
        .find(|c: char| c.is_whitespace() || c == '=')
        .unwrap_or(line.len());
    let (key, rest) = line.split_at(end);
    let rest = rest.trim_start();
    let rest = rest.strip_prefix('=').unwrap_or(rest);
    let mut args = Vec::new();
    let mut cur = String::new();
    let (mut quoted, mut has) = (false, false);
    for c in rest.chars() {
        match c {
            '#' if !quoted && !has => break,
            '"' => {
                quoted = !quoted;
                has = true;
            }
            c if c.is_whitespace() && !quoted => {
                if has {
                    args.push(std::mem::take(&mut cur));
                    has = false;
                }
            }
            c => {
                cur.push(c);
                has = true;
            }
        }
    }
    if has {
        args.push(cur);
    }
    Some((key.to_ascii_lowercase(), args))
}

/// Include 的一个参数对应的文件：相对路径相对当前文件所在目录；文件名里可以有 * 和 ?。
fn include_files(arg: &str, dir: &Path) -> Vec<PathBuf> {
    let path = crate::util::expand_home(arg);
    let path = if path.is_absolute() {
        path
    } else {
        dir.join(path)
    };
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    if !name.contains(['*', '?']) {
        return vec![path];
    }
    let Some(parent) = path.parent() else {
        return Vec::new();
    };
    let Ok(rd) = std::fs::read_dir(parent) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = rd
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter(|e| glob(&name, &e.file_name().to_string_lossy()))
        .map(|e| e.path())
        .collect();
    files.sort();
    files
}

/// * 匹配任意多个字符，? 匹配一个字符，不区分大小写。
fn glob(pattern: &str, name: &str) -> bool {
    let p: Vec<char> = pattern.to_lowercase().chars().collect();
    let n: Vec<char> = name.to_lowercase().chars().collect();
    let (mut pi, mut ni) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ni < n.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == n[ni]) {
            pi += 1;
            ni += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some((pi, ni));
            pi += 1;
        } else if let Some((sp, sn)) = star {
            pi = sp + 1;
            ni = sn + 1;
            star = Some((sp, sn + 1));
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == '*')
}

fn is_concrete(pattern: &str) -> bool {
    !pattern.is_empty() && !pattern.contains(['*', '?', '!'])
}

/// Host 行的模式是否匹配 name：有一个正向模式匹配，且没有被 ! 排除。
fn matches(patterns: &[String], name: &str) -> bool {
    let mut any = false;
    for p in patterns {
        match p.strip_prefix('!') {
            Some(neg) if glob(neg, name) => return false,
            Some(_) => {}
            None => any |= glob(p, name),
        }
    }
    any
}

#[derive(Debug, Clone, PartialEq)]
enum Proxy {
    None,
    /// 从近到远。
    Jump(Vec<String>),
    Command,
}

/// 一个主机名最终用到的设置。
#[derive(Debug, Clone, Default)]
struct Resolved {
    hostname: Option<String>,
    port: Option<String>,
    user: Option<String>,
    identity: Vec<String>,
    proxy: Option<Proxy>,
}

impl Resolved {
    /// replace 为 true 时覆盖已有的值，否则只填空着的项。
    fn apply(&mut self, key: &str, args: &[String], replace: bool) {
        let Some(first) = args.first().cloned() else {
            return;
        };
        let set = |slot: &mut Option<String>| {
            if replace || slot.is_none() {
                *slot = Some(first.clone());
            }
        };
        match key {
            "hostname" => set(&mut self.hostname),
            "port" => set(&mut self.port),
            "user" => set(&mut self.user),
            "identityfile" => self.identity.push(first.clone()),
            "proxyjump" | "proxycommand" if replace || self.proxy.is_none() => {
                self.proxy = Some(if first.eq_ignore_ascii_case("none") {
                    Proxy::None
                } else if key == "proxyjump" {
                    Proxy::Jump(
                        args.join(" ")
                            .split(',')
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                            .collect(),
                    )
                } else {
                    Proxy::Command
                });
            }
            _ => {}
        }
    }
}

fn resolve(blocks: &[Block], name: &str) -> Resolved {
    let own = |b: &Block| {
        b.patterns
            .iter()
            .any(|p| is_concrete(p) && p.eq_ignore_ascii_case(name))
    };
    let mut r = Resolved::default();
    for b in blocks
        .iter()
        .filter(|b| own(b) && matches(&b.patterns, name))
    {
        let mut seen = HashSet::new();
        for (key, args) in &b.opts {
            if key == "identityfile" || seen.insert(key.as_str()) {
                r.apply(key, args, true);
            }
        }
    }
    for b in blocks
        .iter()
        .filter(|b| !own(b) && matches(&b.patterns, name))
    {
        for (key, args) in &b.opts {
            r.apply(key, args, false);
        }
    }
    r
}

/// HostName 里的 %h 换成别名。
fn expand_host(value: &str, alias: &str) -> String {
    value
        .replace("%%", "\0")
        .replace("%h", alias)
        .replace('\0', "%")
}

/// IdentityFile 里的 %d 是用户主目录。
fn expand_identity(value: &str) -> String {
    let v = value.replace("%%", "\0");
    let v = match v.strip_prefix("%d") {
        Some(rest) => format!("~{rest}"),
        None => v,
    };
    v.replace('\0', "%")
}

/// 写错的端口当作没写，用默认的 22。
fn parse_port(s: Option<&str>) -> i32 {
    s.and_then(|p| p.trim().parse::<u16>().ok())
        .map_or(0, i32::from)
}

/// ProxyJump 的一跳：`[user@]host[:port]`，也可以写成 `ssh://user@host:port`。
#[derive(Debug, PartialEq)]
struct HopSpec {
    user: Option<String>,
    host: String,
    port: Option<String>,
}

fn parse_hop(spec: &str) -> HopSpec {
    let s = spec.trim();
    let s = s.strip_prefix("ssh://").unwrap_or(s).trim_end_matches('/');
    let (user, rest) = match s.rsplit_once('@') {
        Some((u, r)) => (Some(u.to_string()), r),
        None => (None, s),
    };
    let (host, port) = if let Some(inner) = rest.strip_prefix('[') {
        match inner.split_once(']') {
            Some((h, after)) => (h, after.strip_prefix(':')),
            None => (inner, None),
        }
    } else {
        match rest.split_once(':') {
            Some((h, p)) if !p.contains(':') => (h, Some(p)),
            _ => (rest, None),
        }
    };
    HopSpec {
        user: user.filter(|u| !u.is_empty()),
        host: host.to_string(),
        port: port.filter(|p| !p.is_empty()).map(str::to_string),
    }
}

struct Builder<'a> {
    blocks: &'a [Block],
    aliases: Vec<String>,
    resolved: Vec<Resolved>,
    /// 前面是各个别名对应的连接，顺序和 aliases 一致；后面是补出来的跳板。
    conns: Vec<Connection>,
    /// 别名自己的跳板，算过之后记下来。
    jumps: Vec<Option<String>>,
    visiting: HashSet<usize>,
    /// 补出来的跳板按（地址, 端口, 用户, 它的上一跳）去重。
    extras: HashMap<(String, i32, String, String), String>,
}

fn build(blocks: &[Block], import_key: &mut ImportKey) -> Vec<Connection> {
    let mut aliases: Vec<String> = Vec::new();
    for p in blocks.iter().flat_map(|b| &b.patterns) {
        if is_concrete(p) && !aliases.iter().any(|a| a.eq_ignore_ascii_case(p)) {
            aliases.push(p.clone());
        }
    }
    let resolved: Vec<Resolved> = aliases.iter().map(|a| resolve(blocks, a)).collect();
    let conns = aliases
        .iter()
        .zip(&resolved)
        .enumerate()
        .map(|(i, (alias, r))| {
            connection(format!("ssh-{i}"), alias, alias, r, None, None, import_key)
        })
        .collect();
    let mut b = Builder {
        blocks,
        jumps: vec![None; aliases.len()],
        aliases,
        resolved,
        conns,
        visiting: HashSet::new(),
        extras: HashMap::new(),
    };
    for i in 0..b.aliases.len() {
        let jump = b.own_jump(i, import_key);
        set_jump(&mut b.conns[i], jump);
    }
    sessions::finish(b.conns, "OpenSSH")
}

fn connection(
    id: String,
    name: &str,
    alias: &str,
    r: &Resolved,
    user: Option<&str>,
    port: Option<&str>,
    import_key: &mut ImportKey,
) -> Connection {
    let host = r
        .hostname
        .as_deref()
        .map(|h| expand_host(h, alias))
        .unwrap_or_else(|| alias.to_string());
    let keys: Vec<String> = r.identity.iter().map(|k| expand_identity(k)).collect();
    let params = sessions::ssh_params(
        host,
        parse_port(port.or(r.port.as_deref())),
        user.or(r.user.as_deref()).unwrap_or_default().to_string(),
        &keys,
        import_key,
    );
    Connection {
        id,
        name: name.to_string(),
        params: ConnParams::Ssh(params),
        ..Connection::default()
    }
}

fn set_jump(c: &mut Connection, jump: String) {
    if let ConnParams::Ssh(p) = &mut c.params {
        p.jump_id = jump;
    }
}

impl Builder<'_> {
    fn alias_index(&self, name: &str) -> Option<usize> {
        self.aliases
            .iter()
            .position(|a| a.eq_ignore_ascii_case(name))
    }

    /// 别名 i 自己配置的跳板；互相引用成环时，正在算的那一个当作没有跳板。
    fn own_jump(&mut self, i: usize, import_key: &mut ImportKey) -> String {
        if let Some(j) = &self.jumps[i] {
            return j.clone();
        }
        if !self.visiting.insert(i) {
            return String::new();
        }
        let jump = match self.resolved[i].proxy.clone() {
            Some(Proxy::Jump(hops)) => {
                let mut prev = String::new();
                for (k, spec) in hops.iter().enumerate() {
                    prev = self.hop(spec, prev, k == 0, import_key);
                }
                prev
            }
            _ => String::new(),
        };
        self.visiting.remove(&i);
        self.jumps[i] = Some(jump.clone());
        jump
    }

    /// 一跳对应的连接 ID，prev 是它的上一跳。第一跳按它自己的配置连（包括它自己的跳板），
    /// 后面的跳要经过 prev；已有的连接对得上就复用，否则补一条。
    fn hop(
        &mut self,
        spec: &str,
        mut prev: String,
        first: bool,
        import_key: &mut ImportKey,
    ) -> String {
        let h = parse_hop(spec);
        if let Some(i) = self.alias_index(&h.host) {
            if self.visiting.contains(&i) {
                return prev;
            }
            if h.user.is_none() && h.port.is_none() {
                if first || self.own_jump(i, import_key) == prev {
                    return self.conns[i].id.clone();
                }
            } else if first {
                // 覆盖别名的用户或端口不改变它自己的跳板链。
                prev = self.own_jump(i, import_key);
            }
        }
        let r = resolve(self.blocks, &h.host);
        let id = format!("ssh-jump-{}", self.extras.len());
        let mut c = connection(
            id,
            spec.trim(),
            &h.host,
            &r,
            h.user.as_deref(),
            h.port.as_deref(),
            import_key,
        );
        let ConnParams::Ssh(p) = &c.params else {
            unreachable!()
        };
        let key = (p.host.to_lowercase(), p.port, p.user.clone(), prev.clone());
        if let Some(id) = self.extras.get(&key) {
            return id.clone();
        }
        set_jump(&mut c, prev);
        self.extras.insert(key, c.id.clone());
        let id = c.id.clone();
        self.conns.push(c);
        id
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::AuthType;
    use crate::model::tests::ssh_of;
    use crate::service::sessions::tests::{temp_dir, write};

    fn parse_str(text: &str, import_key: &mut ImportKey) -> Option<Vec<Connection>> {
        let blocks = Parser::default().parse(text, Path::new("."))?;
        Some(build(&blocks, import_key))
    }

    fn no_key(_: &str) -> Option<String> {
        None
    }

    fn by_name<'a>(conns: &'a [Connection], name: &str) -> &'a Connection {
        conns
            .iter()
            .find(|c| c.name == name)
            .unwrap_or_else(|| panic!("没有 {name}"))
    }

    #[test]
    fn hosts_aliases_and_defaults() {
        let text = r#"
# 注释
Host web web2
    HostName 10.0.0.1
    Port 2222
    User=deploy
    IdentityFile "~/.ssh/my key"
    IdentityFile ~/.ssh/id_ed25519

Host db
    HostName %h.internal
    LocalForward 5432 localhost:5432

Host *.internal !skip.internal
    User ops

Match host db
    User nobody

Host *
    User root
    Port 22
    IdentityFile ~/.ssh/id_rsa
"#;
        let mut tried = Vec::new();
        let conns = parse_str(text, &mut |p: &str| {
            tried.push(p.to_string());
            (p == "~/.ssh/id_ed25519").then(|| "k1".to_string())
        })
        .unwrap();
        let names: Vec<_> = conns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["web", "web2", "db"], "带通配符的名字不单独建连接");
        let web = ssh_of(by_name(&conns, "web"));
        assert_eq!(
            (web.host.as_str(), web.port, web.user.as_str()),
            ("10.0.0.1", 2222, "deploy")
        );
        assert_eq!((web.auth, web.key_id.as_str()), (AuthType::Key, "k1"));
        assert_eq!(ssh_of(by_name(&conns, "web2")).host, "10.0.0.1");
        assert_eq!(
            tried[..2],
            ["~/.ssh/my key", "~/.ssh/id_ed25519"],
            "按写的顺序试私钥"
        );

        let db = ssh_of(by_name(&conns, "db"));
        assert_eq!(db.host, "db.internal");
        assert_eq!(
            db.user, "root",
            "Host * 的默认值补上没写的用户，Match 块跳过"
        );
        assert_eq!(db.port, 22);
        assert_eq!(db.auth, AuthType::Password, "私钥导入不了时用密码认证");
        assert!(db.password.is_empty());
    }

    #[test]
    fn wildcard_defaults_fill_only_missing_and_later_block_overrides() {
        let text = "Host *.corp\n  User ops\n  Port 2200\nHost a.corp\n  User alice\nHost a.corp\n  Port 2201\n";
        let conns = parse_str(text, &mut no_key).unwrap();
        let a = ssh_of(by_name(&conns, "a.corp"));
        assert_eq!((a.user.as_str(), a.port), ("alice", 2201));
    }

    #[test]
    fn proxy_jump_two_hops() {
        let text = "\
Host bastion
    HostName 1.1.1.1
    User jump
    IdentityFile ~/.ssh/jump
Host inner
    HostName 10.0.0.2
    ProxyJump bastion
Host db
    HostName 10.0.0.3
    ProxyJump bastion,admin@10.0.0.9:2022
Host app
    HostName 10.0.0.4
    ProxyJump bastion,inner
Host legacy
    HostName 10.0.0.5
    ProxyCommand ssh -W %h:%p bastion
";
        let conns = parse_str(text, &mut |p: &str| {
            (p == "~/.ssh/jump").then(|| "kj".to_string())
        })
        .unwrap();
        let id = |name: &str| by_name(&conns, name).id.clone();
        let jump_of = |name: &str| ssh_of(by_name(&conns, name)).jump_id.clone();
        assert_eq!(ssh_of(by_name(&conns, "bastion")).key_id, "kj");
        assert_eq!(jump_of("inner"), id("bastion"));

        let hop = by_name(&conns, "admin@10.0.0.9:2022");
        let hp = ssh_of(hop);
        assert_eq!(
            (hp.host.as_str(), hp.port, hp.user.as_str()),
            ("10.0.0.9", 2022, "admin")
        );
        assert_eq!(jump_of("db"), hop.id, "离目标最近的一跳");
        assert_eq!(hp.jump_id, id("bastion"), "补出来的跳板再经过第一跳");

        assert_eq!(jump_of("app"), id("inner"), "已有连接的跳板对得上时直接用");
        assert_eq!(jump_of("legacy"), "", "ProxyCommand 表达不了，跳板留空");
        assert_eq!(conns.len(), 6);
    }

    #[test]
    fn jump_overrides_inherit_only_the_first_alias_chain() {
        let text = "\
Host app
    ProxyJump ops@inner
Host port
    ProxyJump inner:2200
Host multi
    ProxyJump other,ops@inner
Host inner
    HostName 10.0.0.2
    User original
    Port 2222
    ProxyJump outer
Host outer
    HostName 10.0.0.1
Host other
    HostName 10.0.0.3
";
        let conns = parse_str(text, &mut no_key).unwrap();
        let via = |name| {
            let id = by_name(&conns, name).jump_ref().unwrap();
            ssh_of(conns.iter().find(|c| c.id == id).unwrap())
        };
        let app = via("app");
        assert_eq!((app.user.as_str(), app.port), ("ops", 2222));
        assert_eq!(app.jump_id, by_name(&conns, "outer").id);
        let port = via("port");
        assert_eq!((port.user.as_str(), port.port), ("original", 2200));
        assert_eq!(port.jump_id, app.jump_id);
        assert_eq!(via("multi").jump_id, by_name(&conns, "other").id);
    }

    #[test]
    fn cyclic_jump_overrides_stop_at_the_visited_alias() {
        let conns = parse_str(
            "Host a\n ProxyJump ops@b\nHost b\n ProxyJump a:2222\n",
            &mut no_key,
        )
        .unwrap();
        assert!(by_name(&conns, "b").jump_ref().is_none());
        assert!(by_name(&conns, "ops@b").jump_ref().is_none());
        assert_eq!(
            by_name(&conns, "a").jump_ref(),
            Some(by_name(&conns, "ops@b").id.as_str())
        );
    }

    #[test]
    fn trailing_comments_are_ignored() {
        let text = "\
Host bastion # 跳板
    HostName 1.1.1.1
Host web #production
    HostName 10.0.0.2 # 主站
    User a#b
    IdentityFile \"~/.ssh/key #1\" # 私钥
    ProxyJump bastion # via office
";
        let mut tried = Vec::new();
        let conns = parse_str(text, &mut |p: &str| {
            tried.push(p.to_string());
            None
        })
        .unwrap();
        let names: Vec<_> = conns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["bastion", "web"]);
        let web = ssh_of(by_name(&conns, "web"));
        assert_eq!((web.host.as_str(), web.user.as_str()), ("10.0.0.2", "a#b"));
        assert_eq!(web.jump_id, by_name(&conns, "bastion").id);
        assert_eq!(tried, ["~/.ssh/key #1"]);
    }

    #[test]
    fn jump_cycles_are_broken() {
        let text = "Host a\n  ProxyJump b\nHost b\n  ProxyJump a\n";
        let conns = parse_str(text, &mut no_key).unwrap();
        let jumps: Vec<_> = conns.iter().map(|c| ssh_of(c).jump_id.clone()).collect();
        assert!(jumps.iter().any(String::is_empty), "{jumps:?}");
    }

    #[test]
    fn include_relative_and_glob() {
        let dir = temp_dir();
        write(
            &dir.join("config"),
            b"Include conf.d/*.conf\nHost main\n  HostName 10.0.0.1\nInclude missing\nInclude config\n",
        );
        write(
            &dir.join("conf.d").join("a.conf"),
            b"Host a\n  HostName 10.1.0.1\n  User ua\n",
        );
        write(
            &dir.join("conf.d").join("b.conf"),
            b"Host b\n  HostName 10.1.0.2\nHost *\n  User fallback\n",
        );
        write(&dir.join("conf.d").join("c.txt"), b"Host c\n");
        let conns = load(&dir.join("config"), &mut no_key).unwrap();
        let names: Vec<_> = conns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["a", "b", "main"]);
        assert_eq!(ssh_of(by_name(&conns, "a")).user, "ua");
        assert_eq!(
            ssh_of(by_name(&conns, "main")).user,
            "fallback",
            "Include 进来的 Host * 也是默认值"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn empty_or_foreign_files() {
        assert!(parse_str("", &mut no_key).is_none());
        assert!(parse_str("just a note", &mut no_key).is_none());
        assert!(parse_str(r#"{"connections":[]}"#, &mut no_key).is_none());
        assert_eq!(
            parse_str("Host *\n  User root\n", &mut no_key)
                .unwrap()
                .len(),
            0
        );
    }

    #[test]
    fn parses_lines_and_hops() {
        assert_eq!(
            split_line("  IdentityFile = \"C:\\a b\\id\"  x"),
            Some((
                "identityfile".into(),
                vec!["C:\\a b\\id".into(), "x".into()]
            ))
        );
        assert_eq!(split_line("# c"), None);
        assert!(glob("*.CORP", "a.corp") && glob("h?st", "host") && !glob("a*", "ba"));
        assert_eq!(
            parse_hop("ssh://u@[::1]:2022"),
            HopSpec {
                user: Some("u".into()),
                host: "::1".into(),
                port: Some("2022".into())
            }
        );
        assert_eq!(parse_hop("bastion").host, "bastion");
        assert_eq!(parse_hop("10.0.0.1:22").port.as_deref(), Some("22"));
    }
}
