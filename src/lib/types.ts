// 与 src-tauri/src/model.rs、src-tauri/src/commands 对应。

import type { Language, Locale } from "./i18n";

/** 后端返回的国际化消息（src-tauri/src/i18n.rs 的 Msg），用 tm() 翻译。 */
export interface I18nMsg {
  i18n: string;
  params?: Record<string, string | I18nMsg>;
}

export type ThemeMode = "system" | "light" | "dark";
/** 最小化时缩小窗口，或关闭主界面、程序留在托盘。 */
export type MinimizeAction = "minimize" | "close";

export type ColorScheme = "auto" | "oneDark" | "dracula" | "nord" | "solarizedDark" | "solarizedLight";
export type CursorStyle = "block" | "bar" | "underline";

/** config.yaml 的 terminal 一节（src-tauri/src/config.rs 的 TerminalConfig）。 */
export interface TerminalSettings {
  /** 为空时使用界面的等宽字体。 */
  fontFamily: string;
  fontSize: number;
  scrollback: number;
  colorScheme: ColorScheme;
  cursorStyle: CursorStyle;
}

/** 设置页“终端”“SFTP”分类里的开关（src-tauri/src/config.rs 的 ToolsConfig），导出连接时一起导出。 */
export interface ToolsSettings {
  enhance: {
    /** 在 vim 等全屏程序里单击时把光标移到点击的位置。 */
    clickMovesCursor: boolean;
  };
  sftp: {
    /** 连接没有单独设置时，SFTP 是否用 sudo 以 root 身份打开。 */
    sudo: boolean;
    /** SFTP 跟随终端目录；开启时打开终端会注入报告当前目录的命令。 */
    followTerminal: boolean;
    /** 服务器有 GNU du 时，进入目录自动统计子目录大小。 */
    autoDirSize: boolean;
    /** 预览窗口里可以修改完整读入的文本文件并保存回服务器。 */
    editFiles: boolean;
    /** 右键“查看日志”适用的文件后缀，小写、带前导点；为空时不显示这一项。 */
    logSuffixes: string[];
  };
}

/** 复制代理环境变量命令时使用的终端语法。 */
export type ShellType = "bash" | "fish" | "nushell" | "powershell" | "cmd";

/** config.yaml 的 tunnel 一节（src-tauri/src/config.rs 的 TunnelConfig）。 */
export interface TunnelSettings {
  shell: ShellType;
}

export interface Settings {
  theme: ThemeMode;
  language: Language;
  /** 后端识别的系统语言，系统语言不受支持时为 en。 */
  systemLanguage: Locale;
  terminal: TerminalSettings;
  tools: ToolsSettings;
  tunnel: TunnelSettings;
  /** 关闭窗口时留在托盘，而不是退出程序。 */
  closeToTray: boolean;
  minimizeAction: MinimizeAction;
  /** 启动时不显示主界面，只在托盘中运行。 */
  silentStart: boolean;
  /** 开机自动启动，由系统记录，不写进配置文件。 */
  autoLaunch: boolean;
  version: string;
  proxy: ProxySettings;
}

/** none 表示不使用代理。 */
export type ProxyKind = "none" | "socks5" | "http";

/** 设置里的代理（src-tauri/src/config.rs 的 ProxyConfig），不含密码。 */
export interface ProxyConfig {
  kind: ProxyKind;
  host: string;
  port: number;
  /** 为空表示不认证 */
  user: string;
}

export interface ProxySettings extends ProxyConfig {
  hasPassword: boolean;
}

/** 保存或测试代理：密码留空表示使用已保存的，clearPassword 为 true 时删除已保存的密码。 */
export interface ProxyInput extends ProxyConfig {
  password?: string;
  clearPassword?: boolean;
}

/** 本机安装的字体（src-tauri/src/service/fonts.rs）。 */
export interface FontFamily {
  /** 保存到设置里的族名，一般是英文名。 */
  name: string;
  /** 简体中文族名，和 name 相同时没有。 */
  zhCn?: string;
  /** 繁体中文族名，和 name 相同时没有。 */
  zhTw?: string;
  monospace: boolean;
}

/** terminal、tools、tunnel 不传时保持不变。开机自启单独用 settings_set_autolaunch。 */
export type SettingsInput = Pick<Settings, "theme" | "language" | "closeToTray" | "minimizeAction" | "silentStart"> & {
  terminal?: TerminalSettings;
  tools?: ToolsSettings;
  tunnel?: TunnelSettings;
};

