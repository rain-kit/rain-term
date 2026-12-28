//! 更换容器的镜像：Docker 不能直接改已有容器的镜像，只能用新镜像按原来的参数重建一个同名容器。
//! 这里从 docker inspect 的结果还原创建参数，检查用户确认后的参数，生成在服务器上执行的脚本，并解析脚本的输出。
//! 不依赖 Tauri，方便单独测试。

use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};
use std::net::{IpAddr, Ipv4Addr};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::docker_transfer::{Direction, Layers, Update, stop_fn};
use crate::i18n::Msg;

/// 容器原来的运行状态；暂停的按运行中处理，换完是运行状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RunState {
    Running,
    Paused,
    Stopped,
}

impl RunState {
    fn active(self) -> bool {
        self != RunState::Stopped
    }
}

/// 第二个及以后的网络，创建后用 docker network connect 接上。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Network {
    pub name: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    /// 固定 IP，IPv4 或 IPv6。
    #[serde(default)]
    pub ip: Option<String>,
}

/// 从原容器还原出的创建参数。
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Plan {
    pub id: String,
    pub name: String,
    /// 创建容器时写的镜像，如 nginx:1.25。
    pub image: String,
    pub image_id: String,
    /// 原始配置的摘要，不受用户编辑表单的影响。
    pub revision: String,
    pub state: RunState,
    /// docker compose 的项目名；compose 管理的容器不支持更换。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compose: Option<String>,
    /// 用 --rm 创建，停止时会被自动删除，不支持更换。
    pub auto_remove: bool,
    /// 每一项是一个选项和它的值，如 ["-p", "80:80"]。
    pub options: Vec<Vec<String>>,
    /// 写在镜像名后面的启动命令，空表示用镜像的默认命令。
    pub command: Vec<String>,
    pub networks: Vec<Network>,
    /// 无法还原、需要用户自己补上的设置。
    pub unsupported: Vec<Msg>,
}

/// 守护进程的默认设置，用来判断哪些是默认值。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Daemon {
    pub log_driver: String,
    /// cgroup 的版本（1 或 2），旧版 docker 不提供时为空。
    pub cgroup: String,
}

pub const COMPOSE_LABEL: &str = "com.docker.compose.project";
const DEFAULT_SHM: i64 = 64 * 1024 * 1024;

static NULL: Value = Value::Null;

pub(crate) fn revision(data: impl AsRef<[u8]>) -> String {
    Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn at<'a>(v: &'a Value, path: &[&str]) -> &'a Value {
    path.iter().fold(v, |v, k| v.get(k).unwrap_or(&NULL))
}

fn text<'a>(v: &'a Value, path: &[&str]) -> &'a str {
    at(v, path).as_str().unwrap_or("")
}

fn int(v: &Value, path: &[&str]) -> i64 {
    at(v, path).as_i64().unwrap_or(0)
}

fn flag(v: &Value, path: &[&str]) -> bool {
    at(v, path).as_bool().unwrap_or(false)
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

fn list(v: &Value, path: &[&str]) -> Vec<String> {
    strings(at(v, path))
}

fn dict(v: &Value, path: &[&str]) -> BTreeMap<String, String> {
    at(v, path)
        .as_object()
        .map(|m| {
            m.iter()
                .map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_string()))
                .collect()
        })
        .unwrap_or_default()
}

fn keys(v: &Value, path: &[&str]) -> BTreeSet<String> {
    at(v, path)
        .as_object()
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default()
}

#[derive(Default)]
struct Opts(Vec<Vec<String>>);

impl Opts {
    fn flag(&mut self, f: &str) {
        self.0.push(vec![f.to_string()]);
    }

    fn pair(&mut self, f: &str, value: impl Into<String>) {
        self.0.push(vec![f.to_string(), value.into()]);
    }
}

/// 字节数写成 docker 接受的大小，能整除时用 g、m、k。
fn size(n: i64) -> String {
    for (unit, suffix) in [(1i64 << 30, "g"), (1 << 20, "m"), (1 << 10, "k")] {
        if n % unit == 0 {
            return format!("{}{suffix}", n / unit);
        }
    }
    n.to_string()
}

/// 纳秒写成 docker 接受的时长，如 30s、500ms。
fn duration(ns: i64) -> String {
    for (unit, suffix) in [(1_000_000_000i64, "s"), (1_000_000, "ms"), (1_000, "us")] {
        if ns % unit == 0 {
            return format!("{}{suffix}", ns / unit);
        }
    }
    format!("{ns}ns")
}

/// --mount 的一个字段，含逗号或引号时按 CSV 的规则加双引号。
fn csv(field: String) -> String {
    if field.contains([',', '"']) {
        format!("\"{}\"", field.replace('"', "\"\""))
    } else {
        field
    }
}

fn trim_path(p: &str) -> &str {
    if p.len() > 1 {
        p.trim_end_matches('/')
    } else {
        p
    }
}

/// 端口映射：80/tcp + 127.0.0.1:8080 写成 127.0.0.1:8080:80，没有地址时写成 8080:80。
fn port_spec(port: &str, host_ip: &str, host_port: &str) -> String {
    let container = port.strip_suffix("/tcp").unwrap_or(port);
    let ip = match host_ip {
        "" => String::new(),
        ip if ip.contains(':') => format!("[{ip}]"),
        ip => ip.to_string(),
    };
    match (ip.is_empty(), host_port.is_empty()) {
        (true, true) => container.to_string(),
        (true, false) => format!("{host_port}:{container}"),
        (false, _) => format!("{ip}:{host_port}:{container}"),
    }
}

/// 端口按数字排序：80/tcp 在 443/tcp 前面。
fn port_key(p: &str) -> (u32, String) {
    let (n, proto) = p.split_once('/').unwrap_or((p, "tcp"));
    (
        n.split('-').next().unwrap_or(n).parse().unwrap_or(0),
        proto.to_string(),
    )
}

/// 接入点上由用户指定的 MAC 地址。新版 Docker 只在接入点上记录 MAC，自动生成的也写在这里，所以只认能确定的：
/// 没有启动时自动生成的还不存在；自动生成的都是本地管理地址，旧版生成的是 02:42 加 IPv4 地址。
fn custom_mac(ep: &Value, running: bool) -> Option<&str> {
    let mac = text(ep, &["MacAddress"]);
    let bytes: Vec<u8> = mac
        .split(':')
        .map(|b| u8::from_str_radix(b, 16))
        .collect::<Result<_, _>>()
        .ok()?;
    if bytes.len() != 6 {
        return None;
    }
    let ip = text(ep, &["IPAddress"]);
    let not_from_ip = || {
        ip.parse::<Ipv4Addr>()
            .is_ok_and(|ip| bytes[2..] != ip.octets())
    };
    let custom = (!running && ip.is_empty())
        || bytes[0] & 2 == 0
        || (bytes.starts_with(&[0x02, 0x42]) && not_from_ip());
    custom.then_some(mac)
}

