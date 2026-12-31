import { Channel, invoke, isTauri } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { tm } from "./i18n";
import type {
  AccountView,
  ActiveConn,
  ArchiveFormat,
  ArchiveTools,
  AutoSizeEnd,
  ConnView,
  ComposeAction,
  ContainerAction,
  ContainerInfo,
  DirSize,
  DockerLogEvent,
  DockerStatus,
  ExportResult,
  FileLogEvent,
  FilePreview,
  FileSaved,
  FontFamily,
  ComposeInput,
  ComposePlan,
  HostKeyPrompt,
  I18nMsg,
  ImageInfo,
  ImageTags,
  ImportResult,
  KeyImportReq,
  LogEntry,
  MonitorEvent,
  ProxyInput,
  RdpInput,
  RdpNotice,
  RdpTransfer,
  RecreateEvent,
  RecreateInput,
  RecreatePlan,
  SaveAccountReq,
  SaveConnReq,
  SaveTunnelReq,
  SpeedEvent,
  Listing,
  SessionClosed,
  SessionEvent,
  Settings,
  SettingsInput,
  SaveRetry,
  SftpEvent,
  SftpOpened,
  SftpOpenOptions,
  SizedDir,
  SshKey,
  TestResult,
  Traffic,
  TrafficPoint,
  Transfer,
  TransferEvent,
  TunnelStatus,
  TunnelView,
  UpdateInfo,
  UpdateRoute,
  UsageView,
  Workspace,
  WorkspaceTab,
} from "./types";

/** 后端命令失败时返回 { code, i18n, params }，见 src-tauri/src/error.rs。 */
export interface ApiError extends I18nMsg {
  code: number;
}

/** 前端要区别处理的错误码，与 src-tauri/src/error.rs 一致。 */
export const ErrorCode = {
  importWrongPassword: 100010,
  sftpSudoPasswordRequired: 400004,
  sftpSudoWrongPassword: 400005,
  sftpSaveInterrupted: 400007,
} as const;

export const errorCode = (e: unknown) => (e && typeof e === "object" && "code" in e ? (e as ApiError).code : undefined);

/** 连接选了经代理、但设置里没有启用代理时的错误，返回设置了代理的那个连接（可能是跳板机），用于提供“改为直接连接”。 */
export interface DirectFix {
  id: string;
  name: string;
}

export function directFix(e: unknown): DirectFix | undefined {
  if (!e || typeof e !== "object" || (e as I18nMsg).i18n !== "err.conn.proxyNotConfigured") return undefined;
  const { id, name } = (e as I18nMsg).params ?? {};
  return typeof id === "string" && typeof name === "string" ? { id, name } : undefined;
}

export function errorMessage(e: unknown): string {
  if (typeof e === "string") return e;
  if (e && typeof e === "object" && "i18n" in e) return tm(e as ApiError);
  if (e instanceof Error) return e.message;
  return String(e);
}

export const settingsApi = {
  get: () => invoke<Settings>("settings_get"),
  save: (input: Partial<SettingsInput>) => invoke<Settings>("settings_save", { input }),
  setAutoLaunch: (enable: boolean) => invoke<Settings>("settings_set_autolaunch", { enable }),
  saveProxy: (input: ProxyInput) => invoke<Settings>("proxy_save", { input }),
  /** 经代理连接 github.com:443，返回耗时（毫秒）。密码留空时用已保存的。 */
  testProxy: (input: ProxyInput) => invoke<number>("proxy_test", { input }),
  /** 本机安装的字体，按族名排序。 */
  fonts: () => invoke<FontFamily[]>("font_list"),
  /** 用系统浏览器打开 http / https 链接。 */
  openUrl: (url: string) => invoke<void>("open_url", { url }),
};