/** 见 src-tauri/src/update.rs。 */
export interface UpdateInfo {
  current: string;
  /** 尚未成功检查过时为空 */
  latest?: string;
  hasUpdate: boolean;
  checkedAt?: string;
  /** 更新内容（Markdown） */
  notes?: string;
  publishedAt?: string;
  /** 能否直接更新，否则只能前往下载页 */
  canInstall: boolean;
}

/** 检查、更新时访问 GitHub 的方式：via 为跳板机的连接 ID；为空时 proxy 为 true 经设置里的代理，否则直接访问。 */
export interface UpdateRoute {
  via?: string;
  proxy?: boolean;
}

// ---------- 连接 ----------

export type ConnKind = "ssh" | "rdp";
export type AuthType = "password" | "key" | "agent";

export interface SshParams {
  kind: "ssh";
  host: string;
  port: number;
  /** 选了登录用户时是登录用户的用户名 */
  user: string;
  /** 登录用户（Account），设置后用户名、认证方式、密码和私钥都来自登录用户 */
  accountId?: string;
  auth: AuthType;
  /** 私钥认证使用的密钥（密钥管理里的 SshKey） */
  keyId?: string;
  /** 跳板机：另一个 SSH 连接的 ID */
  jumpId?: string;
  /** 经设置里的代理连接，和跳板机只能选一个 */
  proxy?: boolean;
  /** 保活间隔（秒），0 表示不发送 */
  keepaliveSeconds: number;
  initDir?: string;
  /** 无痕模式：本次会话的命令不写入历史文件 */
  incognito?: boolean;
  /** SFTP 是否用 sudo 以 root 身份打开，不传时按设置里的 SFTP 设置 */
  sftpSudo?: SftpSudo;
  password?: string;
}

/** default 表示按设置里的 SFTP 设置。 */
export type SftpSudo = "default" | "off" | "on";

/** 远程桌面的分辨率：跟随标签大小，或固定为 width × height。 */
export type RdpResolution = "fit" | "fixed";

export interface RdpParams {
  kind: "rdp";
  host: string;
  port: number;
  /** 选了登录用户时是登录用户的用户名 */
  user: string;
  /** 登录用户（Account），设置后用户名和密码都来自登录用户 */
  accountId?: string;
  /** 经这个 SSH 连接转发到远程桌面 */
  jumpId?: string;
  /** 经设置里的代理连接，和跳板机只能选一个 */
  proxy?: boolean;
  resolution: RdpResolution;
  width: number;
  height: number;
  /** 和远程桌面共享文本剪贴板，也用于复制粘贴传文件 */
  clipboard: boolean;
  /** 共享给远程桌面的本机文件夹，在远程的“此电脑”里显示为一个驱动器 */
  shareDir?: string;
  password?: string;
}

export type ConnParams = SshParams | RdpParams;

export type Connection = {
  /** 新建时为空字符串 */
  id: string;
  name: string;
  group?: string;
  color?: string;
  note?: string;
  /** 生产环境：列表和标签显示红色，终端粘贴前确认 */
  production?: boolean;
  createdAt?: string;
} & ConnParams;

/** 后端返回的连接不含密码，只告诉前端是否已保存。 */
export type ConnView = Connection & { hasPassword: boolean };

/** 保存连接：密码留空表示不修改，clearPassword 为 true 时删除已保存的密码。 */
export type SaveConnReq = Connection & { clearPassword?: boolean };

export interface TestResult {
  elapsedMs: number;
  serverVersion?: string;
}

/** 导出或导入的数量；导入时密钥和用户只算新增的。隧道只在导出全部时带上。 */
export interface BackupCounts {
  connections: number;
  keys: number;
  accounts: number;
  tunnels: number;
}

export interface ExportResult extends BackupCounts {
  path: string;
}

export interface ImportResult extends BackupCounts {
  /** 文件里带有工具配置或系统设置（导出全部时才有），已经替换。 */
  settings: boolean;
}

// ---------- 密钥管理，见 src-tauri/src/service/keys.rs ----------

/** 私钥保存在程序里，这里只有公开信息。 */
export interface SshKey {
  id: string;
  name: string;
  /** 如 ssh-ed25519、ssh-rsa、ecdsa-sha2-nistp256 */
  algorithm: string;
  /** RSA 密钥的位数 */
  bits?: number;
  /** SHA256:xxxx */
  fingerprint: string;
  /** 私钥设置了密码 */
  encrypted: boolean;
  createdAt?: string;
}