/// 从 docker inspect 的容器配置和旧镜像的配置还原创建参数。image 为 None 表示读取镜像配置失败。
pub fn plan(c: &Value, image: Option<&Value>, daemon: &Daemon) -> Option<Plan> {
    let id = text(c, &["Id"]).to_string();
    if id.is_empty() {
        return None;
    }
    let name = text(c, &["Name"]).trim_start_matches('/').to_string();
    let cfg = at(c, &["Config"]);
    let host = at(c, &["HostConfig"]);
    let img = image.map(|i| at(i, &["Config"])).unwrap_or(&NULL);
    let mut o = Opts::default();
    let mut lost: Vec<Msg> = Vec::new();
    if image.is_none() {
        lost.push(msg!(
            "docker.recreate.lost.noImage",
            "读取旧镜像的配置失败，无法区分哪些是镜像自带的默认值，环境变量和启动命令里可能包含旧镜像的默认值"
        ));
    }

    // 重启策略
    let restart = text(host, &["RestartPolicy", "Name"]);
    if !restart.is_empty() && restart != "no" {
        let n = int(host, &["RestartPolicy", "MaximumRetryCount"]);
        o.pair(
            "--restart",
            if restart == "on-failure" && n > 0 {
                format!("{restart}:{n}")
            } else {
                restart.to_string()
            },
        );
    }

    // 网络：第一个写在创建命令里，其余创建后再接上。
    let mode = text(host, &["NetworkMode"]);
    let nets = at(c, &["NetworkSettings", "Networks"])
        .as_object()
        .cloned()
        .unwrap_or_default();
    let short = &id[..id.len().min(12)];
    let mut networks = Vec::new();
    let primary = match mode {
        "host" | "none" => {
            o.pair("--network", mode);
            None
        }
        m if m.starts_with("container:") => {
            o.pair("--network", m);
            None
        }
        "" | "default" | "bridge" => match nets.keys().next() {
            Some(first) if !nets.contains_key("bridge") => {
                o.pair("--network", first.clone());
                Some(first.clone())
            }
            _ => Some("bridge".to_string()),
        },
        m => {
            // 创建时写的网络已经不在现在的网络里：写的是网络 ID 时换成名称，断开后改接了别的网络时用现在的。
            let net = if nets.contains_key(m) {
                None
            } else {
                nets.iter()
                    .find(|(_, ep)| text(ep, &["NetworkID"]).starts_with(m))
                    .or_else(|| nets.iter().next())
                    .map(|(k, _)| k.clone())
            };
            let net = net.unwrap_or_else(|| m.to_string());
            o.pair("--network", net.clone());
            Some(net)
        }
    };
    let mut mac = text(cfg, &["MacAddress"]).to_string();
    if let Some(primary) = &primary {
        let running = flag(c, &["State", "Running"]);
        let config_mac = !mac.is_empty();
        let aliases = |ep: &Value| -> Vec<String> {
            let mut seen = HashSet::new();
            list(ep, &["Aliases"])
                .into_iter()
                .filter(|a| a != &name && a != short && seen.insert(a.clone()))
                .collect()
        };
        for (net, ep) in &nets {
            let v4 = text(ep, &["IPAMConfig", "IPv4Address"]);
            let v6 = text(ep, &["IPAMConfig", "IPv6Address"]);
            if !list(ep, &["IPAMConfig", "LinkLocalIPs"]).is_empty() {
                lost.push(msg!(
                    "docker.recreate.lost.linkLocal",
                    "网络 {network} 的本地链路地址（--link-local-ip）",
                    network = net
                ));
            }
            let driver_opts = dict(ep, &["DriverOpts"]);
            if !driver_opts.is_empty() {
                let options: Vec<String> = driver_opts
                    .iter()
                    .map(|(k, v)| format!("{k}={v}"))
                    .collect();
                lost.push(msg!(
                    "docker.recreate.lost.driverOpts",
                    "网络 {network} 的驱动选项（driver-opt）：{options}",
                    network = net,
                    options = options.join(", ")
                ));
            }
            let gw = int(ep, &["GwPriority"]);
            if gw != 0 {
                lost.push(msg!(
                    "docker.recreate.lost.gwPriority",
                    "网络 {network} 的默认网关优先级（gw-priority）：{priority}",
                    network = net,
                    priority = gw
                ));
            }
            if let Some(m) = custom_mac(ep, running).filter(|_| !config_mac) {
                if net == primary {
                    mac = m.to_string();
                } else {
                    lost.push(msg!(
                        "docker.recreate.lost.mac",
                        "网络 {network} 的 MAC 地址 {mac}",
                        network = net,
                        mac = m
                    ));
                }
            }
            if net == primary {
                if net == "bridge" {
                    continue;
                }
                for a in aliases(ep) {
                    o.pair("--network-alias", a);
                }
                if !v4.is_empty() {
                    o.pair("--ip", v4);
                }
                if !v6.is_empty() {
                    o.pair("--ip6", v6);
                }
            } else {
                let ip = if !v4.is_empty() { v4 } else { v6 };
                if !v4.is_empty() && !v6.is_empty() {
                    lost.push(msg!(
                        "docker.recreate.lost.ip6",
                        "网络 {network} 的固定 IPv6 地址 {ip}",
                        network = net,
                        ip = v6
                    ));
                }
                networks.push(Network {
                    name: net.clone(),
                    aliases: aliases(ep),
                    ip: (!ip.is_empty()).then(|| ip.to_string()),
                });
            }
        }
    }

    // 端口
    let bindings = at(host, &["PortBindings"])
        .as_object()
        .cloned()
        .unwrap_or_default();
    let mut ports: Vec<&String> = bindings.keys().collect();
    ports.sort_by_key(|p| port_key(p));
    for p in &ports {
        let list: Vec<(&str, &str)> = bindings[p.as_str()]
            .as_array()
            .into_iter()
            .flatten()
            .map(|b| (text(b, &["HostIp"]), text(b, &["HostPort"])))
            .collect();
        for &(ip, port) in &list {
            // 只写 0.0.0.0 时不监听 IPv6，要保留；另有一条同端口的 :: 时合起来就是全部地址，不用写。
            let ip = if ip == "0.0.0.0" && list.contains(&("::", port)) {
                ""
            } else {
                ip
            };
            o.pair("-p", port_spec(p, ip, port));
        }
    }
    if flag(host, &["PublishAllPorts"]) {
        o.flag("-P");
    }
    let image_ports = keys(img, &["ExposedPorts"]);
    let mut exposed: Vec<String> = keys(cfg, &["ExposedPorts"])
        .into_iter()
        .filter(|p| !image_ports.contains(p) && !bindings.contains_key(p))
        .collect();
    exposed.sort_by_key(|p| port_key(p));
    for p in exposed {
        o.pair("--expose", p.strip_suffix("/tcp").unwrap_or(&p).to_string());
    }

    // 挂载：-v 写的按原文，其余（--mount、匿名卷、镜像声明的卷）按实际的挂载还原，匿名卷按卷 ID 挂过去。
    let binds = list(host, &["Binds"]);
    let bound: BTreeSet<String> = binds
        .iter()
        .filter_map(|b| b.split(':').nth(1).map(|d| trim_path(d).to_string()))
        .collect();
    for b in &binds {
        o.pair("-v", b.clone());
    }
    let tmpfs = dict(host, &["Tmpfs"]);
    let from = list(host, &["VolumesFrom"]);
    let host_mounts: Vec<&Value> = at(host, &["Mounts"])
        .as_array()
        .into_iter()
        .flatten()
        .collect();
    let mut declared = keys(cfg, &["Volumes"]);
    declared.extend(keys(img, &["Volumes"]));
    declared.extend(host_mounts.iter().map(|m| text(m, &["Target"]).to_string()));
    let declared: BTreeSet<String> = declared.iter().map(|d| trim_path(d).to_string()).collect();
    for m in at(c, &["Mounts"]).as_array().into_iter().flatten() {
        let dst = trim_path(text(m, &["Destination"]));
        if bound.contains(dst) || tmpfs.contains_key(dst) {
            continue;
        }
        // 用了 --volumes-from 时，没有在本容器配置过的挂载来自别的容器，由 --volumes-from 带上。
        if !from.is_empty() && !declared.contains(dst) {
            continue;
        }
        let kind = text(m, &["Type"]);
        let mut extra: Vec<&str> = Vec::new();
        if !flag(m, &["RW"]) {
            extra.push("ro");
        }
        for x in text(m, &["Mode"]).split(',') {
            if (kind == "bind" && matches!(x, "z" | "Z")) || (kind == "volume" && x == "nocopy") {
                extra.push(x);
            }
        }
        let propagation = text(m, &["Propagation"]);
        if kind == "bind" && !propagation.is_empty() && propagation != "rprivate" {
            extra.push(propagation);
        }
        // --mount 写的子目录和 volume-nocopy 只在创建参数里有。
        let volume = host_mounts
            .iter()
            .find(|h| kind == "volume" && trim_path(text(h, &["Target"])) == dst)
            .map_or(&NULL, |h| at(h, &["VolumeOptions"]));
        let subpath = text(volume, &["Subpath"]);
        if flag(volume, &["NoCopy"]) && !extra.contains(&"nocopy") {
            extra.push("nocopy");
        }
        let src = match kind {
            "bind" => text(m, &["Source"]),
            "volume" => text(m, &["Name"]),
            "tmpfs" => {
                let mut f = vec!["type=tmpfs".to_string(), csv(format!("target={dst}"))];
                if let Some(hm) = host_mounts
                    .iter()
                    .find(|h| trim_path(text(h, &["Target"])) == dst)
                {
                    let size = int(hm, &["TmpfsOptions", "SizeBytes"]);
                    if size > 0 {
                        f.push(format!("tmpfs-size={size}"));
                    }
                    let mode = int(hm, &["TmpfsOptions", "Mode"]);
                    if mode > 0 {
                        f.push(format!("tmpfs-mode={mode:o}"));
                    }
                }
                o.pair("--mount", f.join(","));
                continue;
            }
            other => {
                lost.push(msg!(
                    "docker.recreate.lost.mount",
                    "{kind} 类型的挂载：{target}",
                    kind = other,
                    target = dst
                ));
                continue;
            }
        };
        if src.contains([':', ',']) || dst.contains([':', ',']) || !subpath.is_empty() {
            let mut f = vec![
                format!("type={kind}"),
                csv(format!("source={src}")),
                csv(format!("target={dst}")),
            ];
            if extra.contains(&"ro") {
                f.push("readonly".into());
            }
            if kind == "bind" && !propagation.is_empty() && propagation != "rprivate" {
                f.push(format!("bind-propagation={propagation}"));
            }
            if !subpath.is_empty() {
                f.push(csv(format!("volume-subpath={subpath}")));
            }
            if extra.contains(&"nocopy") {
                f.push("volume-nocopy".into());
            }
            o.pair("--mount", f.join(","));
        } else if extra.is_empty() {
            o.pair("-v", format!("{src}:{dst}"));
        } else {
            o.pair("-v", format!("{src}:{dst}:{}", extra.join(",")));
        }
    }
    for (path, opts) in &tmpfs {
        o.pair(
            "--tmpfs",
            if opts.is_empty() {
                path.clone()
            } else {
                format!("{path}:{opts}")
            },
        );
    }
    for f in from {
        o.pair("--volumes-from", f);
    }

    // 环境变量和标签：去掉和镜像默认值完全相同的。
    let image_env: HashSet<String> = list(img, &["Env"]).into_iter().collect();
    for e in list(cfg, &["Env"]) {
        if !image_env.contains(&e) {
            o.pair("-e", e);
        }
    }
    let labels = dict(cfg, &["Labels"]);
    let image_labels = dict(img, &["Labels"]);
    for (k, v) in &labels {
        if image_labels.get(k) != Some(v) {
            o.pair("-l", format!("{k}={v}"));
        }
    }

    // 主机名、终端
    let shared_net = mode == "host" || mode.starts_with("container:");
    let hostname = text(cfg, &["Hostname"]);
    if !hostname.is_empty() && hostname != short && !shared_net {
        o.pair("--hostname", hostname);
    }
    let domain = text(cfg, &["Domainname"]);
    if !domain.is_empty() {
        o.pair("--domainname", domain);
    }
    if flag(cfg, &["OpenStdin"]) {
        o.flag("-i");
    }
    if flag(cfg, &["Tty"]) {
        o.flag("-t");
    }

    // 启动命令：和镜像不同时才写；覆盖了 entrypoint 时 Docker 会清空镜像的 CMD，这时一定要写。
    let entry = list(cfg, &["Entrypoint"]);
    let cmd = list(cfg, &["Cmd"]);
    let mut command = Vec::new();
    if entry != list(img, &["Entrypoint"]) {
        match entry.split_first() {
            Some((first, rest)) if !first.is_empty() => {
                o.pair("--entrypoint", first.clone());
                command.extend(rest.iter().cloned());
            }
            _ => o.pair("--entrypoint", ""),
        }
        command.extend(cmd);
    } else if cmd.is_empty()
        && !list(img, &["Cmd"]).is_empty()
        && entry.first().is_some_and(|e| !e.is_empty())
    {
        // 原来写了 --entrypoint 又没有写命令，值刚好和镜像相同：要再写一次，否则会带上镜像的 CMD。
        o.pair("--entrypoint", entry[0].clone());
        command.extend(entry[1..].iter().cloned());
    } else if cmd != list(img, &["Cmd"]) {
        command = cmd;
    }
    for (key, f) in [
        ("WorkingDir", "-w"),
        ("User", "-u"),
        ("StopSignal", "--stop-signal"),
    ] {
        let v = text(cfg, &[key]);
        if !v.is_empty() && v != text(img, &[key]) {
            o.pair(f, v);
        }
    }
    if let Some(t) = at(cfg, &["StopTimeout"]).as_i64() {
        o.pair("--stop-timeout", t.to_string());
    }
    healthcheck(&mut o, at(cfg, &["Healthcheck"]), at(img, &["Healthcheck"]));
    if !mac.is_empty() {
        o.pair("--mac-address", mac);
    }

    // DNS 和 hosts
    for (key, f) in [
        ("ExtraHosts", "--add-host"),
        ("Dns", "--dns"),
        ("DnsSearch", "--dns-search"),
        ("DnsOptions", "--dns-option"),
        ("CapAdd", "--cap-add"),
        ("CapDrop", "--cap-drop"),
        ("SecurityOpt", "--security-opt"),
        ("GroupAdd", "--group-add"),
    ] {
        for v in list(host, &[key]) {
            o.pair(f, v);
        }
    }
    // docker 命令把 systempaths=unconfined 变成两个空的路径列表；没有写时是默认列表或 null。
    let unmasked = |key: &str| at(host, &[key]).as_array().is_some_and(|a| a.is_empty());
    if unmasked("MaskedPaths") && unmasked("ReadonlyPaths") && !flag(host, &["Privileged"]) {
        o.pair("--security-opt", "systempaths=unconfined");
    }
    if flag(host, &["Privileged"]) {
        o.flag("--privileged");
    }
    for d in at(host, &["Devices"]).as_array().into_iter().flatten() {
        let (h, c, perm) = (
            text(d, &["PathOnHost"]),
            text(d, &["PathInContainer"]),
            text(d, &["CgroupPermissions"]),
        );
        let mut spec = if c.is_empty() || c == h {
            h.to_string()
        } else {
            format!("{h}:{c}")
        };
        if !perm.is_empty() && perm != "rwm" {
            if c.is_empty() || c == h {
                spec = format!("{h}:{h}");
            }
            spec = format!("{spec}:{perm}");
        }
        o.pair("--device", spec);
    }
    for r in list(host, &["DeviceCgroupRules"]) {
        o.pair("--device-cgroup-rule", r);
    }
    for r in at(host, &["DeviceRequests"])
        .as_array()
        .into_iter()
        .flatten()
    {
        let gpu = at(r, &["Capabilities"])
            .as_array()
            .into_iter()
            .flatten()
            .any(|set| strings(set).iter().any(|c| c == "gpu"));
        let driver = text(r, &["Driver"]);
        let opts = at(r, &["Options"])
            .as_object()
            .is_some_and(|m| !m.is_empty());
        if !gpu || !matches!(driver, "" | "nvidia") || opts {
            lost.push(msg!(
                "docker.recreate.lost.gpus",
                "GPU 等设备请求（--gpus）"
            ));
            continue;
        }
        let ids = list(r, &["DeviceIDs"]);
        let count = int(r, &["Count"]);
        o.pair(
            "--gpus",
            if !ids.is_empty() {
                format!("\"device={}\"", ids.join(","))
            } else if count < 0 {
                "all".to_string()
            } else {
                count.to_string()
            },
        );
    }
    for (k, v) in dict(host, &["Sysctls"]) {
        o.pair("--sysctl", format!("{k}={v}"));
    }
    for u in at(host, &["Ulimits"]).as_array().into_iter().flatten() {
        let (n, soft, hard) = (text(u, &["Name"]), int(u, &["Soft"]), int(u, &["Hard"]));
        o.pair(
            "--ulimit",
            if soft == hard {
                format!("{n}={soft}")
            } else {
                format!("{n}={soft}:{hard}")
            },
        );
    }

    // 资源限制
    for (key, f) in [
        ("Memory", "--memory"),
        ("MemoryReservation", "--memory-reservation"),
    ] {
        let v = int(host, &[key]);
        if v > 0 {
            o.pair(f, size(v));
        }
    }
    match int(host, &["MemorySwap"]) {
        0 => {}
        -1 => o.pair("--memory-swap", "-1"),
        v => o.pair("--memory-swap", size(v)),
    }
    if let Some(v) = at(host, &["MemorySwappiness"]).as_i64()
        && v >= 0
    {
        o.pair("--memory-swappiness", v.to_string());
    }
    let nano = int(host, &["NanoCpus"]);
    if nano > 0 {
        let cpus = format!("{:.3}", nano as f64 / 1e9);
        o.pair(
            "--cpus",
            cpus.trim_end_matches('0').trim_end_matches('.').to_string(),
        );
    }
    for (key, f) in [
        ("CpuShares", "--cpu-shares"),
        ("CpuPeriod", "--cpu-period"),
        ("CpuQuota", "--cpu-quota"),
        ("CpuRealtimePeriod", "--cpu-rt-period"),
        ("CpuRealtimeRuntime", "--cpu-rt-runtime"),
        ("BlkioWeight", "--blkio-weight"),
        ("PidsLimit", "--pids-limit"),
    ] {
        let v = int(host, &[key]);
        if v > 0 {
            o.pair(f, v.to_string());
        }
    }
    for (key, field, f) in [
        ("BlkioWeightDevice", "Weight", "--blkio-weight-device"),
        ("BlkioDeviceReadBps", "Rate", "--device-read-bps"),
        ("BlkioDeviceWriteBps", "Rate", "--device-write-bps"),
        ("BlkioDeviceReadIOps", "Rate", "--device-read-iops"),
        ("BlkioDeviceWriteIOps", "Rate", "--device-write-iops"),
    ] {
        for d in at(host, &[key]).as_array().into_iter().flatten() {
            o.pair(f, format!("{}:{}", text(d, &["Path"]), int(d, &[field])));
        }
    }
    let oom = int(host, &["OomScoreAdj"]);
    if oom != 0 {
        o.pair("--oom-score-adj", oom.to_string());
    }
    if flag(host, &["OomKillDisable"]) {
        o.flag("--oom-kill-disable");
    }
    let shm = int(host, &["ShmSize"]);
    if shm > 0 && shm != DEFAULT_SHM {
        o.pair("--shm-size", size(shm));
    }

    // 命名空间和运行方式
    let cgroupns_default = match daemon.cgroup.as_str() {
        "2" => Some("private"),
        "1" => Some("host"),
        _ => None,
    };
    for (key, f) in [
        ("CpusetCpus", "--cpuset-cpus"),
        ("CpusetMems", "--cpuset-mems"),
        ("PidMode", "--pid"),
        ("IpcMode", "--ipc"),
        ("UTSMode", "--uts"),
        ("UsernsMode", "--userns"),
        ("CgroupnsMode", "--cgroupns"),
        ("CgroupParent", "--cgroup-parent"),
        ("Runtime", "--runtime"),
    ] {
        let v = text(host, &[key]);
        let default = match key {
            "IpcMode" => v == "private",
            "CgroupnsMode" => cgroupns_default.is_none_or(|d| d == v),
            "Runtime" => v == "runc",
            _ => false,
        };
        if !v.is_empty() && !default {
            o.pair(f, v);
        }
    }
    if flag(host, &["Init"]) {
        o.flag("--init");
    }
    if flag(host, &["ReadonlyRootfs"]) {
        o.flag("--read-only");
    }

    for (k, v) in dict(host, &["Annotations"]) {
        o.pair("--annotation", format!("{k}={v}"));
    }

    // 日志
    let driver = text(host, &["LogConfig", "Type"]);
    if !driver.is_empty() && driver != daemon.log_driver {
        o.pair("--log-driver", driver);
    }
    for (k, v) in dict(host, &["LogConfig", "Config"]) {
        o.pair("--log-opt", format!("{k}={v}"));
    }

    // 无法还原的设置
    let links = list(host, &["Links"]);
    if !links.is_empty() {
        lost.push(msg!(
            "docker.recreate.lost.links",
            "旧版的容器链接（--link）：{links}",
            links = links.join(", ")
        ));
    }
    if at(host, &["StorageOpt"])
        .as_object()
        .is_some_and(|m| !m.is_empty())
    {
        lost.push(msg!(
            "docker.recreate.lost.storageOpt",
            "存储驱动选项（--storage-opt）"
        ));
    }
    let volume_driver = text(host, &["VolumeDriver"]);
    if !volume_driver.is_empty() {
        lost.push(msg!(
            "docker.recreate.lost.volumeDriver",
            "卷驱动（--volume-driver {driver}）",
            driver = volume_driver
        ));
    }

    let state = if flag(c, &["State", "Paused"]) {
        RunState::Paused
    } else if flag(c, &["State", "Running"]) || flag(c, &["State", "Restarting"]) {
        RunState::Running
    } else {
        RunState::Stopped
    };
    // 不能只比较还原的命令：部分配置无法映射为选项，且用户也可以主动编辑选项。
    // 排除 PID、健康检查日志等运行时数据；保留完整网络配置以检测连接、别名等变化。
    let raw = serde_json::to_vec(&(
        &name,
        cfg,
        host,
        c.get("Mounts"),
        c.pointer("/NetworkSettings/Networks"),
        c.pointer("/State/Status"),
        image.and_then(|v| v.get("Config")),
        &daemon.log_driver,
        &daemon.cgroup,
    ))
    .ok()?;
    Some(Plan {
        revision: revision(raw),
        compose: labels.get(COMPOSE_LABEL).filter(|p| !p.is_empty()).cloned(),
        auto_remove: flag(host, &["AutoRemove"]),
        image: text(cfg, &["Image"]).to_string(),
        image_id: text(c, &["Image"]).to_string(),
        id,
        name,
        state,
        options: o.0,
        command,
        networks,
        unsupported: lost,
    })
}