export const connApi = {
  list: () => invoke<ConnView[]>("conn_list"),
  get: (id: string) => invoke<ConnView>("conn_get", { id }),
  save: (req: SaveConnReq) => invoke<ConnView>("conn_save", { req }),
  duplicate: (id: string) => invoke<ConnView>("conn_duplicate", { id }),
  /** 改为直接连接（不再经代理），其他设置不变。 */
  useDirect: (id: string) => invoke<void>("conn_use_direct", { id }),
  remove: (id: string) => invoke<void>("conn_delete", { id }),
  reorder: (ids: string[]) => invoke<void>("conn_reorder", { ids }),
  /** 移到另一个分组（空字符串表示未分组），同时按 ids 调整顺序。 */
  move: (id: string, group: string, ids: string[]) => invoke<void>("conn_move", { id, group, ids }),
  /** 用编辑器里尚未保存的内容测试连接。 */
  test: (req: SaveConnReq) => invoke<TestResult>("conn_test", { req }),
  /** 弹出保存对话框导出到一个文件，私钥和密码用 password 加密。ids 为空时导出全部连接、密钥、用户、隧道、
   *  工具配置和系统设置；指定连接时只导出这些连接和它们用到的跳板机、密钥、用户。取消时返回 null。 */
  exportTo: (ids: string[], password: string) => invoke<ExportResult | null>("conn_export", { ids, password }),
  /** 弹出文件选择框，检查是本应用导出的文件后返回路径；取消时返回 null。 */
  pickImport: () => invoke<string | null>("conn_import_pick"),
  /** 部分导入后传回 resume，防止误把已替换的文件当成原备份继续导入。 */
  importFrom: (path: string, password: string, resume?: string) => invoke<ImportResult>("conn_import", { path, password, resume }),
  /** 选择 FinalShell 数据目录并导入。取消时返回 null。 */
  importFinalShellDir: () => invoke<number | null>("conn_import_dir"),
  /** 选择 MobaXterm 会话文件并导入。取消时返回 null。 */
  importMobaXterm: () => invoke<number | null>("conn_import_moba"),
  /** 选择 OpenSSH 配置文件并导入。取消时返回 null。 */
  importSshConfig: () => invoke<number | null>("conn_import_ssh_config"),
  /** 选择 Xshell 会话目录并导入。取消时返回 null。 */
  importXshell: () => invoke<number | null>("conn_import_xshell"),
  /** 选择 SecureCRT 的 Sessions 目录并导入。取消时返回 null。 */
  importSecureCrt: () => invoke<number | null>("conn_import_securecrt"),
  /** 导入 PuTTY / KiTTY 会话：file 为 false 时读本机注册表，否则选择 .reg 文件。取消时返回 null。 */
  importPutty: (file: boolean) => invoke<number | null>("conn_import_putty", { file }),
  /** 导入 WinSCP 站点：file 为 false 时读本机保存的站点，否则选择 WinSCP.ini 或 .reg 文件。取消时返回 null。 */
  importWinScp: (file: boolean) => invoke<number | null>("conn_import_winscp", { file }),
  /** 选择 mRemoteNG 的 confCons.xml 并导入。取消时返回 null。 */
  importMremoteng: () => invoke<number | null>("conn_import_mremoteng"),
  /** 选择 Tabby 的 config.yaml 并导入。取消时返回 null。 */
  importTabby: () => invoke<number | null>("conn_import_tabby"),
  /** 选择 WindTerm 的 user.sessions 并导入。取消时返回 null。 */
  importWindTerm: () => invoke<number | null>("conn_import_windterm"),
  /** 选择 electerm 导出的书签文件并导入。取消时返回 null。 */
  importElecterm: () => invoke<number | null>("conn_import_electerm"),
};

/** 密钥管理，见 src-tauri/src/service/keys.rs。 */
export const keyApi = {
  list: () => invoke<SshKey[]>("key_list"),
  /** 已经导入过同一个私钥时报错。 */
  import: (req: KeyImportReq) => invoke<SshKey>("key_import", { req }),
  rename: (id: string, name: string) => invoke<SshKey>("key_rename", { id, name }),
  /** 还有连接在用时报错。 */
  remove: (id: string) => invoke<void>("key_delete", { id }),
  /** 选择私钥文件并读出内容；取消时返回 null。 */
  readFile: () => invoke<{ name: string; content: string } | null>("key_read_file"),
};

/** 登录用户，见 src-tauri/src/service/accounts.rs。 */
export const accountApi = {
  list: () => invoke<AccountView[]>("account_list"),
  /** 正在使用它的连接用不了修改后的用户时报错。 */
  save: (req: SaveAccountReq) => invoke<AccountView>("account_save", { req }),
  /** 还有连接在用时报错。 */
  remove: (id: string) => invoke<void>("account_delete", { id }),
};

export const hostKeyApi = {
  pending: () => invoke<HostKeyPrompt[]>("hostkey_pending"),
  answer: (requestId: string, accept: boolean) => invoke<void>("hostkey_answer", { requestId, accept }),
};