/** name 为空时用私钥的注释或类型。 */
export interface KeyImportReq {
  name: string;
  content: string;
  passphrase: string;
}

// ---------- 登录用户，见 src-tauri/src/service/accounts.rs ----------

/** 登录用户能用于哪些连接；私钥认证只能用于 SSH。 */
export type AccountScope = "all" | "ssh" | "rdp";
export type AccountAuth = Exclude<AuthType, "agent">;

export interface Account {
  /** 新建时为空字符串 */
  id: string;
  /** 为空时用用户名 */
  name: string;
  user: string;
  auth: AccountAuth;
  /** 私钥认证使用的密钥（密钥管理里的 SshKey） */
  keyId?: string;
  scope: AccountScope;
  createdAt?: string;
}

/** 后端返回的登录用户不含密码，只告诉前端是否已保存。 */
export type AccountView = Account & { hasPassword: boolean };

/** 保存登录用户：密码留空表示不修改，clearPassword 为 true 时删除已保存的密码。 */
export type SaveAccountReq = Account & { password?: string; clearPassword?: boolean };

// ---------- SSH ----------

/** 首次连接某台服务器时请用户确认指纹。 */
export interface HostKeyPrompt {
  requestId: string;
  kind: ConnKind;
  /** 测试尚未保存的连接时为空。 */
  connId: string;
  connName: string;
  host: string;
  /** SSH 是密钥类型，远程桌面是证书的使用者。 */
  keyType: string;
  fingerprint: string;
  /** 远程桌面证书变化时，之前信任的指纹。 */
  previous?: string;
}

/** 终端会话结束：shell 退出或连接断开（用户主动关闭时不推送）。 */
export interface SessionClosed {
  exitCode?: number;
  exitSignal?: string;
  /** 连接异常断开的原因，shell 正常退出时没有。 */
  error?: I18nMsg;
}

export type SessionEvent =
  | { type: "output"; data: Uint8Array }
  /** 输出太多来不及显示，后端丢掉了这么多字节。 */
  | { type: "skipped"; bytes: number }
  | ({ type: "closed" } & SessionClosed);

// ---------- SFTP，见 src-tauri/src/service/sftp.rs ----------

export type FileKind = "dir" | "file" | "symlink" | "other";

export interface FileEntry {
  name: string;
  path: string;
  kind: FileKind;
  /** 符号链接指向的是目录。 */
  linkDir?: boolean;
  size: number;
  /** 修改时间，Unix 秒。 */
  mtime?: number;
  /** 如 drwxr-xr-x；服务器没给权限时为空。 */
  perm: string;
}

export interface Listing {
  /** 规范化后的绝对路径。 */
  path: string;
  /** 目录在前，再按名称排序。 */
  entries: FileEntry[];
}

/** 文本文件的预览内容。 */
export interface FilePreview {
  text: string;
  /** 文件大小。 */
  size: number;
  /** 文件太大，text 只是开头部分。 */
  truncated: boolean;
  /** 不是 UTF-8 编码，text 里有替换字符，不能修改后存回去。 */
  lossy: boolean;
  /** 文件开头有 UTF-8 BOM；text 里不带，保存时要加回去。 */
  bom: boolean;
  /** 修改时间，Unix 秒；保存时连同 size 一起交回，用来判断文件有没有被别人改过。 */
  mtime?: number;
}

/** 保存后文件的大小和修改时间，下次保存时用。 */
export interface FileSaved {
  size: number;
  mtime?: number;
}

/** 每次保存都带原文；后端据此核对版本并识别上次保存中断留下的内容。 */
export interface SaveRetry {
  /** 打开时或上次保存成功时的内容。 */
  base: string;
  /** 之后保存中断过的内容。 */
  tried: string[];
}

/** 目录的总大小，符号链接不计入。 */
export interface DirSize {
  bytes: number;
  /** 文件数；用 du 统计时没有。 */
  files?: number;
  /** 有子目录没有权限读取，实际可能更大。 */
  partial: boolean;
}

/** 自动统计出的一个子目录的大小。 */
export interface SizedDir {
  path: string;
  size: DirSize;
}

/** 自动统计的结束原因；unsupported 表示服务器不能用 du 统计。 */
export type AutoSizeEnd = "done" | "timedOut" | "cancelled" | "unsupported";