/// 健康检查：和镜像不同时才写；["NONE"] 写成 --no-healthcheck。
fn healthcheck(o: &mut Opts, c: &Value, img: &Value) {
    if c.is_null() || c == img {
        return;
    }
    let test = list(c, &["Test"]);
    if test.first().is_some_and(|t| t == "NONE") {
        o.flag("--no-healthcheck");
        return;
    }
    if test != list(img, &["Test"]) {
        match test.split_first() {
            Some((kind, rest)) if kind == "CMD-SHELL" => o.pair("--health-cmd", rest.join(" ")),
            Some((kind, rest)) if kind == "CMD" => o.pair(
                "--health-cmd",
                rest.iter().map(|s| quote(s)).collect::<Vec<_>>().join(" "),
            ),
            _ => {}
        }
    }
    for (key, f) in [
        ("Interval", "--health-interval"),
        ("Timeout", "--health-timeout"),
        ("StartPeriod", "--health-start-period"),
        ("StartInterval", "--health-start-interval"),
    ] {
        let v = int(c, &[key]);
        if v > 0 && v != int(img, &[key]) {
            o.pair(f, duration(v));
        }
    }
    let retries = int(c, &["Retries"]);
    if retries > 0 && retries != int(img, &["Retries"]) {
        o.pair("--health-retries", retries.to_string());
    }
}

// -------------------- 用户确认的参数 -------------------- //

/// 前端交给后端的参数：结构化的数据，不是命令文本。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Input {
    /// 原容器的名称或 ID，后端用它重新读取一次原容器。
    pub container: String,
    /// 打开弹窗时读到的容器 ID、镜像 ID 和状态；和确认时重新读到的不同时不执行。
    pub id: String,
    pub image_id: String,
    pub revision: String,
    pub state: RunState,
    pub image: String,
    pub options: Vec<Vec<String>>,
    pub command: Vec<String>,
    pub networks: Vec<Network>,
}

impl Input {
    pub fn matches(&self, plan: &Plan) -> bool {
        self.id == plan.id
            && self.image_id == plan.image_id
            && self.state == plan.state
            && self.revision == plan.revision
    }
}

pub fn valid_image_id(id: &str) -> bool {
    id.strip_prefix("sha256:")
        .is_some_and(|hex| hex.len() == 64 && hex.bytes().all(|c| c.is_ascii_hexdigit()))
}

const MAX_ROWS: usize = 1000;
const MAX_WORDS: usize = 256;
const MAX_WORD: usize = 32 * 1024;
const MAX_NETWORKS: usize = 64;

fn component(s: &str) -> bool {
    // [a-z0-9]+((\.|_|__|-+)[a-z0-9]+)*
    let b = s.as_bytes();
    let alnum = |c: u8| c.is_ascii_lowercase() || c.is_ascii_digit();
    if b.is_empty() || !alnum(b[0]) || !alnum(b[b.len() - 1]) {
        return false;
    }
    let mut i = 0;
    while i < b.len() {
        if alnum(b[i]) {
            i += 1;
            continue;
        }
        let start = i;
        while i < b.len() && !alnum(b[i]) {
            i += 1;
        }
        let sep = &s[start..i];
        if !(sep == "." || sep == "_" || sep == "__" || sep.bytes().all(|c| c == b'-')) {
            return false;
        }
    }
    true
}