/** 终端会话，见 src-tauri/src/service/session.rs。 */
export const sessionApi = {
  /**
   * 连接成功后返回会话 ID。输出和结束通知从 onEvent 推出，结束通知一定是最后一条。
   * 输出处理完后要调用 ack，否则后端发出约 1MB 未确认的输出后会暂停。
   */
  open: (connId: string, cols: number, rows: number, onEvent: (e: SessionEvent) => void) => {
    const ch = new Channel<ArrayBuffer | number[] | SessionClosed | { skipped: number }>();
    ch.onmessage = (m) => {
      if (m instanceof ArrayBuffer) onEvent({ type: "output", data: new Uint8Array(m) });
      else if (Array.isArray(m)) onEvent({ type: "output", data: Uint8Array.from(m) });
      else if ("skipped" in m) onEvent({ type: "skipped", bytes: m.skipped });
      else onEvent({ type: "closed", ...m });
    };
    return invoke<string>("session_open", { connId, cols, rows, onEvent: ch });
  },
  /** 键盘输入传字符串；xterm onBinary 的内容传字节。 */
  write: (id: string, data: string | Uint8Array) =>
    invoke<void>("session_write", { id, data: typeof data === "string" ? data : Array.from(data) }),
  resize: (id: string, cols: number, rows: number) => invoke<void>("session_resize", { id, cols, rows }),
  ack: (id: string, bytes: number) => invoke<void>("session_ack", { id, bytes }),
  /** SSH 连接的往返延迟，毫秒；超时或连接已断开时为 null。 */
  ping: (id: string) => invoke<number | null>("session_ping", { id }),
  close: (id: string) => invoke<void>("session_close", { id }),
  /** 页面加载时调用，关掉上一次页面留下的会话和 SFTP 面板。 */
  closeAll: () => invoke<void>("session_close_all"),
};

/** SFTP 面板，见 src-tauri/src/service/sftp.rs。和同一连接的终端标签共用 SSH 连接。 */
export const sftpApi = {
  open: (connId: string, opts: SftpOpenOptions, onEvent: (e: SftpEvent) => void) => {
    const ch = new Channel<SftpEvent>();
    ch.onmessage = onEvent;
    return invoke<SftpOpened>("sftp_open", { connId, opts, onEvent: ch });
  },
  list: (id: string, path: string) => invoke<Listing>("sftp_list", { id, path }),
  mkdir: (id: string, path: string) => invoke<void>("sftp_mkdir", { id, path }),
  rename: (id: string, from: string, to: string) => invoke<void>("sftp_rename", { id, from, to }),
  /** 目录连同其中的内容一起删除。 */
  remove: (id: string, paths: string[]) => invoke<void>("sftp_remove", { id, paths }),
  /** 读取文本文件的开头部分，二进制文件报错。 */
  preview: (id: string, path: string) => invoke<FilePreview>("sftp_preview", { id, path }),
  /** 每次保存都核对预览原文、大小和修改时间；中断后再带上尝试过的内容。 */
  save: (id: string, path: string, text: string, size: number, mtime: number | undefined, retry: SaveRetry) =>
    invoke<FileSaved>("sftp_save", { id, path, text, size, mtime: mtime ?? null, retry }),
  /** 递归计算目录大小；被 cancelDirSize 取消时返回 null。 */
  dirSize: (id: string, path: string) => invoke<DirSize | null>("sftp_dir_size", { id, path }),
  /** 取消这个面板上正在进行的目录大小计算，包括自动统计。 */
  cancelDirSize: (id: string) => invoke<void>("sftp_cancel_dir_size", { id }),
  /** 服务器能否用 du 自动统计子目录大小；每个面板只检查一次。 */
  duSupported: (id: string) => invoke<boolean>("sftp_du_supported", { id }),
  /** 用 du 统计 path 下各子目录的大小，每统计完一个从 onSize 推出；被 cancelDirSize 取消时返回 cancelled。 */
  autoSizes: (id: string, path: string, onSize: (d: SizedDir) => void) => {
    const ch = new Channel<SizedDir>();
    ch.onmessage = onSize;
    return invoke<AutoSizeEnd>("sftp_auto_sizes", { id, path, onSize: ch });
  },
  /** 只有 overwrite 列出的本批次来源下标已确认可以覆盖。 */
  upload: (id: string, localPaths: string[], remoteDir: string, overwrite: number[] = []) =>
    invoke<Transfer[]>("sftp_upload", { id, localPaths, remoteDir, overwrite }),
  /** 单文件重名时原生对话框询问是否替换，取消返回空数组；其余下载自动避开同名项。 */
  download: (id: string, remotePaths: string[], localDir: string) =>
    invoke<Transfer[]>("sftp_download", { id, remotePaths, localDir }),
  /** 服务器上能用哪些格式压缩和解压；refresh 为 true 时重新检查，不用这个面板上次的结果。 */
  archiveTools: (id: string, refresh = false) => invoke<ArchiveTools>("sftp_archive_tools", { id, refresh }),
  /** 在服务器上把同一目录下的 paths 压缩成 dest 下的 name 加扩展名；任务事件从 open 的 onEvent 推出。 */
  compress: (id: string, paths: string[], dest: string, name: string, format: ArchiveFormat) =>
    invoke<Transfer>("sftp_compress", { id, paths, dest, name, format }),
  /** 在服务器上把压缩包解压到 dest，同名文件覆盖；任务事件从 open 的 onEvent 推出。 */
  extract: (id: string, path: string, dest: string) => invoke<Transfer>("sftp_extract", { id, path, dest }),
  cancel: (id: string, taskId: string) => invoke<void>("sftp_cancel", { id, taskId }),
  /** 显示文件最近 tail 行并跟随新增的内容，返回日志 ID；面板关闭时推送 failed 后停止。 */
  logOpen: (id: string, path: string, tail: number, onEvent: (e: FileLogEvent) => void) => {
    const ch = new Channel<FileLogEvent>();
    ch.onmessage = onEvent;
    return invoke<string>("sftp_log_open", { id, path, tail, onEvent: ch });
  },
  logClose: (logId: string) => invoke<void>("sftp_log_close", { logId }),
  close: (id: string) => invoke<void>("sftp_close", { id }),
  /** 取消时返回空数组。 */
  pickUploadFiles: () => invoke<string[]>("pick_upload_files"),
  /** 取消时返回空字符串。 */
  pickDownloadDir: (defaultDir?: string) => invoke<string>("pick_download_dir", { defaultDir }),
};