export interface SftpOpened {
  id: string;
  /** 用于编辑器重连时核对目标及登录身份。 */
  target: string;
  /** 初始目录。 */
  path: string;
  /** 是否用 sudo 以 root 身份打开。 */
  sudo: boolean;
}

export interface SftpOpenOptions {
  expectedTarget?: string;
  /** 是否用 sudo 以 root 身份打开；不传时按连接和设置里的 SFTP 设置。 */
  sudo?: boolean;
  /** 用户输入的 sudo 密码，只用于这一次打开。 */
  sudoPassword?: string;
}

/** 压缩和解压在服务器上执行，和传输一起显示在任务列表里，没有字节进度。 */
export type TransferDirection = "upload" | "download" | "compress" | "extract";

/** 压缩包格式，见 src-tauri/src/core/ssh/archive.rs。 */
export type ArchiveFormat = "tar" | "tarGz" | "tarBz2" | "tarXz" | "tarZst" | "zip" | "gz" | "bz2" | "xz" | "zst";

/** 服务器上能用的格式；缺少对应命令的不在里面，缺了哪些命令见 compressMissing、extractMissing。 */
export interface ArchiveTools {
  compress: ArchiveFormat[];
  extract: ArchiveFormat[];
  compressMissing: Partial<Record<ArchiveFormat, string[]>>;
  extractMissing: Partial<Record<ArchiveFormat, string[]>>;
  /** 服务器上的包管理器，如 apt-get；找不到时为 null。 */
  installer: string | null;
  /** 登录用户是 root，安装时不用 sudo。 */
  root: boolean;
}

export interface Transfer {
  id: string;
  direction: TransferDirection;
  name: string;
  src: string;
  dst: string;
}

/** 传输进度和面板断开通知；closed 一定是最后一条，用户主动关闭面板时不推送。 */
export type SftpEvent =
  | { type: "destination"; id: string; dst: string }
  | { type: "started"; id: string; total: number }
  | { type: "progress"; id: string; done: number; total: number }
  | { type: "done"; id: string }
  | { type: "failed"; id: string; error: I18nMsg }
  | { type: "cancelled"; id: string }
  | { type: "closed"; error: I18nMsg };

/** SFTP 文件日志，见 src-tauri/src/service/sftp_log.rs；failed 一定是最后一条。 */
export type FileLogEvent =
  | { type: "lines"; lines: LogLine[] }
  | { type: "reset"; reason: "truncated" | "replaced" | "recreated" }
  | { type: "skipped"; bytes: number }
  | { type: "missing" }
  | { type: "failed"; error: I18nMsg };

// ---------- 服务器监控，见 src-tauri/src/service/monitor.rs ----------

export interface ProcInfo {
  pid: number;
  name: string;
  /** 100 表示占满一个核；刚打开、还没有上一次采集时没有。 */
  cpu?: number;
  /** 常驻内存，字节。 */
  mem: number;
}

/** 容量都是字节，网络是每秒的字节数。 */
export interface ServerStats {
  /** 总的 CPU 使用率 0 ~ 100；第一次采集时没有。 */
  cpu?: number;
  cores: number;
  /** 1、5、15 分钟的平均负载。 */
  load: [number, number, number];
  memTotal: number;
  memUsed: number;
  swapTotal: number;
  swapUsed: number;
  /** 根分区。 */
  disk?: { total: number; used: number; avail: number };
  net?: { rx: number; tx: number };
  /** 开机时长，秒。 */
  uptime: number;
  /** 按 CPU 和按内存各自最高的几个进程。 */
  procs: ProcInfo[];
}

/** unsupported（不是 Linux）一定是最后一条；failed 后下个周期会再试。 */
export type MonitorEvent = ({ type: "stats" } & ServerStats) | { type: "unsupported" } | { type: "failed"; error: I18nMsg };

export type ProcSort = "cpu" | "mem";

/** 终端侧栏在右侧还是下方。 */
export type PanelPosition = "right" | "bottom";

/** 终端侧栏显示服务器状态、SFTP 还是容器。 */
export type PanelMode = "monitor" | "sftp" | "docker";

// ---------- Docker，见 src-tauri/src/service/docker.rs ----------

/** 检测结果：ok 时可以使用，sudo 表示要通过免密 sudo 使用；其余都不可用。 */
export type DockerStatus =
  | { state: "ok"; version: string; sudo: boolean }
  | { state: "missing" | "denied" | "stopped" | "failed" };