fn domain(s: &str) -> bool {
    let (host, port) = match s.rsplit_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (s, None),
    };
    let label = |l: &str| {
        !l.is_empty()
            && l.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
            && !l.starts_with('-')
            && !l.ends_with('-')
    };
    host.split('.').all(label)
        && port
            .is_none_or(|p| !p.is_empty() && p.len() <= 5 && p.bytes().all(|c| c.is_ascii_digit()))
}

/// 镜像名符合 Docker 的格式：[仓库地址/]路径[:版本][@摘要]。
pub fn valid_image(s: &str) -> bool {
    if s.is_empty() || s.len() > 512 {
        return false;
    }
    let (rest, digest) = match s.split_once('@') {
        Some((r, d)) => (r, Some(d)),
        None => (s, None),
    };
    if let Some(d) = digest {
        let Some((algo, hex)) = d.split_once(':') else {
            return false;
        };
        if algo.is_empty()
            || !algo
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
            || hex.len() < 32
            || !hex.bytes().all(|c| c.is_ascii_hexdigit())
        {
            return false;
        }
    }
    let (name, tag) = match rest.rfind(':') {
        Some(i) if !rest[i + 1..].contains('/') => (&rest[..i], Some(&rest[i + 1..])),
        _ => (rest, None),
    };
    if let Some(t) = tag {
        let b = t.as_bytes();
        if b.is_empty()
            || b.len() > 128
            || !(b[0].is_ascii_alphanumeric() || b[0] == b'_')
            || !b
                .iter()
                .all(|&c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'-'))
        {
            return false;
        }
    }
    let parts: Vec<&str> = name.split('/').collect();
    let path = match parts.split_first() {
        Some((first, rest))
            if !rest.is_empty() && (first.contains(['.', ':']) || *first == "localhost") =>
        {
            if !domain(first) {
                return false;
            }
            rest
        }
        _ => &parts[..],
    };
    !path.is_empty() && path.iter().all(|p| component(p))
}

/// 网络名和别名只含 Docker 允许的字符。
fn valid_net_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 255
        && s.starts_with(|c: char| c.is_ascii_alphanumeric())
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

/// 这一词是不是不允许写的选项：容器名固定，--rm 会让回滚失效，-- 会把后面的参数当成镜像名。
fn forbidden(w: &str) -> Option<&'static str> {
    for f in ["--name", "--rm"] {
        if w == f || w.strip_prefix(f).is_some_and(|r| r.starts_with('=')) {
            return Some(f);
        }
    }
    (w == "--").then_some("--")
}

/// 逐项检查用户确认的参数，有一项不合格就整体拒绝。
pub fn validate(i: &Input) -> Result<(), Msg> {
    if !valid_image(&i.image) {
        return Err(msg!(
            "err.dockerRecreate.image",
            "镜像名称格式不对：{image}",
            image = i.image
        ));
    }
    let too_long = || msg!("err.dockerRecreate.tooLong", "参数太多或太长");
    let word_ok = |w: &String| w.len() <= MAX_WORD && !w.contains('\0');
    if i.options.len() > MAX_ROWS || i.command.len() > MAX_WORDS || i.networks.len() > MAX_NETWORKS
    {
        return Err(too_long());
    }
    for (n, row) in i.options.iter().enumerate() {
        let line = n + 1;
        if row.len() > MAX_WORDS || !row.iter().all(word_ok) {
            return Err(too_long());
        }
        if !row.first().is_some_and(|w| w.starts_with('-')) {
            return Err(msg!(
                "err.dockerRecreate.option",
                "启动参数第 {line} 行要以 - 开头",
                line
            ));
        }
        if let Some(f) = row.iter().find_map(|w| forbidden(w)) {
            return Err(msg!(
                "err.dockerRecreate.forbidden",
                "启动参数第 {line} 行不能使用 {flag}",
                line,
                flag = f
            ));
        }
    }
    if !i.command.iter().all(word_ok) {
        return Err(too_long());
    }
    for net in &i.networks {
        let bad_ip = net
            .ip
            .as_deref()
            .is_some_and(|ip| ip.parse::<IpAddr>().is_err());
        if !valid_net_name(&net.name)
            || net.aliases.len() > MAX_NETWORKS
            || !net.aliases.iter().all(|a| valid_net_name(a))
            || bad_ip
        {
            return Err(msg!(
                "err.dockerRecreate.network",
                "网络 {name} 的设置无效",
                name = net.name
            ));
        }
    }
    Ok(())
}

// -------------------- 执行脚本 -------------------- //

/// 按 POSIX shell 的规则加单引号，内容只会作为一个参数。
pub fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// docker inspect 里自定义的 seccomp 配置是 JSON 内容，docker 命令却只接受文件路径，执行时改成从标准输入读。
/// 返回换成 /dev/stdin 后的参数和 JSON 内容。
fn split_seccomp(options: &[Vec<String>]) -> (Vec<Vec<String>>, Option<String>) {
    let mut options = options.to_vec();
    let mut json = None;
    for row in &mut options {
        for i in 0..row.len() {
            let prefix = if i > 0 && row[i - 1] == "--security-opt" {
                "seccomp="
            } else {
                "--security-opt=seccomp="
            };
            if let Some(v) = row[i]
                .strip_prefix(prefix)
                .filter(|v| v.trim_start().starts_with('{'))
            {
                json = Some(v.to_string());
                row[i] = format!("{prefix}/dev/stdin");
            }
        }
    }
    (options, json)
}

/// 生成执行脚本需要的信息；容器名和 ID 由后端按原容器填写，不取前端传来的值。
pub struct Script<'a> {
    /// 每次随机生成的前缀，后端按它识别步骤，不会和 docker 的输出混淆。
    pub marker: &'a str,
    pub sudo: bool,
    pub id: &'a str,
    pub name: &'a str,
    pub backup: &'a str,
    pub state: RunState,
    pub input: &'a Input,
}

/// 拉取镜像时，后台读标准输入：channel 关闭（取消或连接断开）时结束拉取，旧容器还没有动过。
/// 拉取完成后输出 ready，等后端回复 go 才往下走，过了这一步就不能取消了。
/// 之后 docker 的输出都由 shell 接住，连接断开、输出写不出去时继续执行到成功或回滚。
/// 更换 compose 服务的镜像也用这一段，img 可以是空格分隔的多个镜像（镜像名里没有空格和通配符），逐个拉取。
/// 前面要先用 [`stop_fn`] 定义 stop，并定义 pulled，在每个镜像拉取后调用。
pub const PRELUDE: &str = r#"trap '' HUP PIPE
LC_ALL=C; export LC_ALL
say() { printf '%s\n' "$*"; }
errs() { printf '%s\n' "$1" | tail -n 5 | while IFS= read -r l; do [ -n "$l" ] && say "$M err $l"; done; }
new=
exec 3<&0
say "$M step pull"
for i in $img; do
  $D pull -- "$i" & p=$!
  ( while read -r x; do :; done; stop "$p" ) <&3 & w=$!
  wait "$p"; rc=$?
  kill "$w" 2>/dev/null; wait "$w" 2>/dev/null
  [ "$rc" -eq 0 ] && pulled "$i" || { say "$M fail pull"; exit 1; }
done
say "$M ready"
read -r go <&3 && [ "$go" = go ] || exit 1
exec 3<&- </dev/null
"#;

const CHECK: &str = r#"say "$M step check"
sleep 5
st=$($D inspect --type container --format '{{.State.Running}} {{.State.Restarting}} {{.State.ExitCode}} {{.RestartCount}}' -- "$new" 2>/dev/null)
case "$st" in
  "true false "*" 0") ;;
  *) say "$M state $st"; l=$($D logs --tail 20 -- "$new" 2>&1); say "$M logs"; [ -z "$l" ] || printf '%s\n' "$l"; say "$M endlogs"
     say "$M fail check"; rollback ;;
esac
"#;

impl Script<'_> {
    pub fn render(&self) -> String {
        let i = self.input;
        let active = self.state.active();
        let docker = if self.sudo {
            "sudo -n docker"
        } else {
            "docker"
        };
        let mut s = format!(
            "M={}\nD={}\ncid={}\nname={}\nbak={}\nimg={}\n",
            quote(self.marker),
            quote(docker),
            quote(self.id),
            quote(self.name),
            quote(self.backup),
            quote(&i.image),
        );
        s.push_str(stop_fn(self.sudo));
        s.push_str("\npulled() { :; }\n");
        s.push_str(PRELUDE);

        let (options, seccomp) = split_seccomp(&i.options);
        s.push_str("say \"$M step stop\"\n");
        // 先用这份配置试着创建一个容器，读不了或格式不对时旧容器还没有停。
        if let Some(json) = &seccomp {
            s.push_str(&format!(
                "sec={}\no=$(printf '%s' \"$sec\" | $D create --network none --security-opt seccomp=/dev/stdin -- \"$img\" true 2>&1) || {{ errs \"$o\"; say \"$M fail stop\"; exit 1; }}\n\
                 $D rm -f -v -- \"$(printf '%s\\n' \"$o\" | tail -n 1)\" >/dev/null 2>&1\n",
                quote(json)
            ));
        }
        if self.state == RunState::Paused {
            s.push_str("$D unpause -- \"$cid\" >/dev/null 2>&1\n");
        }
        if active {
            s.push_str(
                "e=$($D stop -- \"$cid\" 2>&1 >/dev/null) || { errs \"$e\"; say \"$M fail stop\"; exit 1; }\n",
            );
        }
        let restart_old = if active {
            " && $D start -- \"$cid\" >/dev/null 2>&1"
        } else {
            ""
        };
        s.push_str(&format!(
            "e=$($D rename -- \"$cid\" \"$bak\" 2>&1 >/dev/null) || {{ errs \"$e\"; say \"$M fail stop\";{} exit 1; }}\n",
            if active { " $D start -- \"$cid\" >/dev/null 2>&1;" } else { "" }
        ));
        s.push_str(&format!(
            "rollback() {{\n  say \"$M rollback\"\n  [ -n \"$new\" ] && $D rm -f -- \"$new\" >/dev/null 2>&1\n  \
             if $D rename -- \"$cid\" \"$name\" >/dev/null 2>&1{restart_old}; then say \"$M restored\"; else say \"$M unrestored\"; fi\n  exit 1\n}}\n"
        ));

        let input = if seccomp.is_some() {
            "printf '%s' \"$sec\" | "
        } else {
            ""
        };
        s.push_str(&format!(
            "say \"$M step create\"\no=$({input}$D create --name \"$name\""
        ));
        for row in &options {
            for w in row {
                s.push(' ');
                s.push_str(&quote(w));
            }
        }
        s.push_str(" -- \"$img\"");
        for w in &i.command {
            s.push(' ');
            s.push_str(&quote(w));
        }
        s.push_str(
            " 2>&1) || { errs \"$o\"; say \"$M fail create\"; rollback; }\nnew=$(printf '%s\\n' \"$o\" | tail -n 1)\n",
        );

        if !i.networks.is_empty() {
            s.push_str("say \"$M step network\"\n");
            for n in &i.networks {
                s.push_str("e=$($D network connect");
                for a in &n.aliases {
                    s.push_str(&format!(" --alias {}", quote(a)));
                }
                if let Some(ip) = &n.ip {
                    let f = if ip.contains(':') { "--ip6" } else { "--ip" };
                    s.push_str(&format!(" {f} {}", quote(ip)));
                }
                s.push_str(&format!(
                    " -- {} \"$new\" 2>&1 >/dev/null) || {{ errs \"$e\"; say \"$M fail network\"; rollback; }}\nsay \"$M net\"\n",
                    quote(&n.name)
                ));
            }
        }

        if active {
            s.push_str(
                "say \"$M step start\"\ne=$($D start -- \"$new\" 2>&1 >/dev/null) || { errs \"$e\"; say \"$M fail start\"; rollback; }\n",
            );
            s.push_str(CHECK);
        }

        s.push_str(
            "say \"$M step cleanup\"\ne=$($D rm -- \"$cid\" 2>&1 >/dev/null) || { errs \"$e\"; say \"$M leftover\"; }\nsay \"$M done\"\n",
        );
        s
    }
}