/** 服务器监控，见 src-tauri/src/service/monitor.rs。只用终端已建立的 SSH 连接，不会新建连接。 */
export const monitorApi = {
  open: (connId: string, onEvent: (e: MonitorEvent) => void) => {
    const ch = new Channel<MonitorEvent>();
    ch.onmessage = onEvent;
    return invoke<string>("monitor_open", { connId, onEvent: ch });
  },
  close: (id: string) => invoke<void>("monitor_close", { id }),
};

/** Docker 容器，见 src-tauri/src/service/docker.rs。只用终端已建立的 SSH 连接；sudo 取检测结果。 */
export const dockerApi = {
  detect: (connId: string) => invoke<DockerStatus>("docker_detect", { connId }),
  list: (connId: string, sudo: boolean, stats: boolean) => invoke<ContainerInfo[]>("docker_list", { connId, sudo, stats }),
  images: (connId: string, sudo: boolean) => invoke<ImageInfo[]>("docker_images", { connId, sudo }),
  /** 启动、停止或重启容器。 */
  action: (connId: string, container: string, sudo: boolean, action: ContainerAction) =>
    invoke<void>("docker_action", { connId, container, sudo, action }),
  /** 对 compose 项目执行启动、停止、重启、up 或 down；container 是项目里的任意一个容器。 */
  composeAction: (connId: string, container: string, sudo: boolean, action: ComposeAction) =>
    invoke<void>("docker_compose_action", { connId, container, sudo, action }),
  /** 在后台拉取镜像，返回任务 ID；进度和结果推到 onEvent。 */
  pull: (connId: string, image: string, sudo: boolean, onEvent: (e: TransferEvent) => void) => {
    const ch = new Channel<TransferEvent>();
    ch.onmessage = onEvent;
    return invoke<string>("docker_pull", { connId, image, sudo, onEvent: ch });
  },
  /** 在后台把 source 推送为 target，两者不同时先打上新名称；返回任务 ID，进度和结果推到 onEvent。 */
  push: (connId: string, source: string, sourceId: string, target: string, sudo: boolean, onEvent: (e: TransferEvent) => void) => {
    const ch = new Channel<TransferEvent>();
    ch.onmessage = onEvent;
    return invoke<string>("docker_push", { connId, source, sourceId, target, sudo, onEvent: ch });
  },
  /** 服务器上用 docker login 登录过的仓库地址，Docker Hub 写作 docker.io。 */
  registryLogins: (connId: string, sudo: boolean) => invoke<string[]>("docker_registry_logins", { connId, sudo }),
  /** 取消拉取或推送，返回任务是否还在进行。 */
  transferCancel: (id: string) => invoke<boolean>("docker_transfer_cancel", { id }),
  /** 显示最近 tail 行并跟随新输出，返回日志会话 ID。 */
  logsOpen: (connId: string, container: string, tail: number, sudo: boolean, onEvent: (e: DockerLogEvent) => void) => {
    const ch = new Channel<DockerLogEvent>();
    ch.onmessage = onEvent;
    return invoke<string>("docker_logs_open", { connId, container, tail, sudo, onEvent: ch });
  },
  logsClose: (id: string) => invoke<void>("docker_logs_close", { id }),
  /** 读取容器配置，还原出更换镜像用的创建参数。 */
  recreatePlan: (connId: string, container: string, sudo: boolean) =>
    invoke<RecreatePlan>("docker_recreate_plan", { connId, container, sudo }),
  /** 在后台更换镜像，返回任务 ID；步骤、进度和结果推到 onEvent。 */
  recreateRun: (connId: string, sudo: boolean, input: RecreateInput, onEvent: (e: RecreateEvent) => void) => {
    const ch = new Channel<RecreateEvent>();
    ch.onmessage = onEvent;
    return invoke<string>("docker_recreate_run", { connId, sudo, input, onEvent: ch });
  },
  /** 读取 compose 项目的配置文件，找到各服务的 image 那一行；container 是项目的任意一个容器。 */
  composePlan: (connId: string, container: string, sudo: boolean) => invoke<ComposePlan>("docker_compose_plan", { connId, container, sudo }),
  /** 在后台修改 compose 配置文件里各服务的镜像并重建这些服务，返回任务 ID；步骤、进度和结果推到 onEvent。 */
  composeRun: (connId: string, sudo: boolean, input: ComposeInput, onEvent: (e: RecreateEvent) => void) => {
    const ch = new Channel<RecreateEvent>();
    ch.onmessage = onEvent;
    return invoke<string>("docker_compose_run", { connId, sudo, input, onEvent: ch });
  },
  /** 只在拉取新镜像时有效，返回是否已取消。 */
  recreateCancel: (id: string) => invoke<boolean>("docker_recreate_cancel", { id }),
  /** 镜像的可用版本：服务器上已有的和镜像仓库里的；image 是不带版本号的镜像路径。 */
  imageTags: (connId: string, image: string, sudo: boolean) => invoke<ImageTags>("docker_image_tags", { connId, image, sudo }),
  /** 镜像仓库里 image 的版本号现在指向的镜像和 imageId 不同，即这个版本有更新。 */
  imageUpdate: (connId: string, image: string, imageId: string, sudo: boolean) =>
    invoke<boolean>("docker_image_update", { connId, image, imageId, sudo }),
};