export interface DockerInfo {
  version: string;
  sudo: boolean;
}

/** 对容器执行的操作。 */
export type ContainerAction = "start" | "stop" | "restart";
/** 对整个 compose 项目执行的操作。 */
export type ComposeAction = "start" | "stop" | "restart" | "up" | "down";

export interface ContainerInfo {
  id: string;
  name: string;
  image: string;
  /** running、exited、paused、restarting、created、dead 等。 */
  state: string;
  /** docker 给出的状态说明，如 Up 3 hours。 */
  status: string;
  ports: string;
  /** docker 给出的创建时间原文。 */
  created: string;
  /** 100 表示占满一个核；没有读取占用或没在运行时没有。 */
  cpu?: number;
  /** 字节。 */
  mem?: number;
  /** 内存上限，字节；没有限制时是服务器的内存总量。 */
  memLimit?: number;
  /** docker compose 的项目名，compose 管理的容器不能更换镜像。 */
  compose?: string;
  /** docker compose 的服务名。 */
  composeService?: string;
  /** 执行 docker compose 时的工作目录。 */
  composeDir?: string;
  /** docker compose 用的配置文件。 */
  composeFiles?: string[];
  /** 用 --rm 创建，不能更换镜像。 */
  autoRemove?: boolean;
}

/** 服务器上的镜像；同一个镜像有多个名称时每个名称一项。 */
export interface ImageInfo {
  /** 完整的镜像 ID，如 sha256:...。 */
  id: string;
  /** 没有名称的镜像是 <none>。 */
  repository: string;
  tag: string;
  /** 字节。 */
  size?: number;
  /** docker 给出的创建时间原文。 */
  created: string;
  /** 用这个镜像创建的容器名，包括已停止的。 */
  containers: string[];
}

/** 拉取或推送镜像的进度和结果，见 src-tauri/src/service/docker.rs；done、failed、cancelled、disconnected 一定是最后一条。 */
export type TransferEvent =
  /** 已完成的层数和总层数。 */
  | { type: "progress"; done: number; total: number }
  /** 拉取时本机已有最新的镜像。 */
  | { type: "upToDate" }
  /** 取消时服务器拒绝停止命令，传输还在继续。 */
  | { type: "cancelRefused"; hint: I18nMsg }
  | { type: "done" }
  /** reason 是 docker 报错的最后几行。 */
  | { type: "failed"; reason: string[]; error?: I18nMsg }
  | { type: "cancelled" }
  | { type: "disconnected"; error: I18nMsg };

/** 容器原来的运行状态，暂停的按运行中处理。 */
export type RecreateState = "running" | "paused" | "stopped";

export interface RecreateNetwork {
  name: string;
  aliases: string[];
  /** 固定 IP，IPv4 或 IPv6。 */
  ip?: string | null;
}

/** 从原容器还原出的创建参数，见 src-tauri/src/core/docker_run.rs。 */
export interface RecreatePlan {
  id: string;
  revision: string;
  name: string;
  image: string;
  imageId: string;
  state: RecreateState;
  compose?: string;
  autoRemove: boolean;
  /** 每一项是一个选项和它的值，如 ["-p", "80:80"]。 */
  options: string[][];
  command: string[];
  networks: RecreateNetwork[];
  /** 无法还原、需要用户自己补上的设置。 */
  unsupported: I18nMsg[];
}

/** 镜像的可用版本，见 src-tauri/src/service/docker.rs。 */
export interface ImageTags {
  /** 服务器上已有的版本。 */
  local: string[];
  /** 镜像仓库里的全部版本；查询失败时为空。 */
  remote: string[];
  /** 查询镜像仓库失败的原因。 */
  error?: I18nMsg;
}

/** 交给后端的参数：结构化的数据，不是命令文本。id、imageId、state 是打开弹窗时读到的，后端用来确认期间没被改过。 */
export interface RecreateInput {
  container: string;
  revision: string;
  id: string;
  imageId: string;
  state: RecreateState;
  image: string;
  options: string[][];
  command: string[];
  networks: RecreateNetwork[];
}

/** edit 和 up 只在更换 compose 服务的镜像时出现。 */
export type RecreateStep = "pull" | "stop" | "create" | "network" | "start" | "check" | "cleanup" | "rollback" | "edit" | "up";