// -------------------- 解析脚本输出 -------------------- //

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Step {
    Pull,
    Stop,
    Create,
    Network,
    Start,
    Check,
    Cleanup,
    Rollback,
    /// compose：备份并修改配置文件。
    Edit,
    /// compose：用 docker compose up 重建服务。
    Up,
}

impl Step {
    fn parse(s: &str) -> Option<Step> {
        Some(match s {
            "pull" => Step::Pull,
            "stop" => Step::Stop,
            "edit" => Step::Edit,
            "up" => Step::Up,
            "create" => Step::Create,
            "network" => Step::Network,
            "start" => Step::Start,
            "check" => Step::Check,
            "cleanup" => Step::Cleanup,
            _ => return None,
        })
    }
}

/// 检查运行状态失败时新容器的状态；有重启策略的容器启动后马上退出时，检查那一刻可能刚好在运行，要看重启次数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckState {
    pub running: bool,
    pub restarting: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i64>,
    pub restarts: u32,
}

/// 失败后原来的容器怎么样了。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Rollback {
    /// 失败在停止旧容器之前，原来的容器没有变化。
    None,
    Restored,
    /// Compose 配置文件已经恢复，但未能恢复或验证原服务。
    FilesRestored,
    /// 回滚也失败了，旧容器还叫备份名。
    Unrestored,
    /// 脚本中途结束，不知道现在的状态。
    Unknown,
}

/// 推给前端的事件，不含原始输出；done、failed、cancelled、disconnected 一定是最后一条。
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum RunEvent {
    Step {
        step: Step,
    },
    /// 拉取的层数，或接入网络的个数；total 为 0 表示只知道在进行中。
    Progress {
        done: u32,
        total: u32,
    },
    /// 本机已有最新的镜像。
    UpToDate,
    Done {
        /// 旧容器没能删除时是它的备份名。
        #[serde(skip_serializing_if = "Option::is_none")]
        leftover: Option<String>,
    },
    Failed {
        step: Step,
        /// 失败原因，取自 docker 报错的最后几行。
        reason: Vec<String>,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        issues: Vec<Msg>,
        #[serde(skip_serializing_if = "Option::is_none")]
        state: Option<CheckState>,
        #[serde(skip_serializing_if = "Option::is_none")]
        logs: Option<Vec<String>>,
        rollback: Rollback,
        backup: String,
    },
    /// 拉取时取消，原来的容器没有变化。
    Cancelled,
    /// SSH 连接断开；changed 为 true 时已经开始停止旧容器，服务器上会继续完成或回滚。
    Disconnected {
        changed: bool,
    },
}

/// [`Parser::feed`] 的结果：要推给前端的事件，或拉取完成、等待后端回复 go。
#[derive(Debug, Clone, PartialEq)]
pub enum Signal {
    Event(RunEvent),
    Ready,
}

const MAX_REASON: usize = 5;
const MAX_LOGS: usize = 50;
const MAX_LINE: usize = 64 * 1024;
const MAX_TEXT: usize = 1000;

/// 解析脚本的输出：识别步骤标记和 docker pull 的层进度，保留每一步最后几行错误输出。
pub struct Parser {
    marker: String,
    out: Vec<u8>,
    err: Vec<u8>,
    step: Option<Step>,
    layers: Layers,
    nets: (u32, u32),
    reason: VecDeque<String>,
    in_logs: bool,
    logs: VecDeque<String>,
    state: Option<CheckState>,
    failed: Option<Step>,
    rollback: Option<Rollback>,
    backups: Vec<String>,
    issues: Vec<Msg>,
    before_rollback: Vec<String>,
    leftover: bool,
    done: bool,
}

pub(crate) fn clip(s: &str) -> String {
    let s = s.trim_end();
    match s.char_indices().nth(MAX_TEXT) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_string(),
    }
}

pub(crate) fn push_limited(q: &mut VecDeque<String>, line: String, max: usize) {
    if q.len() == max {
        q.pop_front();
    }
    q.push_back(line);
}

impl Parser {
    /// networks 是要接入的其余网络个数。
    pub fn new(marker: &str, networks: u32) -> Self {
        Parser {
            marker: format!("{marker} "),
            out: Vec::new(),
            err: Vec::new(),
            step: None,
            layers: Layers::new(Direction::Pull),
            nets: (0, networks),
            reason: VecDeque::new(),
            in_logs: false,
            logs: VecDeque::new(),
            state: None,
            failed: None,
            rollback: None,
            backups: Vec::new(),
            issues: Vec::new(),
            before_rollback: Vec::new(),
            leftover: false,
            done: false,
        }
    }

    pub fn step(&self) -> Option<Step> {
        self.step
    }

    pub fn reason(&self) -> Vec<String> {
        self.before_rollback
            .iter()
            .chain(&self.reason)
            .cloned()
            .collect()
    }

    pub fn feed(&mut self, stderr: bool, data: &[u8]) -> Vec<Signal> {
        let mut out = Vec::new();
        let mut buf = std::mem::take(if stderr { &mut self.err } else { &mut self.out });
        buf.extend_from_slice(data);
        let mut start = 0;
        while let Some(n) = buf[start..].iter().position(|&b| b == b'\n') {
            let line = String::from_utf8_lossy(&buf[start..start + n]).into_owned();
            self.line(stderr, line.trim_end_matches('\r'), &mut out);
            start += n + 1;
        }
        buf.drain(..start);
        if buf.len() > MAX_LINE {
            let line = String::from_utf8_lossy(&buf).into_owned();
            buf.clear();
            self.line(stderr, &line, &mut out);
        }
        *(if stderr { &mut self.err } else { &mut self.out }) = buf;
        out
    }

    fn line(&mut self, stderr: bool, line: &str, out: &mut Vec<Signal>) {
        if stderr {
            if !line.trim().is_empty() {
                push_limited(&mut self.reason, clip(line), MAX_REASON);
            }
            return;
        }
        let Some(rest) = line.strip_prefix(&self.marker) else {
            if self.in_logs {
                push_limited(&mut self.logs, clip(line), MAX_LOGS);
            } else if self.step == Some(Step::Pull) {
                match self.layers.line(line) {
                    Some(Update::Progress { done, total }) => {
                        out.push(Signal::Event(RunEvent::Progress { done, total }))
                    }
                    Some(Update::UpToDate) => out.push(Signal::Event(RunEvent::UpToDate)),
                    Some(Update::StopRefused) | None => {}
                }
            }
            return;
        };
        let (word, arg) = rest.split_once(' ').unwrap_or((rest, ""));
        match word {
            "step" => {
                if let Some(step) = Step::parse(arg) {
                    self.step = Some(step);
                    self.reason.clear();
                    out.push(Signal::Event(RunEvent::Step { step }));
                    if step == Step::Network {
                        out.push(Signal::Event(RunEvent::Progress {
                            done: 0,
                            total: self.nets.1,
                        }));
                    }
                }
            }
            "ready" => out.push(Signal::Ready),
            "net" => {
                self.nets.0 += 1;
                out.push(Signal::Event(RunEvent::Progress {
                    done: self.nets.0,
                    total: self.nets.1,
                }));
            }
            "err" => push_limited(&mut self.reason, clip(arg), MAX_REASON),
            "fail" => self.failed = Step::parse(arg),
            "rollback" => {
                self.before_rollback.extend(self.reason.drain(..));
                out.push(Signal::Event(RunEvent::Step {
                    step: Step::Rollback,
                }));
            }
            "restored" => self.rollback = Some(Rollback::Restored),
            "filesRestored" => self.rollback = Some(Rollback::FilesRestored),
            "unrestored" => self.rollback = Some(Rollback::Unrestored),
            "backup" => self.backups.push(arg.to_string()),
            "configMismatch" => self.issues.push(msg!(
                "err.composeRecreate.configMismatch",
                "无法确认合并后的 Compose 配置与预期一致，已停止自动部署"
            )),
            "serviceMismatch" => self.issues.push(msg!(
                "err.composeRecreate.serviceMismatch",
                "服务 {service} 的镜像标签、镜像 ID、容器数或状态与预期不符，或无法核实",
                service = arg
            )),
            "state" => {
                let mut it = arg.split_whitespace();
                self.state = Some(CheckState {
                    running: it.next() == Some("true"),
                    restarting: it.next() == Some("true"),
                    exit_code: it.next().and_then(|c| c.parse().ok()),
                    restarts: it.next().and_then(|c| c.parse().ok()).unwrap_or(0),
                });
            }
            "logs" => self.in_logs = true,
            "endlogs" => self.in_logs = false,
            "leftover" => self.leftover = true,
            "done" => self.done = true,
            _ => {}
        }
    }