/** 远程桌面，见 src-tauri/src/service/rdp.rs。 */
export const rdpApi = {
  /**
   * 连接成功后返回会话 ID。鼠标指针是二进制消息（格式见 src-tauri/src/core/rdp/session.rs），
   * 其余是 JSON 通知。画面用 frame 逐条取。
   */
  open: (
    connId: string,
    width: number,
    height: number,
    scale: number,
    onData: (d: Uint8Array<ArrayBuffer>) => void,
    onNotice: (n: RdpNotice) => void,
  ) => {
    const ch = new Channel<ArrayBuffer | number[] | RdpNotice>();
    ch.onmessage = (m) => {
      if (m instanceof ArrayBuffer) onData(new Uint8Array(m));
      else if (Array.isArray(m)) onData(Uint8Array.from(m));
      else onNotice(m);
    };
    return invoke<string>("rdp_open", { connId, width, height, scale, onEvent: ch });
  },
  input: (id: string, events: RdpInput[]) => invoke<void>("rdp_input", { id, events }),
  ctrlAltDel: (id: string) => invoke<void>("rdp_ctrl_alt_del", { id }),
  /** 松开所有按下的键和鼠标按钮，窗口失去焦点时调用。 */
  releaseAll: (id: string) => invoke<void>("rdp_release_all", { id }),
  /** 分辨率跟随窗口时请求新的分辨率，服务器不支持时不变。 */
  resize: (id: string, width: number, height: number, scale: number) => invoke<void>("rdp_resize", { id, width, height, scale }),
  /** 本机剪贴板的文本，远程粘贴时使用。 */
  clipboard: (id: string, text: string) => invoke<void>("rdp_clipboard", { id, text }),
  /** 等下一条画面（格式见 src-tauri/src/core/rdp/session.rs）；会话结束时返回 null。画完一条再取下一条。 */
  frame: async (id: string) => {
    const m = await invoke<ArrayBuffer | number[]>("rdp_frame", { id });
    const d = m instanceof ArrayBuffer ? new Uint8Array(m) : Uint8Array.from(m);
    return d.byteLength ? d : null;
  },
  close: (id: string) => invoke<void>("rdp_close", { id }),
  /** 把本机文件和文件夹放到远程剪贴板，在远程粘贴时开始传；进度通过 open 的通知推送。 */
  upload: (id: string, paths: string[]) => invoke<{ transfer: RdpTransfer; skipped: number }>("rdp_upload", { id, paths }),
  /** 把远程复制的文件下载到本机文件夹，同名文件会被覆盖。 */
  download: (id: string, dir: string) => invoke<RdpTransfer>("rdp_download", { id, dir }),
  cancelTransfer: (id: string, transfer: number) => invoke<void>("rdp_cancel_transfer", { id, transfer }),
  /** 设置连接的共享文件夹，空字符串表示不共享；重新连接后生效。 */
  setShareDir: (connId: string, dir: string) => invoke<void>("rdp_set_share_dir", { connId, dir }),
  /** 取消时返回空字符串。 */
  pickShareDir: (defaultDir?: string) => invoke<string>("rdp_pick_share_dir", { defaultDir }),
  /** 取消时返回空字符串。 */
  pickUploadDir: () => invoke<string>("rdp_pick_upload_dir"),
  openDir: (dir: string) => invoke<void>("rdp_open_dir", { dir }),
};

