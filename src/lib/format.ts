import { t } from "./i18n";
import type { ConnKind, Connection, ProxyConfig, ProxyKind, ShellType, TabKind, Tunnel, TunnelState, TunnelType, TunnelView } from "./types";

export const isMac = navigator.userAgent.includes("Mac");
export const isWindows = navigator.userAgent.includes("Windows");
/** 快速连接的快捷键。终端里 Ctrl+K 是 shell 的删除到行尾，所以 Windows / Linux 上用 Ctrl+Shift+K。 */
export const QUICK_CONNECT_KEY = isMac ? "⌘K" : "Ctrl+Shift+K";
export const isQuickConnectKey = (e: KeyboardEvent) =>
  e.code === "KeyK" && !e.altKey && (isMac ? e.metaKey && !e.ctrlKey && !e.shiftKey : e.ctrlKey && e.shiftKey && !e.metaKey);

export const KIND_LABEL: Record<ConnKind, string> = { ssh: "SSH", rdp: "RDP" };

export const DEFAULT_SSH_PORT = 22;
export const DEFAULT_PORT: Record<ConnKind, number> = { ssh: DEFAULT_SSH_PORT, rdp: 3389 };
export const DEFAULT_USER: Record<ConnKind, string> = { ssh: "", rdp: "Administrator" };

/** 与后端 model.rs 的 RDP_MIN_SIZE、RDP_MAX_SIZE 一致。 */
export const RDP_MIN_SIZE = 200;
export const RDP_MAX_SIZE = 8192;

/** 连接标记颜色，值保存在 connections.json 的 color 字段。 */
export const CONN_COLORS = {
  red: "bg-red-500",
  orange: "bg-orange-500",
  yellow: "bg-yellow-400",
  green: "bg-emerald-500",
  cyan: "bg-cyan-500",
  blue: "bg-blue-500",
  purple: "bg-violet-500",
  pink: "bg-pink-500",
} as const;

export type ConnColor = keyof typeof CONN_COLORS;

export const colorClass = (c?: string) => (c && c in CONN_COLORS ? CONN_COLORS[c as ConnColor] : undefined);

export function hostPort(host: string, port: number) {
  return host.includes(":") ? `[${host}]:${port}` : `${host}:${port}`;
}

export const PROXY_KIND_LABEL: Record<Exclude<ProxyKind, "none">, string> = { socks5: "SOCKS5", http: "HTTP" };

/** 设置里的代理，例如 SOCKS5 127.0.0.1:7890；没有启用时为空。 */
export const proxyLabel = (p?: ProxyConfig) => (p && p.kind !== "none" ? `${PROXY_KIND_LABEL[p.kind]} ${hostPort(p.host, p.port)}` : undefined);

/** 列表中连接名下面的一行地址：用户@主机，端口不是默认端口时带上端口；没有用户名时只显示主机。 */
export function connAddress(c: Connection): string {
  const host = c.port === DEFAULT_PORT[c.kind] ? c.host : hostPort(c.host, c.port);
  return c.user ? `${c.user}@${host}` : host;
}

/** 无痕模式只有 SSH 连接有。 */
export const isIncognito = (c: Connection) => c.kind === "ssh" && !!c.incognito;

/** 打开连接时默认的标签类型。 */
export const defaultTab = (c: Connection): TabKind => (c.kind === "rdp" ? "rdp" : "term");

/** 1920 × 1080 */
export const formatResolution = (width: number, height: number) => `${width} × ${height}`;

/** 往返延迟（毫秒）：0.4 → 延迟 <1 ms，23.6 → 延迟 24 ms。 */
export const formatLatency = (ms: number) => t("status.latency", { ms: ms < 1 ? "<1" : Math.round(ms) });

/** 1536 → 1.5 KB；字节数原样显示，其余保留一位小数。 */
export function formatBytes(n: number): string {
  const units = ["B", "KB", "MB", "GB", "TB"];
  let i = 0;
  // 按保留一位小数后的值判断，避免显示成 1024.0 KB。
  while (Number(n.toFixed(1)) >= 1024 && i < units.length - 1) {
    n /= 1024;
    i++;
  }
  return i === 0 ? `${n} B` : `${n.toFixed(1)} ${units[i]}`;
}