    /// 输出结束后的结果；脚本没有输出 done 或完整的失败结果时为 None，由调用方按断开或取消处理。
    pub fn finish(&mut self, backup: &str) -> Option<RunEvent> {
        for stderr in [false, true] {
            let rest = std::mem::take(if stderr { &mut self.err } else { &mut self.out });
            if !rest.is_empty() {
                let line = String::from_utf8_lossy(&rest).into_owned();
                self.line(stderr, &line, &mut Vec::new());
            }
        }
        // 普通容器的备份名预先已知；Compose 仅采用脚本逐一确认仍存在的备份。
        let backup = if backup.is_empty() {
            self.backups.join("\n")
        } else {
            backup.to_string()
        };
        if self.done {
            return Some(RunEvent::Done {
                leftover: (self.leftover || !self.backups.is_empty()).then_some(backup),
            });
        }
        let step = self.failed?;
        let rollback = match step {
            Step::Pull | Step::Stop => Rollback::None,
            _ => self.rollback?,
        };
        Some(RunEvent::Failed {
            step,
            reason: self.reason(),
            issues: self.issues.clone(),
            state: self.state.clone(),
            logs: (step == Step::Check).then(|| self.logs.iter().cloned().collect()),
            rollback,
            backup,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn container() -> Value {
        json!({
            "Id": "3f9a2b1c4d5e6f708192a3b4c5d6e7f8091a2b3c4d5e6f708192a3b4c5d6e7f8",
            "Name": "/web",
            "Image": "sha256:aaaa",
            "State": { "Status": "running", "Running": true, "Paused": false, "Restarting": false },
            "HostConfig": {
                "Binds": ["/srv/html:/usr/share/nginx/html:ro"],
                "NetworkMode": "app-net",
                "PortBindings": {
                    "443/tcp": [{ "HostIp": "127.0.0.1", "HostPort": "8443" }],
                    "80/tcp": [{ "HostIp": "", "HostPort": "80" }],
                    "53/udp": [{ "HostIp": "0.0.0.0", "HostPort": "5353" }]
                },
                "RestartPolicy": { "Name": "unless-stopped", "MaximumRetryCount": 0 },
                "AutoRemove": false,
                "LogConfig": { "Type": "json-file", "Config": { "max-size": "10m" } },
                "ShmSize": 67108864,
                "Memory": 536870912,
                "MemorySwap": 0,
                "NanoCpus": 1500000000,
                "IpcMode": "private",
                "CgroupnsMode": "private",
                "Runtime": "runc",
                "Init": null,
                "Links": null,
                "ExtraHosts": ["db.local:10.0.0.5"],
                "CapAdd": ["NET_ADMIN"]
            },
            "Mounts": [
                { "Type": "bind", "Source": "/srv/html", "Destination": "/usr/share/nginx/html", "Mode": "ro", "RW": false, "Propagation": "rprivate" },
                { "Type": "volume", "Name": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef", "Destination": "/var/cache/nginx", "Driver": "local", "Mode": "", "RW": true },
                { "Type": "volume", "Name": "web-logs", "Destination": "/var/log/nginx", "Driver": "local", "Mode": "z", "RW": true }
            ],
            "Config": {
                "Hostname": "3f9a2b1c4d5e",
                "Env": ["TZ=Asia/Shanghai", "PORT=9000", "PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin", "NGINX_VERSION=1.25.3"],
                "Cmd": ["nginx", "-g", "daemon off;"],
                "Image": "nginx:1.25",
                "Volumes": { "/var/cache/nginx": {} },
                "Entrypoint": ["/docker-entrypoint.sh"],
                "ExposedPorts": { "80/tcp": {}, "9100/tcp": {} },
                "Labels": { "maintainer": "NGINX Docker Maintainers", "app": "web" },
                "StopSignal": "SIGQUIT",
                "Tty": false,
                "OpenStdin": false
            },
            "NetworkSettings": {
                "Networks": {
                    "app-net": {
                        "IPAMConfig": { "IPv4Address": "172.20.0.10" },
                        "Aliases": ["web", "3f9a2b1c4d5e", "www"]
                    },
                    "monitor-net": {
                        "IPAMConfig": null,
                        "Aliases": ["3f9a2b1c4d5e", "web", "nginx"]
                    }
                }
            }
        })
    }

    fn image() -> Value {
        json!({
            "Id": "sha256:aaaa",
            "Config": {
                "Env": ["PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin", "NGINX_VERSION=1.25.3", "PORT=80"],
                "Cmd": ["nginx", "-g", "daemon off;"],
                "Entrypoint": ["/docker-entrypoint.sh"],
                "ExposedPorts": { "80/tcp": {} },
                "Labels": { "maintainer": "NGINX Docker Maintainers" },
                "StopSignal": "SIGQUIT",
                "Volumes": null
            }
        })
    }

    fn daemon() -> Daemon {
        Daemon {
            log_driver: "json-file".into(),
            cgroup: "2".into(),
        }
    }

    fn opts(p: &Plan) -> Vec<String> {
        p.options.iter().map(|o| o.join(" ")).collect()
    }

    #[test]
    fn restores_user_options() {
        let p = plan(&container(), Some(&image()), &daemon()).unwrap();
        assert_eq!(p.name, "web");
        assert_eq!(p.image, "nginx:1.25");
        assert_eq!(p.state, RunState::Running);
        assert!(p.command.is_empty(), "和镜像相同的启动命令不写");
        assert!(p.unsupported.is_empty());
        assert_eq!(
            opts(&p),
            vec![
                "--restart unless-stopped",
                "--network app-net",
                "--network-alias www",
                "--ip 172.20.0.10",
                "-p 0.0.0.0:5353:53/udp",
                "-p 80:80",
                "-p 127.0.0.1:8443:443",
                "--expose 9100",
                "-v /srv/html:/usr/share/nginx/html:ro",
                "-v 0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef:/var/cache/nginx",
                "-v web-logs:/var/log/nginx",
                "-e TZ=Asia/Shanghai",
                "-e PORT=9000",
                "-l app=web",
                "--add-host db.local:10.0.0.5",
                "--cap-add NET_ADMIN",
                "--memory 512m",
                "--cpus 1.5",
                "--log-opt max-size=10m",
            ]
        );
        assert_eq!(
            p.networks,
            vec![Network {
                name: "monitor-net".into(),
                aliases: vec!["nginx".into()],
                ip: None
            }]
        );
    }

    #[test]
    fn entrypoint_and_cmd() {
        let mut c = container();
        c["Config"]["Entrypoint"] = json!(["/bin/sh", "-c"]);
        c["Config"]["Cmd"] = json!(["echo hi"]);
        let p = plan(&c, Some(&image()), &daemon()).unwrap();
        assert!(opts(&p).contains(&"--entrypoint /bin/sh".to_string()));
        assert_eq!(
            p.command,
            vec!["-c", "echo hi"],
            "多段 entrypoint 的其余部分放到命令最前面"
        );

        c["Config"]["Entrypoint"] = json!(["/docker-entrypoint.sh"]);
        c["Config"]["Cmd"] = json!(["nginx-debug", "-g", "daemon off;"]);
        let p = plan(&c, Some(&image()), &daemon()).unwrap();
        assert!(!opts(&p).iter().any(|o| o.starts_with("--entrypoint")));
        assert_eq!(p.command, vec!["nginx-debug", "-g", "daemon off;"]);

        c["Config"]["Entrypoint"] = json!(null);
        let p = plan(&c, Some(&image()), &daemon()).unwrap();
        assert!(
            opts(&p).contains(&"--entrypoint ".to_string()),
            "清空了 entrypoint"
        );
    }

    #[test]
    fn entrypoint_same_as_image_without_cmd() {
        let mut c = container();
        c["Config"]["Cmd"] = json!(null);
        let p = plan(&c, Some(&image()), &daemon()).unwrap();
        assert!(
            opts(&p).contains(&"--entrypoint /docker-entrypoint.sh".to_string()),
            "不写会带上镜像的 CMD"
        );
        assert!(p.command.is_empty());

        let mut img = image();
        img["Config"]["Entrypoint"] = json!(["/bin/sh", "-c"]);
        c["Config"]["Entrypoint"] = json!(["/bin/sh", "-c"]);
        let p = plan(&c, Some(&img), &daemon()).unwrap();
        assert!(opts(&p).contains(&"--entrypoint /bin/sh".to_string()));
        assert_eq!(p.command, vec!["-c"]);

        img["Config"]["Cmd"] = json!(null);
        let p = plan(&c, Some(&img), &daemon()).unwrap();
        assert!(
            !opts(&p).iter().any(|o| o.starts_with("--entrypoint")),
            "镜像也没有 CMD 时不用写"
        );
    }

    #[test]
    fn port_addresses() {
        let ports = |list: Value| {
            let mut c = container();
            c["HostConfig"]["PortBindings"] = json!({ "80/tcp": list });
            let p = plan(&c, Some(&image()), &daemon()).unwrap();
            opts(&p)
                .into_iter()
                .filter(|o| o.starts_with("-p "))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            ports(json!([{ "HostIp": "", "HostPort": "8080" }])),
            vec!["-p 8080:80"]
        );
        assert_eq!(
            ports(json!([{ "HostIp": "0.0.0.0", "HostPort": "8080" }])),
            vec!["-p 0.0.0.0:8080:80"],
            "只监听 IPv4"
        );
        assert_eq!(
            ports(
                json!([{ "HostIp": "0.0.0.0", "HostPort": "8080" }, { "HostIp": "::", "HostPort": "8080" }])
            ),
            vec!["-p 8080:80", "-p [::]:8080:80"]
        );
        assert_eq!(
            ports(
                json!([{ "HostIp": "0.0.0.0", "HostPort": "8080" }, { "HostIp": "::", "HostPort": "9090" }])
            ),
            vec!["-p 0.0.0.0:8080:80", "-p [::]:9090:80"],
            "端口不同时不算一对"
        );
        assert_eq!(
            ports(json!([{ "HostIp": "0.0.0.0", "HostPort": "" }])),
            vec!["-p 0.0.0.0::80"]
        );
    }

    #[test]
    fn moved_network() {
        let mut c = container();
        c["NetworkSettings"]["Networks"] =
            json!({ "new-net": { "NetworkID": "9f8e", "Aliases": ["api"] } });
        let p = plan(&c, Some(&image()), &daemon()).unwrap();
        let o = opts(&p);
        assert!(o.contains(&"--network new-net".to_string()), "用现在的网络");
        assert!(o.contains(&"--network-alias api".to_string()));
        assert!(!o.iter().any(|x| x.contains("app-net")));
        assert!(p.networks.is_empty());

        c["HostConfig"]["NetworkMode"] = json!("9f8e7d6c");
        c["NetworkSettings"]["Networks"] =
            json!({ "a-net": { "NetworkID": "1111" }, "b-net": { "NetworkID": "9f8e7d6c5b4a" } });
        let p = plan(&c, Some(&image()), &daemon()).unwrap();
        assert!(
            opts(&p).contains(&"--network b-net".to_string()),
            "用网络 ID 指定时换成名称"
        );
        assert_eq!(p.networks.len(), 1);
        assert_eq!(p.networks[0].name, "a-net");

        c["NetworkSettings"]["Networks"] = json!({});
        let p = plan(&c, Some(&image()), &daemon()).unwrap();
        assert!(opts(&p).contains(&"--network 9f8e7d6c".to_string()));
    }

    #[test]
    fn mac_and_endpoint_settings() {
        let run = |running: bool, ep: Value| {
            let mut c = container();
            c["State"]["Running"] = json!(running);
            c["NetworkSettings"]["Networks"] = json!({ "app-net": ep.clone(), "monitor-net": ep });
            let p = plan(&c, Some(&image()), &daemon()).unwrap();
            let mac = opts(&p)
                .into_iter()
                .find(|o| o.starts_with("--mac-address"));
            (
                mac,
                p.unsupported
                    .into_iter()
                    .map(|m| m.i18n)
                    .collect::<Vec<_>>(),
            )
        };
        let mac = |running, mac: &str, ip: &str| {
            run(running, json!({ "MacAddress": mac, "IPAddress": ip }))
        };
        let lost = vec!["docker.recreate.lost.mac"];

        assert_eq!(
            mac(true, "00:16:3e:01:02:03", "172.20.0.2"),
            (Some("--mac-address 00:16:3e:01:02:03".into()), lost.clone())
        );
        assert_eq!(
            mac(true, "02:42:ac:11:00:99", "172.20.0.2"),
            (Some("--mac-address 02:42:ac:11:00:99".into()), lost.clone())
        );
        assert_eq!(
            mac(false, "ce:0a:11:22:33:44", ""),
            (Some("--mac-address ce:0a:11:22:33:44".into()), lost)
        );
        assert_eq!(
            mac(true, "02:42:ac:14:00:02", "172.20.0.2"),
            (None, vec![]),
            "旧版按 IP 生成的"
        );
        assert_eq!(
            mac(true, "ce:0a:11:22:33:44", "172.20.0.2"),
            (None, vec![]),
            "新版随机生成的"
        );
        assert_eq!(mac(false, "", ""), (None, vec![]));

        let (_, l) = run(
            true,
            json!({ "DriverOpts": { "com.docker.network.endpoint.ifname": "eth5" }, "GwPriority": 10 }),
        );
        assert_eq!(
            l.iter()
                .filter(|k| **k == "docker.recreate.lost.driverOpts")
                .count(),
            2
        );
        assert_eq!(
            l.iter()
                .filter(|k| **k == "docker.recreate.lost.gwPriority")
                .count(),
            2
        );
        assert_eq!(
            run(true, json!({ "DriverOpts": {}, "GwPriority": 0 })).1,
            Vec::<String>::new()
        );

        let mut c = container();
        c["Config"]["MacAddress"] = json!("02:42:ac:11:00:99");
        c["NetworkSettings"]["Networks"]["app-net"]["MacAddress"] = json!("02:42:ac:11:00:99");
        let p = plan(&c, Some(&image()), &daemon()).unwrap();
        assert_eq!(
            opts(&p)
                .iter()
                .filter(|o| o.starts_with("--mac-address"))
                .count(),
            1
        );
    }

    #[test]
    fn restores_uncommon_settings() {
        let mut c = container();
        let h = &mut c["HostConfig"];
        h["IpcMode"] = json!("shareable");
        h["MaskedPaths"] = json!([]);
        h["ReadonlyPaths"] = json!([]);
        h["DeviceCgroupRules"] = json!(["c 188:* rmw"]);
        h["CpuRealtimePeriod"] = json!(1000000);
        h["CpuRealtimeRuntime"] = json!(950000);
        h["BlkioWeightDevice"] = json!([{ "Path": "/dev/sda", "Weight": 200 }]);
        h["BlkioDeviceReadBps"] = json!([{ "Path": "/dev/sda", "Rate": 1048576 }]);
        h["BlkioDeviceWriteIOps"] = json!([{ "Path": "/dev/sda", "Rate": 50 }]);
        h["Annotations"] = json!({ "a.b": "c" });
        h["Mounts"] = json!([
            { "Type": "volume", "Source": "data", "Target": "/data", "ReadOnly": true, "VolumeOptions": { "NoCopy": true, "Subpath": "sub" } },
            { "Type": "volume", "Source": "web-logs", "Target": "/var/log/nginx", "VolumeOptions": { "NoCopy": true } }
        ]);
        c["Mounts"].as_array_mut().unwrap().push(json!({ "Type": "volume", "Name": "data", "Destination": "/data", "Mode": "z", "RW": false }));
        let p = plan(&c, Some(&image()), &daemon()).unwrap();
        let o = opts(&p);
        for want in [
            "--ipc shareable",
            "--security-opt systempaths=unconfined",
            "--device-cgroup-rule c 188:* rmw",
            "--cpu-rt-period 1000000",
            "--cpu-rt-runtime 950000",
            "--blkio-weight-device /dev/sda:200",
            "--device-read-bps /dev/sda:1048576",
            "--device-write-iops /dev/sda:50",
            "--annotation a.b=c",
            "--mount type=volume,source=data,target=/data,readonly,volume-subpath=sub,volume-nocopy",
            "-v web-logs:/var/log/nginx:nocopy",
        ] {
            assert!(o.contains(&want.to_string()), "{want}: {o:?}");
        }

        for (masked, privileged) in [
            (json!(null), false),
            (json!(["/proc/kcore"]), false),
            (json!([]), true),
        ] {
            c["HostConfig"]["MaskedPaths"] = masked;
            c["HostConfig"]["Privileged"] = json!(privileged);
            let p = plan(&c, Some(&image()), &daemon()).unwrap();
            assert!(!opts(&p).iter().any(|o| o.contains("systempaths")));
        }
    }

    #[test]
    fn without_image_config() {
        let p = plan(&container(), None, &daemon()).unwrap();
        assert_eq!(p.unsupported[0].i18n, "docker.recreate.lost.noImage");
        assert!(opts(&p).contains(&"-e NGINX_VERSION=1.25.3".to_string()));
        assert_eq!(p.command, vec!["nginx", "-g", "daemon off;"]);
    }

    #[test]
    fn defaults_and_special_settings() {
        let mut c = container();
        let h = &mut c["HostConfig"];
        h["NetworkMode"] = json!("bridge");
        h["LogConfig"] = json!({ "Type": "syslog", "Config": {} });
        h["RestartPolicy"] = json!({ "Name": "on-failure", "MaximumRetryCount": 3 });
        h["Links"] = json!(["/db:/web/db"]);
        h["ShmSize"] = json!(268435456);
        h["DeviceRequests"] =
            json!([{ "Driver": "", "Count": -1, "DeviceIDs": null, "Capabilities": [["gpu"]] }]);
        h["Devices"] = json!([{ "PathOnHost": "/dev/fuse", "PathInContainer": "/dev/fuse", "CgroupPermissions": "rwm" }]);
        c["Config"]["Hostname"] = json!("myhost");
        c["NetworkSettings"]["Networks"] = json!({ "bridge": { "Aliases": null } });
        c["Config"]["Labels"] = json!({ "com.docker.compose.project": "site" });
        let p = plan(&c, Some(&image()), &daemon()).unwrap();
        let o = opts(&p);
        assert!(
            !o.iter().any(|x| x.starts_with("--network")),
            "默认的 bridge 不写"
        );
        assert!(o.contains(&"--log-driver syslog".to_string()));
        assert!(o.contains(&"--restart on-failure:3".to_string()));
        assert!(o.contains(&"--shm-size 256m".to_string()));
        assert!(o.contains(&"--gpus all".to_string()));
        assert!(o.contains(&"--device /dev/fuse".to_string()));
        assert!(o.contains(&"--hostname myhost".to_string()));
        assert!(p.networks.is_empty());
        assert_eq!(p.compose.as_deref(), Some("site"));
        assert_eq!(p.unsupported[0].i18n, "docker.recreate.lost.links");

        let mut c = container();
        c["HostConfig"]["NetworkMode"] = json!("host");
        c["HostConfig"]["AutoRemove"] = json!(true);
        c["State"] = json!({ "Running": false, "Paused": false });
        let p = plan(&c, Some(&image()), &daemon()).unwrap();
        assert!(opts(&p).contains(&"--network host".to_string()));
        assert!(p.networks.is_empty(), "host 网络不接其他网络");
        assert!(p.auto_remove);
        assert_eq!(p.state, RunState::Stopped);
    }

    fn input() -> Input {
        Input {
            container: "web".into(),
            id: "abc".into(),
            image_id: "sha256:aaaa".into(),
            revision: String::new(),
            state: RunState::Running,
            image: "nginx:1.27".into(),
            options: vec![
                vec!["-p".into(), "80:80".into()],
                vec!["-e".into(), "APP_TITLE=My 'Site'; $(id) && rm -rf /".into()],
            ],
            command: vec![],
            networks: vec![Network {
                name: "monitor-net".into(),
                aliases: vec!["nginx".into()],
                ip: Some("172.21.0.5".into()),
            }],
        }
    }

    #[test]
    fn image_names() {
        for ok in [
            "nginx",
            "nginx:1.27",
            "library/nginx:1.27-alpine",
            "registry.example.com:5000/team/app:v1",
            "localhost/app",
            "ghcr.io/owner/my_app__x:latest",
            "nginx@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        ] {
            assert!(valid_image(ok), "{ok}");
        }
        for bad in [
            "",
            "Nginx",
            "nginx:",
            "nginx:-x",
            "a b",
            "app;rm",
            "-x",
            "nginx@sha256:xyz",
            "a//b",
        ] {
            assert!(!valid_image(bad), "{bad}");
        }
    }

    #[test]
    fn validates_input() {
        assert!(validate(&input()).is_ok());
        let check = |f: fn(&mut Input), key: &str| {
            let mut i = input();
            f(&mut i);
            assert_eq!(validate(&i).unwrap_err().i18n, key);
        };
        check(|i| i.image = "Bad Image".into(), "err.dockerRecreate.image");
        check(
            |i| i.options.push(vec!["80:80".into()]),
            "err.dockerRecreate.option",
        );
        check(|i| i.options.push(vec![]), "err.dockerRecreate.option");
        check(
            |i| i.options.push(vec!["--name".into(), "x".into()]),
            "err.dockerRecreate.forbidden",
        );
        check(
            |i| i.options.push(vec!["--name=x".into()]),
            "err.dockerRecreate.forbidden",
        );
        check(
            |i| i.options.push(vec!["--rm".into()]),
            "err.dockerRecreate.forbidden",
        );
        check(
            |i| i.options.push(vec!["-e".into(), "X".into(), "--rm".into()]),
            "err.dockerRecreate.forbidden",
        );
        check(
            |i| i.options.push(vec!["--".into()]),
            "err.dockerRecreate.forbidden",
        );
        check(
            |i| i.networks[0].name = "bad name".into(),
            "err.dockerRecreate.network",
        );
        check(
            |i| i.networks[0].ip = Some("172.21.0".into()),
            "err.dockerRecreate.network",
        );
        check(
            |i| i.networks[0].aliases.push("a;b".into()),
            "err.dockerRecreate.network",
        );
        let mut i = input();
        i.options.push(vec!["--rmx".into()]);
        i.networks[0].ip = Some("fd00::5".into());
        assert!(validate(&i).is_ok(), "只拒绝 --rm 本身");
    }

    #[test]
    fn script_quotes_every_word() {
        let i = input();
        let s = Script {
            marker: "#rt-8f3a",
            sudo: true,
            id: "abc",
            name: "web",
            backup: "web_old_20261211162200",
            state: RunState::Running,
            input: &i,
        }
        .render();
        assert!(s.contains("D='sudo -n docker'"));
        assert!(s.contains("trap '' HUP PIPE"));
        assert!(s.contains(
            r#"o=$($D create --name "$name" '-p' '80:80' '-e' 'APP_TITLE=My '\''Site'\''; $(id) && rm -rf /' -- "$img" 2>&1)"#
        ));
        assert!(s.contains(
            r#"e=$($D network connect --alias 'nginx' --ip '172.21.0.5' -- 'monitor-net' "$new""#
        ));
        assert!(s.contains("say \"$M step start\""));
        assert!(s.contains("say \"$M step check\""));
        assert!(s.contains("&& $D start -- \"$cid\" >/dev/null 2>&1; then say \"$M restored\""));
        assert!(s.contains("e=$($D stop -- \"$cid\""));
    }

    #[test]
    fn reject_stale_config_without_comparing_user_edits() {
        let original = container();
        let read = |c: &Value| plan(c, Some(&image()), &daemon()).unwrap();
        let p = read(&original);
        let mut request = input();
        request.id = p.id;
        request.image_id = p.image_id;
        request.revision = p.revision;
        request.options = vec![vec!["--restart".into(), "always".into()]];
        request.networks.clear();
        request.command = vec!["custom".into()];
        assert!(request.matches(&read(&original)));
        for (field, value) in [
            ("HostConfig", json!({"RestartPolicy":{"Name":"always"}})),
            ("HostConfig", json!({"Memory": 1024})),
            ("NetworkSettings", json!({"Networks":{"extra":{}}})),
            ("Name", json!("/renamed")),
        ] {
            let mut changed = original.clone();
            changed[field] = value;
            assert!(!request.matches(&read(&changed)), "{field}");
        }
        let mut live = original;
        live["State"]["Pid"] = json!(12345);
        assert!(request.matches(&read(&live)));
    }

    #[test]
    fn script_reads_seccomp_from_stdin() {
        let render = |options: Vec<Vec<String>>| {
            let mut i = input();
            i.options = options;
            Script {
                marker: "#rt-1",
                sudo: true,
                id: "abc",
                name: "web",
                backup: "b",
                state: RunState::Running,
                input: &i,
            }
            .render()
        };
        let s = render(vec![
            vec!["--security-opt".into(), r#"seccomp={"a":"it's"}"#.into()],
            vec!["-e".into(), "seccomp={x".into()],
        ]);
        assert!(s.contains(r#"sec='{"a":"it'\''s"}'"#));
        assert!(s.contains(
            r#"o=$(printf '%s' "$sec" | $D create --name "$name" '--security-opt' 'seccomp=/dev/stdin' '-e' 'seccomp={x' -- "$img" 2>&1)"#
        ));
        let check = s.find("$D create --network none").unwrap();
        assert!(
            check < s.find("$D stop -- ").unwrap() && check < s.find("$D rename -- ").unwrap(),
            "停止旧容器之前先检查"
        );

        let s = render(vec![vec![r#"--security-opt=seccomp={"a":1}"#.into()]]);
        assert!(s.contains(r#"'--security-opt=seccomp=/dev/stdin' -- "$img""#));
        let s = render(vec![vec![
            "--security-opt".into(),
            "seccomp=/etc/docker/p.json".into(),
        ]]);
        assert!(
            s.contains("'seccomp=/etc/docker/p.json'") && !s.contains("sec="),
            "写文件路径时照原样"
        );
    }

    #[test]
    fn script_for_stopped_container() {
        let mut i = input();
        i.networks.clear();
        i.command = vec!["sh".into(), "-c".into(), "echo it's".into()];
        let s = Script {
            marker: "#rt-1",
            sudo: false,
            id: "abc",
            name: "web",
            backup: "web_old_1",
            state: RunState::Stopped,
            input: &i,
        }
        .render();
        assert!(s.contains("D='docker'"));
        assert!(!s.contains("step network"));
        assert!(!s.contains("step start"));
        assert!(!s.contains("step check"));
        assert!(!s.contains("$D stop"));
        assert!(!s.contains("$D start"), "原来没在运行，回滚时也不启动");
        assert!(s.contains(r#"-- "$img" 'sh' '-c' 'echo it'\''s' 2>&1)"#));
    }

    fn feed(p: &mut Parser, text: &str) -> Vec<Signal> {
        p.feed(false, text.as_bytes())
    }

    fn ev(e: RunEvent) -> Signal {
        Signal::Event(e)
    }

    #[test]
    fn parses_successful_run() {
        let mut p = Parser::new("#rt-1", 1);
        // 一行可能分几次收到。
        let mut got = feed(&mut p, "#rt-1 step pu");
        got.extend(feed(&mut p, "ll\n1.27: Pulling from library/nginx\n"));
        got.extend(feed(
            &mut p,
            "a2abf6c4d29d: Pulling fs layer\na9edb18cadd1: Already exists\na2abf6c4d29d: Downloading 1MB\n",
        ));
        got.extend(feed(
            &mut p,
            "a2abf6c4d29d: Pull complete\nDigest: sha256:x\n#rt-1 ready\n",
        ));
        assert_eq!(
            got,
            vec![
                ev(RunEvent::Step { step: Step::Pull }),
                ev(RunEvent::Progress { done: 0, total: 1 }),
                ev(RunEvent::Progress { done: 1, total: 2 }),
                ev(RunEvent::Progress { done: 2, total: 2 }),
                Signal::Ready,
            ]
        );
        let got = feed(
            &mut p,
            "#rt-1 step stop\n#rt-1 step create\n#rt-1 step network\n#rt-1 net\n#rt-1 step start\n#rt-1 step check\n#rt-1 step cleanup\n#rt-1 done\n",
        );
        assert!(got.contains(&ev(RunEvent::Progress { done: 1, total: 1 })));
        assert_eq!(p.finish("web_old"), Some(RunEvent::Done { leftover: None }));
    }

    #[test]
    fn parses_pull_progress_variants() {
        let mut p = Parser::new("#rt-1", 0);
        feed(&mut p, "#rt-1 step pull\n");
        let got = feed(
            &mut p,
            "1.27: Pulling from library/nginx\nDigest: sha256:x\nStatus: Image is up to date for nginx:1.27\n",
        );
        assert_eq!(got, vec![ev(RunEvent::UpToDate)]);

        let mut p = Parser::new("#rt-1", 0);
        feed(&mut p, "#rt-1 step pull\n");
        let got = feed(&mut p, "pulling image...\nunpacking done\n");
        assert!(got.is_empty(), "解析不到层信息时只报告进行中");
    }

    #[test]
    fn reports_verified_compose_backups_and_both_failures() {
        let mut p = Parser::new("#r", 0);
        feed(
            &mut p,
            "#r step up\n#r err deploy failed\n#r fail up\n#r rollback\n#r err restart failed\n#r filesRestored\n",
        );
        let Some(RunEvent::Failed {
            reason,
            rollback,
            backup,
            ..
        }) = p.finish("")
        else {
            panic!()
        };
        assert_eq!(rollback, Rollback::FilesRestored);
        assert_eq!(reason, ["deploy failed", "restart failed"]);
        assert!(backup.is_empty());

        let mut p = Parser::new("#r", 0);
        feed(
            &mut p,
            "#r step check\n#r serviceMismatch web\n#r fail check\n#r rollback\n#r err cp: permission denied\n#r backup /a.yml.bak\n#r backup /b c.yml.bak\n#r unrestored\n",
        );
        let Some(RunEvent::Failed {
            issues,
            rollback,
            backup,
            ..
        }) = p.finish("")
        else {
            panic!()
        };
        assert_eq!(rollback, Rollback::Unrestored);
        assert_eq!(issues[0].i18n, "err.composeRecreate.serviceMismatch");
        assert_eq!(backup, "/a.yml.bak\n/b c.yml.bak");
    }

    #[test]
    fn parses_failures() {
        let mut p = Parser::new("#rt-1", 0);
        feed(&mut p, "#rt-1 step pull\n");
        p.feed(
            true,
            b"Error response from daemon: manifest for nginx:1.99 not found: manifest unknown\n",
        );
        feed(&mut p, "#rt-1 fail pull\n");
        assert_eq!(
            p.finish("web_old"),
            Some(RunEvent::Failed {
                step: Step::Pull,
                issues: vec![],
                reason: vec!["Error response from daemon: manifest for nginx:1.99 not found: manifest unknown".into()],
                state: None,
                logs: None,
                rollback: Rollback::None,
                backup: "web_old".into(),
            })
        );

        let mut p = Parser::new("#rt-1", 0);
        let got = feed(
            &mut p,
            "#rt-1 step start\n#rt-1 step check\n#rt-1 state true false 1 4\n#rt-1 logs\nboom\nfatal: bad config\n#rt-1 endlogs\n#rt-1 fail check\n#rt-1 rollback\n#rt-1 restored\n",
        );
        assert_eq!(
            got.last(),
            Some(&ev(RunEvent::Step {
                step: Step::Rollback
            }))
        );
        match p.finish("web_old").unwrap() {
            RunEvent::Failed {
                step,
                state,
                logs,
                rollback,
                ..
            } => {
                assert_eq!(step, Step::Check);
                assert_eq!(
                    state,
                    Some(CheckState {
                        running: true,
                        restarting: false,
                        exit_code: Some(1),
                        restarts: 4
                    })
                );
                assert_eq!(logs.unwrap(), vec!["boom", "fatal: bad config"]);
                assert_eq!(rollback, Rollback::Restored);
            }
            e => panic!("{e:?}"),
        }

        let mut p = Parser::new("#rt-1", 0);
        feed(
            &mut p,
            "#rt-1 step create\n#rt-1 err docker: invalid reference format.\n#rt-1 fail create\n#rt-1 rollback\n",
        );
        assert_eq!(p.finish("web_old"), None, "回滚还没结束就断开了");
        feed(&mut p, "#rt-1 unrestored\n");
        match p.finish("web_old").unwrap() {
            RunEvent::Failed {
                reason, rollback, ..
            } => {
                assert_eq!(reason, vec!["docker: invalid reference format."]);
                assert_eq!(rollback, Rollback::Unrestored);
            }
            e => panic!("{e:?}"),
        }

        let mut p = Parser::new("#rt-1", 0);
        feed(
            &mut p,
            "#rt-1 step cleanup\n#rt-1 err Error: busy\n#rt-1 leftover\n#rt-1 done",
        );
        assert_eq!(
            p.finish("web_old"),
            Some(RunEvent::Done {
                leftover: Some("web_old".into())
            }),
            "最后一行没有换行也能识别"
        );
    }

    #[test]
    fn ignores_foreign_markers() {
        let mut p = Parser::new("#rt-1", 0);
        feed(&mut p, "#rt-2 done\n#rt-1x done\n");
        assert_eq!(p.finish("b"), None);
    }

    #[test]
    fn event_json() {
        assert_eq!(
            serde_json::to_value(RunEvent::UpToDate).unwrap(),
            json!({ "type": "upToDate" })
        );
        assert_eq!(
            serde_json::to_value(RunEvent::Failed {
                issues: vec![],
                step: Step::Check,
                reason: vec![],
                state: Some(CheckState {
                    running: false,
                    restarting: true,
                    exit_code: None,
                    restarts: 0
                }),
                logs: None,
                rollback: Rollback::Restored,
                backup: "b".into(),
            })
            .unwrap(),
            json!({ "type": "failed", "step": "check", "reason": [], "state": { "running": false, "restarting": true, "restarts": 0 }, "rollback": "restored", "backup": "b" })
        );
    }
}