/** SSH 隧道，见 src-tauri/src/service/tunnel.rs。隧道单独建立 SSH 连接，不和终端共用。 */
export const tunnelApi = {
  list: () => invoke<TunnelView[]>("tunnel_list"),
  get: (id: string) => invoke<TunnelView>("tunnel_get", { id }),
  /** 运行中的隧道保存后自动重启。 */
  save: (req: SaveTunnelReq) => invoke<TunnelView>("tunnel_save", { req }),
  duplicate: (id: string) => invoke<TunnelView>("tunnel_duplicate", { id }),
  remove: (id: string) => invoke<void>("tunnel_delete", { id }),
  reorder: (ids: string[]) => invoke<void>("tunnel_reorder", { ids }),
  start: (id: string) => invoke<void>("tunnel_start", { id }),
  stop: (id: string) => invoke<void>("tunnel_stop", { id }),
  /** 返回启动失败的隧道名和原因。 */
  startAll: () => invoke<Record<string, I18nMsg>>("tunnel_start_all"),
  stopAll: () => invoke<void>("tunnel_stop_all"),
  /** 测量本机到 SSH 服务器的延迟和速度，返回测速 ID；进度和结果推到 onEvent。隧道没有连上时报错。 */
  speedStart: (id: string, onEvent: (e: SpeedEvent) => void) => {
    const ch = new Channel<SpeedEvent>();
    ch.onmessage = onEvent;
    return invoke<string>("tunnel_speed_start", { id, onEvent: ch });
  },
  speedCancel: (testId: string) => invoke<void>("tunnel_speed_cancel", { testId }),
  conns: () => invoke<ActiveConn[]>("tunnel_conn_list"),
  closeConn: (tunnelId: string, connId: number) => invoke<void>("tunnel_conn_close", { tunnelId, connId }),
  /** 返回断开的连接数。 */
  closeAllConns: () => invoke<number>("tunnel_conn_close_all"),
  traffic: () => invoke<Traffic>("tunnel_traffic_current"),
  /** 最近 90 秒的总速率。 */
  trafficHistory: () => invoke<TrafficPoint[]>("tunnel_traffic_history"),
  /** 累计流量和最近 days 天（含今天）的每日流量。 */
  usage: (days: number) => invoke<UsageView>("tunnel_traffic_usage", { days }),
};