/** compose 项目里的一个服务，见 src-tauri/src/service/docker.rs。 */
export interface ComposeService {
  service: string;
  /** 写着 image 的配置文件和行号（从 1 开始）；找不到时 file 为空。 */
  file?: string;
  line: number;
  image?: string;
  /** image 那一行里镜像名前后的内容。 */
  prefix: string;
  suffix: string;
  /** 容器正在用的镜像。 */
  running: string;
  containers: { id: string; name: string; state: string }[];
  /** running：有容器在运行，更换后启动并检查；stopped：只重建不启动。 */
  state: RecreateState;
  /** 重建时要用 --scale 保持的容器数；不需要时没有。 */
  scale?: number;
  /** 这个服务不能更换的原因。 */
  blocked?: I18nMsg;
}

/** 更换 compose 项目里服务镜像的确认信息。 */
export interface ComposePlan {
  project: string;
  revision: string;
  dir: string;
  files: string[];
  /** compose 命令的开头，不含 sudo 和 up 的参数。 */
  command: string[];
  services: ComposeService[];
  /** 配置文件里用到的变量没有设置时的提醒，不影响更换。 */
  warning?: I18nMsg;
  /** 整个项目都不能更换的原因。 */
  blocked?: I18nMsg;
}

/** file 和 from 是打开弹窗时看到的配置文件和镜像，后端重新读取后比对。 */
export interface ComposeChange {
  service: string;
  file: string;
  from: string;
  image: string;
}

export interface ComposeInput {
  /** 项目的任意一个容器。 */
  container: string;
  revision: string;
  changes: ComposeChange[];
}

/** 检查运行状态失败时新容器的状态。 */
export interface RecreateCheckState {
  running: boolean;
  restarting: boolean;
  exitCode?: number;
  restarts: number;
}

/** none：失败在停止旧容器之前，原来的容器没有变化；unknown：脚本中途结束，不知道现在的状态。 */
export type RecreateRollback = "none" | "restored" | "filesRestored" | "unrestored" | "unknown";

/** done、failed、cancelled、disconnected 一定是最后一条。 */
export type RecreateEvent =
  | { type: "step"; step: RecreateStep }
  /** 拉取的层数，或接入网络的个数；total 为 0 表示只知道在进行中。 */
  | { type: "progress"; done: number; total: number }
  | { type: "upToDate" }
  /** leftover 是没能删除的旧容器的备份名。 */
  | { type: "done"; leftover?: string }
  | {
      type: "failed";
      step: RecreateStep;
      reason: string[];
      issues?: I18nMsg[];
      state?: RecreateCheckState;
      logs?: string[];
      rollback: RecreateRollback;
      backup: string;
    }
  | { type: "cancelled" }
  /** changed 为 true 时已经开始停止旧容器，服务器上会继续完成或回滚。 */
  | { type: "disconnected"; changed: boolean };

export interface LogLine {
  text: string;
  /** 来自标准错误。 */
  err?: boolean;
}

/** end 和 failed 一定是最后一条。 */
export type DockerLogEvent =
  | { type: "lines"; lines: LogLine[] }
  | { type: "end"; code?: number }
  | { type: "failed"; error: I18nMsg };

// ---------- 远程桌面，见 src-tauri/src/service/rdp.rs ----------

/** 会话的 JSON 通知；closed 一定是最后一条，用户主动关闭时不推送。 */
/** 远程剪贴板里可以下载的文件，items 为 0 表示没有。 */
export interface RdpRemoteFiles {
  items: number;
  /** 第一项的名字 */
  name: string;
  bytes: number;
}

/** 复制粘贴传文件的进度，见 src-tauri/src/core/rdp/transfer.rs。 */
export interface RdpTransfer {
  id: number;
  direction: "upload" | "download";
  /** 第一项的名字 */
  name: string;
  /** 选中的项数，文件夹算一项 */
  items: number;
  done: number;
  total: number;
  /** waiting：上传的文件已放到远程剪贴板，等远程粘贴 */
  state: "waiting" | "running" | "done" | "failed" | "cancelled";
  error?: I18nMsg;
  /** 下载到的本机文件夹 */
  dir?: string;
}

export type RdpNotice =
  | { type: "clipboard"; text: string }
  | { type: "share"; name?: string; error?: I18nMsg }
  | ({ type: "remoteFiles" } & RdpRemoteFiles)
  | ({ type: "transfer" } & RdpTransfer)
  | { type: "closed"; error?: I18nMsg };