/** 每秒的字节数：1536 → 1.5 KB/s。 */
export const formatRate = (n: number) => t("monitor.rate", { value: formatBytes(n) });

/** 每秒的字节数换算成带宽：1250000 → 10.0 Mbps。 */
export const formatMbps = (n: number) => t("tunnel.speed.mbps", { value: ((n * 8) / 1e6).toFixed(1) });

/** 12.345 → 12.3%；100 以上不保留小数。 */
export const formatPercent = (n: number) => `${n >= 100 ? Math.round(n) : n.toFixed(1)}%`;

/** 开机时长（秒）→ 3 天 4 小时、5 小时 6 分、7 分钟。 */
export function formatUptime(secs: number): string {
  const d = Math.floor(secs / 86400);
  const h = Math.floor((secs % 86400) / 3600);
  const m = Math.floor((secs % 3600) / 60);
  if (d > 0) return t("monitor.uptimeDays", { d, h });
  if (h > 0) return t("monitor.uptimeHours", { h, m });
  return t("monitor.uptimeMinutes", { m });
}

const pad = (n: number) => String(n).padStart(2, "0");

/** Unix 秒 → 本地时间 2026-11-17 09:05。 */
export function formatTime(secs: number): string {
  const d = new Date(secs * 1000);
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

/** docker logs 的时间戳（RFC 3339，精确到纳秒）→ 本地时间 2026-11-17 09:05:07；无法解析时原样返回。 */
export function formatLogTime(ts: string): string {
  const d = new Date(ts.replace(/(\.\d{3})\d+/, "$1"));
  if (Number.isNaN(d.getTime())) return ts;
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`;
}

/** docker 给出的时间（2024-01-02 10:00:00 +0800 CST）→ 本地时间 2024-01-02 10:00；无法解析时原样返回。 */
export function formatDockerTime(s: string): string {
  const m = /^(\d{4}-\d{2}-\d{2}) (\d{2}:\d{2}:\d{2})(?:\.\d+)? ([+-]\d{2})(\d{2})/.exec(s.trim());
  if (!m) return s;
  return formatTime(new Date(`${m[1]}T${m[2]}${m[3]}:${m[4]}`).getTime() / 1000);
}

/** 密钥类型：ssh-ed25519 → ED25519，ssh-rsa → RSA 4096，ecdsa-sha2-nistp256 → ECDSA P-256。 */
export function keyTypeLabel(k: { algorithm: string; bits?: number }): string {
  const a = k.algorithm;
  if (a === "ssh-ed25519") return "ED25519";
  if (a === "ssh-rsa" || a.startsWith("rsa-")) return k.bits ? `RSA ${k.bits}` : "RSA";
  if (a === "ssh-dss") return "DSA";
  const curve = /^ecdsa-sha2-nistp(\d+)$/.exec(a)?.[1];
  return curve ? `ECDSA P-${curve}` : a;
}

/** 跳板机的连接 ID。 */
export const jumpRef = (c: Connection): string | undefined => c.jumpId || undefined;

// ---------- 隧道 ----------

/** 从 ISO 时间到现在：12 秒、3 分 4 秒、5 小时 6 分、7 天 8 小时。 */
export function formatDuration(fromIso: string, now = Date.now()): string {
  const sec = Math.max(0, Math.floor((now - new Date(fromIso).getTime()) / 1000));
  if (sec < 60) return t("tunnel.duration.s", { s: sec });
  const min = Math.floor(sec / 60);
  if (min < 60) return t("tunnel.duration.ms", { m: min, s: sec % 60 });
  const h = Math.floor(min / 60);
  if (h < 24) return t("tunnel.duration.hm", { h, m: min % 60 });
  return t("tunnel.duration.dh", { d: Math.floor(h / 24), h: h % 24 });
}

/** ISO 时间 → 本地时间 09:05:07.123，用于日志。 */
export function formatClock(iso: string): string {
  const d = new Date(iso);
  return `${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}.${String(d.getMilliseconds()).padStart(3, "0")}`;
}

export const tunnelTypeLabel = (type: TunnelType) => t(`tunnel.type.${type}`);

export const TUNNEL_TYPE_FLAG: Record<TunnelType, string> = { local: "-L", remote: "-R", dynamic: "-D" };

export const tunnelStateLabel = (state: TunnelState) => t(`tunnel.state.${state}`);

/** 已启动（包括连接中、重连中和失败后等待处理）。 */
export const isTunnelActive = (s: TunnelState) => s !== "stopped";

/** 隧道链路的三段：起点 → SSH 连接 → 终点。conn 为空表示连接已被删除。 */
export function tunnelRoute(tunnel: TunnelView, conn?: Connection) {
  const listen = tunnel.status?.listenAddr || hostPort(tunnel.listenHost, tunnel.listenPort);
  const via = conn ? conn.name : t("conn.missing");
  const target = hostPort(tunnel.targetHost ?? "", tunnel.targetPort ?? 0);
  switch (tunnel.type) {
    case "local":
      return { from: t("tunnel.route.local", { addr: listen }), via, to: target };
    case "remote":
      return {
        from: t("tunnel.route.server", { addr: hostPort(tunnel.listenHost, tunnel.listenPort) }),
        via,
        to: t("tunnel.route.reachable", { addr: target }),
      };
    default:
      return {
        from: t("tunnel.route.local", { addr: listen }),
        via,
        to: t(tunnel.enableHttp ? "tunnel.route.anySocksHttp" : "tunnel.route.anySocks"),
      };
  }
}

/** 动态转发的代理地址，监听 0.0.0.0 时给出本机地址。 */
export function proxyUrl(tunnel: TunnelView, scheme: "socks5" | "http" = "socks5"): string {
  let addr = tunnel.status?.listenAddr || hostPort(tunnel.listenHost, tunnel.listenPort);
  addr = addr.replace(/^0\.0\.0\.0:/, "127.0.0.1:").replace(/^\[::\]:/, "127.0.0.1:");
  return `${scheme}://${addr}`;
}

export const SHELL_LABEL: Record<ShellType, string> = {
  bash: "Bash / Zsh",
  fish: "Fish",
  nushell: "Nushell",
  powershell: "PowerShell",
  cmd: "CMD",
};

/** 当前系统可选的终端，与 src-tauri/src/config.rs 的 SHELLS 一致。 */
export const shellOptions = (): ShellType[] =>
  isWindows ? ["powershell", "cmd", "bash", "fish", "nushell"] : ["bash", "fish", "nushell"];

/**
 * 把动态转发设为终端代理的命令，格式参考 Clash Verge Rev 的“复制环境变量”。
 * 开启 HTTP 代理时 http(s)_proxy 用 HTTP，all_proxy 始终用 SOCKS5。
 */
export function proxyEnvCommand(tunnel: TunnelView, shell: ShellType): string {
  const socks = proxyUrl(tunnel);
  const http = proxyUrl(tunnel, "http");
  const vars: [string, string][] = tunnel.enableHttp ? [["http_proxy", http], ["https_proxy", http]] : [];
  vars.push(["all_proxy", socks]);
  // IPv6 地址带 []，zsh 会当成通配符。
  const q = (v: string) => (/[[\]]/.test(v) ? `"${v}"` : v);
  switch (shell) {
    case "powershell":
      return vars.map(([k, v]) => `$env:${k.toUpperCase()}="${v}"`).join("; ");
    case "cmd":
      // 引号包住整个赋值，避免 & 前的空格进入变量值。
      return vars.map(([k, v]) => `set "${k.toUpperCase()}=${v}"`).join(" & ");
    case "fish":
      return vars.map(([k, v]) => `set -gx ${k} ${q(v)}`).join("; ");
    case "nushell":
      return `load-env {${vars.map(([k, v]) => `${k}: "${v}"`).join(", ")}}`;
    default:
      return `export ${vars.map(([k, v]) => `${k}=${q(v)}`).join(" ")}`;
  }
}

/** 隧道名为空时后端用“连接名:端口”，编辑器里作为占位提示。 */
export const defaultTunnelName = (t: Pick<Tunnel, "listenPort">, conn?: Connection) =>
  conn ? `${conn.name}:${t.listenPort}` : "";