/** 程序日志（最近 2000 条），见 src-tauri/src/logging.rs。 */
export const logApi = {
  list: () => invoke<LogEntry[]>("log_list"),
  clear: () => invoke<void>("log_clear"),
  openDir: () => invoke<void>("open_log_dir"),
};

export type CloseAction = "close" | "minimize" | "quit";

export const workspaceApi = {
  get: () => invoke<Workspace>("workspace_get"),
  takeOpens: () => invoke<string[]>("workspace_take_open_requests"),
  closeReady: () => invoke<void>("workspace_close_ready"),
  show: () => invoke<void>("workspace_show"),
  finishClose: (action: CloseAction) => invoke<void>("workspace_finish_close", { action }),
  saveTabs: (tabs: WorkspaceTab[], active: number | null) => invoke<void>("workspace_save_tabs", { tabs, active }),
  /** 记一次打开连接，用于快速连接里的最近排序。 */
  touch: (connId: string) => invoke<void>("workspace_touch", { connId }),
};

export const updateApi = {
  status: () => invoke<UpdateInfo>("update_status"),
  check: (route: UpdateRoute = {}) => invoke<UpdateInfo>("update_check", { via: route.via ?? null, proxy: !!route.proxy }),
  /** 托盘是否请求打开更新窗口，取出后清除。 */
  takeOpenRequest: () => invoke<boolean>("update_take_open_request"),
  /** 下载并安装，成功后程序会重启，不会正常返回。 */
  install: (route: UpdateRoute = {}) => invoke<void>("update_install", { via: route.via ?? null, proxy: !!route.proxy }),
  openReleasePage: () => invoke<void>("open_release_page"),
};

/** 后端推送的事件，见 src-tauri/src/events.rs。 */
export const events = {
  onConnChanged: (fn: () => void) => sub<null>("conn:changed", () => fn()),
  onKeysChanged: (fn: () => void) => sub<null>("keys:changed", () => fn()),
  onAccountsChanged: (fn: () => void) => sub<null>("accounts:changed", () => fn()),
  /** 设置在设置页以外被修改（导入连接时带入了工具配置）。 */
  onSettingsChanged: (fn: () => void) => sub<null>("settings:changed", () => fn()),
  onHostKey: (fn: (p: HostKeyPrompt) => void) => sub<HostKeyPrompt>("hostkey:prompt", fn),
  /** 请求已结束（回答、超时或连接取消），载荷为 requestId。 */
  onHostKeyDone: (fn: (requestId: string) => void) => sub<string>("hostkey:done", fn),
  onTrayOpen: (take: () => void) => sub<null>("tray:open", take, take),
  onWorkspaceClose: (fn: (action: CloseAction) => void, ready: () => void) => sub("workspace:close", fn, ready),
  onUpdate: (fn: (u: UpdateInfo) => void) => sub<UpdateInfo>("update:status", fn),
  onUpdateProgress: (fn: (p: { downloaded: number; total: number | null; installing: boolean }) => void) => sub("update:progress", fn),
  /** 点击了托盘菜单里的“发现新版本”。 */
  onUpdateOpen: (fn: () => void) => sub<null>("update:open", () => fn()),
  onTunnelChanged: (fn: () => void) => sub<null>("tunnel:changed", () => fn()),
  onTunnelStatus: (fn: (s: TunnelStatus) => void) => sub<TunnelStatus>("tunnel:status", fn),
  /** 有隧道运行时每秒一次。 */
  onTunnelTraffic: (fn: (t: Traffic) => void) => sub<Traffic>("tunnel:traffic", fn),
  onLog: (fn: (e: LogEntry) => void) => sub<LogEntry>("log", fn),
};

/** 订阅事件，返回同步的取消函数，方便在 useEffect 中直接使用。 */
function sub<T>(name: string, fn: (payload: T) => void, ready?: () => void): () => void {
  if (!isTauri()) return () => {};
  let un: UnlistenFn | undefined;
  let cancelled = false;
  listen<T>(name, (e) => { if (!cancelled) fn(e.payload); }).then((u) => {
    if (cancelled) u();
    else {
      un = u;
      ready?.();
    }
  });
  return () => {
    cancelled = true;
    un?.();
  };
}