/** 输入事件，坐标是远程桌面的像素坐标，见 src-tauri/src/core/rdp/input.rs。 */
export type RdpInput =
  | { t: "key"; code: string; down: boolean }
  | { t: "text"; text: string }
  | { t: "move"; x: number; y: number }
  | { t: "button"; button: number; down: boolean }
  | { t: "wheel"; vertical: boolean; units: number };

// ---------- 隧道，见 src-tauri/src/model/tunnel.rs ----------

export type TunnelType = "local" | "remote" | "dynamic";
export type TunnelState = "stopped" | "connecting" | "connected" | "reconnecting" | "failed";

export interface Tunnel {
  /** 新建时为空字符串 */
  id: string;
  /** 为空时用“连接名:端口” */
  name: string;
  type: TunnelType;
  /** 经由的 SSH 连接 */
  connId: string;
  listenHost: string;
  listenPort: number;
  targetHost?: string;
  targetPort?: number;
  enableHttp?: boolean;
  proxyUser?: string;
  proxyPass?: string;
  autoStart: boolean;
  autoReconnect: boolean;
  keepaliveSeconds?: number;
  idleTimeoutSeconds?: number;
  maxConns?: number;
  createdAt?: string;
  updatedAt?: string;
}

export interface TunnelStatus {
  tunnelId: string;
  state: TunnelState;
  error?: I18nMsg;
  since: string;
  attempt: number;
  listenAddr: string;
}

/** 后端返回的隧道不含代理密码，只告诉前端是否已保存。 */
export interface TunnelView extends Tunnel {
  hasProxyPass: boolean;
  status: TunnelStatus;
  bytesUp: number;
  bytesDown: number;
  activeConns: number;
}

/** 代理密码留空表示不修改，clearProxyPass 为 true 时删除。 */
export interface SaveTunnelReq extends Tunnel {
  clearProxyPass?: boolean;
}

export interface TunnelTraffic {
  up: number;
  down: number;
  /** 本次运行以来的上传、下载。 */
  totalUp: number;
  totalDown: number;
  active: number;
}

/** 每秒推送一次，速率单位为字节/秒。 */
export interface Traffic {
  time?: string;
  up: number;
  down: number;
  /** 运行中隧道本次运行以来的上传、下载之和。 */
  totalUp: number;
  totalDown: number;
  active: number;
  tunnels: Record<string, TunnelTraffic>;
}

export interface TrafficPoint {
  /** 毫秒时间戳 */
  t: number;
  up: number;
  down: number;
}

export interface ByteCount {
  up: number;
  down: number;
}

export interface TunnelUsage {
  total: ByteCount;
  /** 键为本地日期 YYYY-MM-DD，没有流量的日期不出现。 */
  days: Record<string, ByteCount>;
}

/** 各隧道的累计流量和最近若干天的每日流量。 */
export interface UsageView {
  today: string;
  tunnels: Record<string, TunnelUsage>;
}

/** 测速进度，依次测延迟、上传、下载；rate 单位为字节/秒，done 为 true 时是最终结果。failed 一定是最后一条。 */
export type SpeedEvent =
  | { type: "latency"; ms: number }
  | { type: "upload" | "download"; rate: number; done: boolean }
  | { type: "failed"; error: I18nMsg };

/** 隧道上的一条活动连接。 */
export interface ActiveConn {
  id: string;
  tunnelId: string;
  tunnelName: string;
  /** 在隧道内的编号，断开时使用。 */
  connId: number;
  proto: string;
  client: string;
  target: string;
  start: string;
  bytesUp: number;
  bytesDown: number;
}

export type LogLevel = "debug" | "info" | "warn" | "error";

export interface LogEntry {
  seq: number;
  time: string;
  level: LogLevel;
  message: string;
  fields: string;
  /** 隧道的日志带有隧道名。 */
  tunnel?: string;
}

// ---------- 工作区 ----------

export type TabKind = "term" | "rdp";

export interface WorkspaceTab {
  connId: string;
  /** sftp 是旧版本单独打开的 SFTP 标签，恢复时丢掉。 */
  kind: TabKind | "sftp";
}

/** 上次打开的标签和最近打开的连接，见 src-tauri/src/service/workspace.rs。 */
export interface Workspace {
  tabs: WorkspaceTab[];
  /** 当前标签在 tabs 中的位置。 */
  active: number | null;
  /** 最近打开的连接 ID，最近的在前。 */
  recent: string[];
}
