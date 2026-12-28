import { isTauri } from "@tauri-apps/api/core";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { writeText } from "@tauri-apps/plugin-clipboard-manager";
import {
  Archive,
  ArrowUp,
  Calculator,
  ChevronDown,
  Container,
  Copy,
  Download,
  Eye,
  File,
  FileSymlink,
  Folder,
  FolderPlus,
  FolderSymlink,
  House,
  LoaderCircle,
  PackageOpen,
  Pencil,
  Play,
  RotateCw,
  ScrollText,
  Shield,
  ShieldCheck,
  Trash2,
  Upload,
  X,
} from "lucide-react";
import { memo, useEffect, useRef, useState, type KeyboardEvent, type MouseEvent } from "react";
import { directFix, ErrorCode, errorCode, errorMessage, sftpApi, type DirectFix } from "../lib/api";
import { detectArchive, isWithin } from "../lib/archive";
import { formatBytes, formatTime, isWindows } from "../lib/format";
import { isDockerfile } from "../lib/dockerfile";
import { useI18n } from "../lib/i18n";
import { isLogFile } from "../lib/logfile";
import { inSftpPanel, isEditable, isEnter, isReconnectEnter } from "../lib/reconnectKey";
import { isShellScript } from "../lib/script";
import { useConns, useSettings, useToast } from "../lib/store";
import type { AutoSizeEnd, DirSize, FileEntry, I18nMsg, SftpEvent, SftpOpenOptions, Transfer } from "../lib/types";
import DockerBuild from "./DockerBuild";
import ScriptRun from "./ScriptRun";
import { CompressDialog, ExtractDialog } from "./SftpArchive";
import SftpPreview, { previewable } from "./SftpPreview";
import type { TabStatus } from "./TabBar";
import { Button, Confirm, ContextMenu, cx, Dialog, IconButton, Input, PasswordInput, type MenuItem } from "./ui";
import UseDirectButton from "./UseDirectButton";

type TaskState = "queued" | "running" | "done" | "failed" | "cancelled";

interface Task extends Transfer {
  state: TaskState;
  done: number;
  total: number;
  /** 字节每秒，开始传输约一秒后才有。 */
  speed?: number;
  error?: string;
  /** 上次计算速度的时间和当时已传的字节数。 */
  mark: { at: number; done: number };
}

const SPEED_WINDOW = 1000;
const REFRESH_DELAY = 300;
/** 在一个目录停留这么久才自动统计子目录大小，快速切换目录时不统计。 */
const AUTO_SIZE_DELAY = 500;
const DOWNLOAD_DIR_KEY = "sftp.downloadDir";/** 侧栏窄时只显示名称和大小，宽一些再显示修改时间和权限。 */
const COLS =
  "grid grid-cols-[minmax(0,1fr)_5.5rem] gap-3 @md:grid-cols-[minmax(0,1fr)_5.5rem_9rem] @xl:grid-cols-[minmax(0,1fr)_5.5rem_9rem_6.5rem]";
const MTIME_COL = "hidden @md:block";
const PERM_COL = "hidden @xl:block";
/** 列表只渲染可见的行；行高、上边距要和行的 h-7、列表的 py-1 一致。 */
const ROW_H = 28;
const LIST_PAD = 4;
const OVERSCAN = 10;

const parentOf = (p: string) => {
  const i = p.replace(/\/+$/, "").lastIndexOf("/");
  return i <= 0 ? "/" : p.slice(0, i);
};
const join = (dir: string, name: string) => (dir.endsWith("/") ? dir + name : `${dir}/${name}`);
/** 本地路径的最后一段，和后端 upload 里 Path::file_name 的结果一致。 */
const localName = (p: string) => (isWindows ? p.replace(/\\/g, "/") : p).replace(/\/+$/, "").split("/").pop() || p;
const isDir = (e: FileEntry) => e.kind === "dir" || !!e.linkDir;
const validName = (s: string) => !!s && s !== "." && s !== ".." && !s.includes("/");
const finished = (s: TaskState) => s === "done" || s === "failed" || s === "cancelled";

type TaskEvent = Exclude<SftpEvent, { type: "closed" }>;

function apply(x: Task, e: TaskEvent, now: number, tm: (m: I18nMsg) => string): Task {
  switch (e.type) {
    case "destination":
      return { ...x, dst: e.dst, name: localName(e.dst) };
    case "started":
      return { ...x, state: "running", total: e.total, done: 0, mark: { at: now, done: 0 } };
    case "progress": {
      if (now - x.mark.at < SPEED_WINDOW) return { ...x, done: e.done, total: e.total };
      const speed = ((e.done - x.mark.done) * 1000) / (now - x.mark.at);
      return { ...x, done: e.done, total: e.total, speed, mark: { at: now, done: e.done } };
    }
    case "done":
      return { ...x, state: "done", done: x.total };
    case "failed":
      return { ...x, state: "failed", error: tm(e.error) };
    case "cancelled":
      return { ...x, state: "cancelled" };
  }
}

/** 有子目录读不了时实际可能更大，前面加上 ≥。 */
const sizeText = (bytes: number, partial: boolean) => `${partial ? "≥ " : ""}${formatBytes(bytes)}`;

/** 大小列：文件显示自身大小；目录算过后才显示，算的时候转圈。 */
function SizeCell({ entry, size }: { entry: FileEntry; size?: DirSize | "loading" }) {
  const { t } = useI18n();
  const cls = "text-right text-xs text-muted tabular-nums";
  if (!isDir(entry)) return <span className={cls}>{formatBytes(entry.size)}</span>;
  if (size === "loading")
    return (
      <span className={cls}>
        <LoaderCircle size={12} className="inline-block animate-spin" />
      </span>
    );
  if (!size) return <span className={cls} />;
  const title = [
    size.files !== undefined ? t("sftp.dirSizeFiles", { count: size.files }) : "",
    size.partial ? t("sftp.dirSizePartial") : "",
  ]
    .filter(Boolean)
    .join("\n");
  return (
    <span className={cls} title={title}>
      {sizeText(size.bytes, size.partial)}
    </span>
  );
}

function EntryIcon({ e }: { e: FileEntry }) {
  if (e.kind === "dir") return <Folder size={15} className="shrink-0 text-accent" />;
  if (e.linkDir) return <FolderSymlink size={15} className="shrink-0 text-accent" />;
  if (e.kind === "symlink") return <FileSymlink size={15} className="shrink-0 text-muted" />;
  return <File size={15} className="shrink-0 text-muted" />;
}

/** 终端侧栏里的 SFTP：浏览远程目录、管理文件、上传下载，断开后可以重新连接。 */
function SftpPanel({
  connId,
  name,
  active,
  termCwd,
  onBusy,
  onPanel,
  onViewLog,
  dockerSudo,
  onRunCommand,
}: {
  connId: string;
  name: string;
  /** 正在显示；只有这时响应从系统拖入的文件。 */
  active: boolean;
  /** 终端 shell 报告的当前目录；还没报告过时为 undefined。 */
  termCwd?: string;
  /** 排队中和传输中的任务数。 */
  onBusy: (n: number) => void;
  /** 面板 ID 变化：打开成功时是新的 ID，断开或关闭时为 null。 */
  onPanel: (id: string | null) => void;
  /** 右键“查看日志”。 */
  onViewLog: (e: FileEntry) => void;
  /** 终端检测到要通过 sudo 使用 Docker。 */
  dockerSudo: boolean;
  /** 在终端里执行命令；终端没有连接时返回 false。 */
  onRunCommand: (command: string) => boolean;
}) {
  const { t, tm, tx } = useI18n();
  const toast = useToast();
  const panel = useRef<string | null>(null);
  const target = useRef("");
  const onPanelRef = useRef(onPanel);
  onPanelRef.current = onPanel;
  const setPanel = (id: string | null) => {
    panel.current = id;
    onPanelRef.current(id);
  };
  /** 每次连接加一，旧连接迟到的消息据此丢弃。 */
  const gen = useRef(0);
  const loadSeq = useRef(0);
  /** 正在进入另一个目录；这时不刷新当前目录，否则会顶掉用户的跳转。 */
  const navigating = useRef(false);
  /** 跳转期间跳过了刷新，跳转结束后补上。 */
  const stale = useRef(false);
  const [status, setStatus] = useState<{ s: TabStatus; message?: string; fix?: DirectFix }>({ s: "connecting" });
  const [home, setHome] = useState("");
  const [cwd, setCwd] = useState("");
  const cwdRef = useRef("");
  cwdRef.current = cwd;
  const [pathInput, setPathInput] = useState("");  const [entries, setEntries] = useState<FileEntry[]>([]);
  const [loading, setLoading] = useState(false);
  const [sel, setSel] = useState<Set<string>>(new Set());
  const anchor = useRef(-1);
  /** 当前目录下算过或正在算的目录大小，按路径记录；换目录或重新连接时清空。 */
  const [sizes, setSizes] = useState<Map<string, DirSize | "loading">>(new Map());
  const sizesRef = useRef(sizes);
  sizesRef.current = sizes;
  /** 每次清空加一，之前迟到的结果据此丢弃。 */
  const sizeGen = useRef(0);
  /** 服务器能否用 du 自动统计子目录大小；每次连接后重新检查，还没检查时为 undefined。 */
  const [duOk, setDuOk] = useState<boolean | undefined>(undefined);
  /** 用户手动刷新时加一，重新自动统计。 */
  const [autoKey, setAutoKey] = useState(0);
  const [menu, setMenu] = useState<{ at: { x: number; y: number }; items: MenuItem[] } | null>(null);
  const [naming, setNaming] = useState<{ entry?: FileEntry; dir: string; value: string } | null>(null);
  const [deleting, setDeleting] = useState<FileEntry[] | null>(null);
  /** 正在预览的文件；edit 是打开时“编辑文本文件”开关的状态，之后改开关不影响已经打开的窗口。 */
  const [previewing, setPreviewing] = useState<{ entry: FileEntry; edit: boolean; target: string } | null>(null);
  const [building, setBuilding] = useState<FileEntry | null>(null);
  const [scripting, setScripting] = useState<FileEntry | null>(null);
  const [compressing, setCompressing] = useState<FileEntry[] | null>(null);
  const [extracting, setExtracting] = useState<FileEntry | null>(null);
  const [overwriting, setOverwriting] = useState<{ id: string; paths: string[]; dir: string; names: Set<string>; overwrite: number[] } | null>(null);
  const [dropping, setDropping] = useState(false);
  const [tasks, setTasks] = useState<Task[]>([]);
  const [queueOpen, setQueueOpen] = useState(true);
  /** 只索引活跃任务；仅在等待注册结果时暂存提前到达的事件。 */
  const known = useRef(new Map<string, Transfer>());
  const early = useRef(new Map<string, TaskEvent[]>());
  const registering = useRef(0);
  const refreshTimer = useRef<number | undefined>(undefined);
  const box = useRef<HTMLDivElement>(null);
  const listEl = useRef<HTMLDivElement>(null);
  const [view, setView] = useState({ top: 0, height: 0 });
  const nameInput = useRef<HTMLInputElement>(null);
  const onBusyRef = useRef(onBusy);
  onBusyRef.current = onBusy;
  /** 最近一次以哪种身份打开；还没打开过时为 undefined，由后端按设置决定。 */
  const [sudo, setSudo] = useState<boolean | undefined>(undefined);
  const sudoRef = useRef(sudo);
  sudoRef.current = sudo;
  /** 用户输入过的 sudo 密码，只在本面板重新连接时使用，不保存。 */
  const sudoPassword = useRef<string | undefined>(undefined);
  const [asking, setAsking] = useState<{ path?: string; value: string; error?: string } | null>(null);
  const [confirmRoot, setConfirmRoot] = useState(false);
  const conn = useConns().conns.find((c) => c.id === connId);
  const sftpTools = useSettings().settings?.tools.sftp;
  const globalSudo = !!sftpTools?.sudo;
  const follow = !!sftpTools?.followTerminal;
  const autoSize = !!sftpTools?.autoDirSize;
  const editFiles = !!sftpTools?.editFiles;
  const logSuffixes = sftpTools?.logSuffixes ?? [];
  const defaultSudo = conn?.kind === "ssh" && (conn.sftpSudo === "on" || (conn.sftpSudo !== "off" && globalSudo));
  const asRoot = sudo ?? defaultSudo;

  const connected = status.s === "connected";
  const ready = connected && !!cwd;
  const selected = entries.filter((e) => sel.has(e.path));
  /** 选中项的总大小；有目录还没算出大小时为 null。 */
  const selectedSize = (() => {
    if (!selected.length) return null;
    let bytes = 0;
    let partial = false;
    for (const e of selected) {
      if (!isDir(e)) {
        bytes += e.size;
        continue;
      }
      const s = sizes.get(e.path);
      if (!s || s === "loading") return null;
      bytes += s.bytes;
      partial ||= s.partial;
    }
    return sizeText(bytes, partial);
  })();
  const busy = tasks.filter((x) => !finished(x.state)).length;

  useEffect(() => onBusyRef.current(busy), [busy]);

  useEffect(() => {
    const el = listEl.current!;
    const ro = new ResizeObserver(() => setView({ top: el.scrollTop, height: el.clientHeight }));
    ro.observe(el);
    return () => ro.disconnect();
  }, []);

  const run = async (fn: (id: string) => Promise<unknown>) => {
    const id = panel.current;
    if (!id) return;
    try {
      await fn(id);
    } catch (e) {
      toast.error(e);
    }
  };

  /** 清空目录大小；cancel 为 true 时让后端停止还在进行的计算。 */
  const clearSizes = (cancel: boolean) => {
    sizeGen.current++;
    const id = panel.current;
    if (cancel && id && [...sizesRef.current.values()].includes("loading")) sftpApi.cancelDirSize(id).catch(() => {});
    if (sizesRef.current.size) setSizes(new Map());
  };

  const setSize = (path: string, v: DirSize | "loading" | null) =>
    setSizes((m) => {
      const next = new Map(m);
      if (v) next.set(path, v);
      else next.delete(path);
      return next;
    });

  /** 逐个计算选中目录的大小，同时只算一个，避免占满 SFTP 通道。 */
  const calcSizes = async (list: FileEntry[]) => {
    const id = panel.current;
    if (!id) return;
    const my = sizeGen.current;
    const dirs = list.filter((e) => isDir(e) && sizesRef.current.get(e.path) !== "loading");
    dirs.forEach((e) => setSize(e.path, "loading"));
    for (const e of dirs) {
      let r: DirSize | null = null;
      try {
        r = await sftpApi.dirSize(id, e.path);
      } catch (err) {
        if (my === sizeGen.current) toast.error(err);
      }
      if (my !== sizeGen.current) return;
      setSize(e.path, r);
    }
  };

  /** 列出目录，成功返回 true；keep 为 true 时保留仍存在的选中项，quiet 为 true 时失败不提示。 */
  const load = async (path: string, keep = false, quiet = false) => {
    const id = panel.current;
    if (!id) return false;
    const my = ++loadSeq.current;
    navigating.current = !keep;
    setLoading(true);
    try {
      const l = await sftpApi.list(id, path);
      if (my !== loadSeq.current) {
        if (keep && navigating.current) stale.current = true;
        return true;
      }
      navigating.current = false;
      if (!keep && stale.current) scheduleRefresh();
      stale.current = false;
      if (l.path !== cwdRef.current) clearSizes(true);
      cwdRef.current = l.path;
      setCwd(l.path);
      setPathInput(l.path);
      setEntries(l.entries);
      const paths = new Set(l.entries.map((e) => e.path));
      setSel((s) => (keep ? new Set([...s].filter((p) => paths.has(p))) : new Set()));
      if (!keep) {
        anchor.current = -1;
        if (listEl.current) listEl.current.scrollTop = 0;
      }
      return true;
    } catch (e) {
      if (my !== loadSeq.current) return true;
      navigating.current = false;
      if (!quiet) toast.error(e);
      setPathInput(cwdRef.current);
      if (!keep && stale.current) scheduleRefresh();
      stale.current = false;
      return false;
    } finally {
      if (my === loadSeq.current) setLoading(false);
    }
  };

  /** 刷新当前目录；正在进入另一个目录时先不刷新。 */
  const refresh = () => {
    if (!cwdRef.current) return Promise.resolve(false);
    if (!navigating.current) return load(cwdRef.current, true);
    stale.current = true;
    return Promise.resolve(true);
  };

  /** 用户手动刷新：目录大小也重新计算。 */
  const reload = async () => {
    clearSizes(true);
    if (await refresh()) setAutoKey((k) => k + 1);
  };

  const scheduleRefresh = () => {
    clearTimeout(refreshTimer.current);
    refreshTimer.current = window.setTimeout(refresh, REFRESH_DELAY);
  };

  const onTaskEvent = (e: TaskEvent) => {
    const tr = known.current.get(e.id);
    if (!tr) {
      if (registering.current) early.current.set(e.id, [...(early.current.get(e.id) ?? []), e]);
      return;
    }
    const now = Date.now();
    setTasks((list) => list.map((x) => (x.id === e.id ? apply(x, e, now, tm) : x)));
    if (e.type !== "done" && e.type !== "failed" && e.type !== "cancelled") return;
    known.current.delete(e.id);
    const dir = cwdRef.current;
    if (tr.direction !== "download" && (navigating.current || isWithin(tr.dst, dir) || isWithin(dir, tr.dst))) scheduleRefresh();
  };

  const addTasks = async (request: Promise<Transfer[] | Transfer>) => {
    const id = panel.current;
    registering.current++;
    try {
      const result = await request;
      if (!id || id !== panel.current) return;
      const list = Array.isArray(result) ? result : [result];
      if (!list.length) return; // 在本地重名确认框中取消了下载。
      const at = Date.now();
      const added = list.map<Task>((tr) => ({ ...tr, state: "queued", done: 0, total: 0, mark: { at, done: 0 } }));
      setTasks((cur) => [...cur, ...added]);
      for (const tr of list) {
        known.current.set(tr.id, tr);
        for (const e of early.current.get(tr.id) ?? []) onTaskEvent(e);
        early.current.delete(tr.id);
      }
      setQueueOpen(true);
    } finally {
      if (--registering.current === 0) early.current.clear();
    }
  };

  /** 打开 SFTP；已打开时先关掉。opts.sudo 不传时沿用上次的身份。 */
  const connect = (path?: string, opts: SftpOpenOptions = { sudo: sudoRef.current }) => {
    const my = ++gen.current;
    loadSeq.current++;
    clearTimeout(refreshTimer.current);
    navigating.current = stale.current = false;
    cwdRef.current = "";
    setCwd("");
    setPathInput("");
    setEntries([]);
    setSel(new Set());
    setLoading(false);
    setOverwriting(null);
    setMenu(null);
    setNaming(null);
    known.current.clear();
    early.current.clear();
    clearSizes(false);
    setDuOk(undefined);
    if (panel.current) sftpApi.close(panel.current).catch(() => {});
    setPanel(null);
    let ended = false;
    setStatus({ s: "connecting" });
    const want: SftpOpenOptions = {
      expectedTarget: previewing?.target,
      sudo: opts.sudo,
      sudoPassword: opts.sudo === false ? undefined : (opts.sudoPassword ?? sudoPassword.current),
    };
    sftpApi
      .open(connId, want, (e) => {
        if (gen.current !== my || ended) return;
        if (e.type !== "closed") return onTaskEvent(e);
        ended = true;
        loadSeq.current++;
        known.current.clear();
        early.current.clear();
        setPanel(null);
        const message = tm(e.error);
        setStatus({ s: "closed", message, fix: directFix(e.error) });
        setTasks((list) => list.map((x) => (finished(x.state) ? x : { ...x, state: "failed", error: message })));
      })
      .then(async (o) => {
        if (gen.current !== my || ended) {
          if (gen.current !== my) sftpApi.close(o.id).catch(() => {});
          return;
        }
        setPanel(o.id);
        target.current = o.target;
        setSudo(o.sudo);
        if (o.sudo && want.sudoPassword) sudoPassword.current = want.sudoPassword;
        setHome(o.path);
        setStatus({ s: "connected" });
        if (!(await load(path ?? o.path)) && path && panel.current === o.id) await load(o.path);
      })
      .catch((err) => {
        if (gen.current !== my) return;
        const code = errorCode(err);
        if (code === ErrorCode.sftpSudoPasswordRequired || code === ErrorCode.sftpSudoWrongPassword) {
          setSudo(true);
          const wrong = code === ErrorCode.sftpSudoWrongPassword;
          if (wrong) sudoPassword.current = undefined;
          setAsking({ path, value: "", error: wrong ? errorMessage(err) : undefined });
        }
        setStatus({ s: "closed", message: errorMessage(err), fix: directFix(err) });
      });
  };

  const switchSudo = (to: boolean) => connect(cwdRef.current || undefined, { sudo: to });

  const submitSudoPassword = () => {
    if (!asking?.value) return;
    const { path, value } = asking;
    setAsking(null);
    connect(path, { sudo: true, sudoPassword: value });
  };

  useEffect(() => {
    connect();
    return () => {
      gen.current++;
      clearTimeout(refreshTimer.current);
      if (panel.current) sftpApi.close(panel.current).catch(() => {});
      setPanel(null);
    };
  }, [connId]);

  // 先等初始目录加载成功；跟随失败时保留原目录，不能抢掉第一次列表请求。
  useEffect(() => {
    if (follow && ready && termCwd && termCwd !== cwdRef.current) load(termCwd, false, true);
  }, [follow, ready, termCwd]);

  useEffect(() => {
    const id = panel.current;
    if (!autoSize || !connected || duOk !== undefined || !id) return;
    let stale = false;
    sftpApi.duSupported(id).then(
      (ok) => !stale && setDuOk(ok),
      () => !stale && setDuOk(false),
    );
    return () => {
      stale = true;
    };
  }, [autoSize, connected, duOk]);

  // 在一个目录停留一会儿后，用 du 统计各子目录的大小；符号链接不跟随，不统计。
  // 统计中关掉开关时停止；换目录或重新连接时 clearSizes 已经停止。
  useEffect(() => {
    const id = panel.current;
    if (!autoSize || !connected || duOk !== true || !cwd || !id) return;
    const dir = cwd;
    const list = entries;
    let running = false;
    const timer = window.setTimeout(async () => {
      const my = sizeGen.current;
      const todo = list.filter((e) => e.kind === "dir" && !sizesRef.current.has(e.path)).map((e) => e.path);
      if (!todo.length) return;
      running = true;
      setSizes((m) => {
        const next = new Map(m);
        for (const p of todo) if (!next.has(p)) next.set(p, "loading");
        return next;
      });
      let got = new Map<string, DirSize>();
      let frame = 0;
      const flush = () => {
        frame = 0;
        if (my !== sizeGen.current || !got.size) return;
        const batch = got;
        got = new Map();
        setSizes((m) => new Map([...m, ...batch]));
      };
      let end: AutoSizeEnd | undefined;
      try {
        end = await sftpApi.autoSizes(id, dir, (d) => {
          got.set(d.path, d.size);
          frame ||= requestAnimationFrame(flush);
        });
      } catch {
        // 统计失败时这些目录留空，仍可右键计算。
      }
      running = false;
      cancelAnimationFrame(frame);
      flush();
      if (my !== sizeGen.current) return;
      if (end === "unsupported") setDuOk(false);
      setSizes((m) => {
        const next = new Map(m);
        for (const p of todo) if (next.get(p) === "loading") next.delete(p);
        return next;
      });
    }, AUTO_SIZE_DELAY);
    return () => {
      clearTimeout(timer);
      if (running) clearSizes(true);
    };
  }, [autoSize, connected, duOk, cwd, autoKey]);

  const preview = (e: FileEntry) => setPreviewing({ entry: e, edit: editFiles, target: target.current });

  const open = (e: FileEntry) => {
    if (isDir(e)) load(e.path);
    else if (e.kind !== "other" && previewable(e.name)) preview(e);
    else download([e]);
  };
  const up = () => cwd && cwd !== "/" && load(parentOf(cwd));

  /** 比较服务器目录、队列和本批次前面的目标，只授权出现冲突的来源。 */
  const upload = (paths?: string[]) =>
    run(async (id) => {
      const dir = cwdRef.current;
      if (!dir) return;
      const list = paths ?? (await sftpApi.pickUploadFiles());
      if (!list.length || panel.current !== id) return;
      const existing = new Set((await sftpApi.list(id, dir)).entries.map((e) => e.name));
      if (panel.current !== id) return;
      for (const tr of known.current.values()) {
        if (tr.direction === "upload" && parentOf(tr.dst) === dir) existing.add(tr.name);
      }
      const overwrite: number[] = [];
      const names = new Set<string>();
      list.forEach((path, i) => {
        const name = localName(path);
        if (existing.has(name)) {
          names.add(name);
          overwrite.push(i);
        }
        existing.add(name);
      });
      if (names.size) setOverwriting({ id, paths: list, dir, names, overwrite });
      else await addTasks(sftpApi.upload(id, list, dir));
    });
  const uploadRef = useRef(upload);
  uploadRef.current = upload;

  const download = (list: FileEntry[]) =>
    run(async (id) => {
      const dir = await sftpApi.pickDownloadDir(localStorage.getItem(DOWNLOAD_DIR_KEY) ?? undefined);
      if (!dir || id !== panel.current) return;
      localStorage.setItem(DOWNLOAD_DIR_KEY, dir);
      await addTasks(sftpApi.download(id, list.map((e) => e.path), dir));
    });

  const copyPath = (list: FileEntry[]) =>
    writeText(list.map((e) => e.path).join("\n")).then(() => toast.success(t("sftp.pathCopied")), toast.error);

  // 记下打开对话框时的目录：确认前当前目录可能已经变了（如跟随终端）。
  const startRename = (e: FileEntry) => setNaming({ entry: e, dir: parentOf(e.path), value: e.name });
  const startMkdir = () => {
    if (cwdRef.current) setNaming({ dir: cwdRef.current, value: "" });
  };

  const submitName = () => {
    if (!naming?.dir) return;
    const value = naming.value.trim();
    if (!validName(value)) return;
    const { entry, dir } = naming;
    setNaming(null);
    run(async (id) => {
      const to = join(dir, value);
      if (entry) {
        if (entry.name === value) return;
        await sftpApi.rename(id, entry.path, to);
      } else await sftpApi.mkdir(id, to);
      await refresh();
      if (cwdRef.current !== dir) return;
      anchor.current = -1;
      setSel(new Set([to]));
    });
  };

  const remove = (list: FileEntry[]) =>
    run(async (id) => {
      try {
        await sftpApi.remove(id, list.map((e) => e.path));
        toast.success(t("sftp.deleted"));
      } finally {
        await refresh();
      }
    });

  // 重命名时默认选中扩展名之前的部分。
  useEffect(() => {
    const el = nameInput.current;
    if (!naming || !el) return;
    const dot = naming.entry && !isDir(naming.entry) ? naming.value.lastIndexOf(".") : -1;
    el.setSelectionRange(0, dot > 0 ? dot : naming.value.length);
  }, [naming !== null]);

  // 从系统拖入文件上传到当前目录；只有正在显示的 SFTP 响应。
  useEffect(() => {
    if (!active || !isTauri()) return;
    const inside = ({ x, y }: { x: number; y: number }) => {
      const r = box.current?.getBoundingClientRect();
      const [px, py] = [x / devicePixelRatio, y / devicePixelRatio];
      return !!r && px >= r.left && px <= r.right && py >= r.top && py <= r.bottom;
    };
    let un: (() => void) | undefined;
    let cancelled = false;
    getCurrentWebview()
      .onDragDropEvent(({ payload: p }) => {
        if (p.type === "leave") setDropping(false);
        else if (p.type === "enter" || p.type === "over") setDropping(!!panel.current && !!cwdRef.current && inside(p.position));
        else if (p.type === "drop") {
          setDropping(false);
          if (panel.current && cwdRef.current && p.paths.length && inside(p.position)) uploadRef.current(p.paths);
        }
      })
      .then((u) => {
        if (cancelled) u();
        else un = u;
      });
    return () => {
      cancelled = true;
      un?.();
      setDropping(false);
    };
  }, [active]);

  const click = (e: MouseEvent, i: number) => {
    const p = entries[i].path;
    if (e.shiftKey && anchor.current >= 0) {
      const [a, b] = [anchor.current, i].sort((x, y) => x - y);
      setSel(new Set(entries.slice(a, b + 1).map((x) => x.path)));
      return;
    }
    anchor.current = i;
    if (e.ctrlKey || e.metaKey)
      setSel((s) => {
        const next = new Set(s);
        if (!next.delete(p)) next.add(p);
        return next;
      });
    else setSel(new Set([p]));
  };

  const select = (i: number) => {
    anchor.current = i;
    setSel(new Set([entries[i].path]));
    const el = listEl.current;
    if (!el) return;
    const top = LIST_PAD + i * ROW_H;
    if (top < el.scrollTop) el.scrollTop = top;
    else if (top + ROW_H > el.scrollTop + el.clientHeight) el.scrollTop = top + ROW_H - el.clientHeight;
  };

  const fileMenu = (list: FileEntry[]): MenuItem[] => {
    const archive = list.length === 1 && !isDir(list[0]) && list[0].kind !== "other" && !!detectArchive(list[0].name);
    return [
      ...(list.length === 1 && isDir(list[0]) ? [{ label: t("common.open"), icon: <Folder size={14} />, onClick: () => load(list[0].path) }] : []),
      ...(list.length === 1 && !isDir(list[0]) && list[0].kind !== "other" && !archive
        ? [{ label: t("sftp.preview"), icon: <Eye size={14} />, onClick: () => preview(list[0]) }]
        : []),
      ...(list.length === 1 && !isDir(list[0]) && list[0].kind !== "other" && isLogFile(list[0].name, logSuffixes)
        ? [{ label: t("sftp.viewLog"), icon: <ScrollText size={14} />, onClick: () => onViewLog(list[0]) }]
        : []),
      ...(list.length === 1 && !isDir(list[0]) && list[0].kind !== "other" && isDockerfile(list[0].name)
        ? [{ label: t("sftp.dockerBuild"), icon: <Container size={14} />, onClick: () => setBuilding(list[0]) }]
        : []),
      ...(list.length === 1 && !isDir(list[0]) && list[0].kind !== "other" && isShellScript(list[0].name)
        ? [{ label: t("sftp.runScript"), icon: <Play size={14} />, onClick: () => setScripting(list[0]) }]
        : []),
      archive
        ? { label: t("sftp.extract"), icon: <PackageOpen size={14} />, onClick: () => setExtracting(list[0]) }
        : { label: t("sftp.compress"), icon: <Archive size={14} />, onClick: () => setCompressing(list) },
      { label: t("sftp.download"), icon: <Download size={14} />, onClick: () => download(list) },
      {
        label: t("sftp.rename"),
        icon: <Pencil size={14} />,
        disabled: list.length !== 1,
        onClick: () => startRename(list[0]),
      },
      // 自动统计会给出子目录大小，这时只对还没有大小的目录（如指向目录的符号链接）提供手动计算。
      ...(list.some(isDir) && (!autoSize || duOk === false || list.some((e) => isDir(e) && !sizes.has(e.path)))
        ? [{ label: t("sftp.calcSize"), icon: <Calculator size={14} />, onClick: () => calcSizes(list) }]
        : []),
      { label: t("sftp.copyPath"), icon: <Copy size={14} />, onClick: () => copyPath(list) },
      { label: t("common.delete"), icon: <Trash2 size={14} />, danger: true, divider: true, onClick: () => setDeleting(list) },
    ];
  };

  const dirMenu: MenuItem[] = [
    { label: t("sftp.newFolder"), icon: <FolderPlus size={14} />, onClick: startMkdir },
    { label: t("sftp.upload"), icon: <Upload size={14} />, onClick: () => upload() },
    { label: t("sftp.refresh"), icon: <RotateCw size={14} />, onClick: reload },
  ];

  const onKey = (e: KeyboardEvent) => {
    if (!connected) return;
    const mod = e.ctrlKey || e.metaKey;
    const i = anchor.current;
    if (e.key === "ArrowDown" || e.key === "ArrowUp") {
      if (!entries.length) return;
      const n = i < 0 ? 0 : Math.max(0, Math.min(entries.length - 1, i + (e.key === "ArrowDown" ? 1 : -1)));
      select(n);
    } else if (isEnter(e) && selected.length === 1) open(selected[0]);
    else if (e.key === "Backspace") up();
    else if (e.key === "Delete" && selected.length) setDeleting(selected);
    else if (e.key === "F2" && selected.length === 1) startRename(selected[0]);
    else if (e.key === "F5") reload();
    else if (mod && e.key.toLowerCase() === "a") setSel(new Set(entries.map((x) => x.path)));
    else if (mod && e.key.toLowerCase() === "c" && selected.length) copyPath(selected);
    else return;
    e.preventDefault();
  };

  /** 生产环境或以 root 打开时，保存修改前要确认；两种情况同时有时合成一次。 */
  const saveConfirm = (path: string) => {
    const root = connected && !!sudo;
    if (conn?.production && root) return t("sftp.saveProdRootConfirm", { name, path });
    if (conn?.production) return t("sftp.saveProdConfirm", { name, path });
    if (root) return t("sftp.saveRootConfirm", { path });
    return undefined;
  };

  // 侧栏断开时，焦点在侧栏里按回车重新打开，和顶上的“重新连接”按钮一样。
  const reconnectRef = useRef(() => {});
  reconnectRef.current = () => connect(cwdRef.current || undefined);
  useEffect(() => {
    if (!active || status.s !== "closed") return;
    const fn = (e: globalThis.KeyboardEvent) => {
      if (e.defaultPrevented || !isReconnectEnter(e) || isEditable(e.target) || !inSftpPanel(e.target)) return;
      e.preventDefault();
      reconnectRef.current();
    };
    window.addEventListener("keydown", fn);
    return () => window.removeEventListener("keydown", fn);
  }, [active, status.s]);

  const nameValid = naming ? validName(naming.value.trim()) : true;
  const first = Math.max(0, Math.floor((view.top - LIST_PAD) / ROW_H) - OVERSCAN);
  const last = Math.min(entries.length, Math.ceil((view.top + view.height) / ROW_H) + OVERSCAN);

  return (
    <div ref={box} className="@container relative flex min-h-0 flex-1 flex-col bg-canvas">
      <div className="shrink-0 border-b border-line px-2 pb-2">
        <div className="flex h-9 items-center gap-1">
          <IconButton label={t("sftp.up")} size="sm" disabled={!ready || cwd === "/"} onClick={up}>
            <ArrowUp size={16} />
          </IconButton>
          <IconButton label={t("sftp.home")} size="sm" disabled={!connected} onClick={() => load(home)}>
            <House size={15} />
          </IconButton>
          <IconButton label={t("sftp.refresh")} size="sm" disabled={!ready} onClick={reload}>
            <RotateCw size={15} className={cx(loading && "animate-spin")} />
          </IconButton>
          <span className="flex-1" />
          <IconButton label={t("sftp.newFolder")} size="sm" disabled={!ready} onClick={startMkdir}>
            <FolderPlus size={16} />
          </IconButton>
          <IconButton label={t("sftp.upload")} size="sm" disabled={!ready} onClick={() => upload()}>
            <Upload size={15} />
          </IconButton>
          <IconButton label={t("sftp.download")} size="sm" disabled={!connected || !selected.length} onClick={() => download(selected)}>
            <Download size={15} />
          </IconButton>
          <IconButton
            label={t(busy ? "sftp.sudoBusy" : asRoot ? "sftp.sudoOff" : "sftp.sudoOn")}
            size="sm"
            disabled={status.s === "connecting" || busy > 0}
            onClick={() => (!asRoot && conn?.production ? setConfirmRoot(true) : switchSudo(!asRoot))}
            className={cx(asRoot && "bg-amber-500/15 !text-amber-600 dark:!text-amber-400")}
          >
            {asRoot ? <ShieldCheck size={15} /> : <Shield size={15} />}
          </IconButton>
        </div>
        <Input
          mono
          className="h-7.5 w-full"
          title={pathInput}
          aria-label={t("sftp.path")}
          disabled={!connected}
          value={pathInput}
          onChange={(e) => setPathInput(e.target.value)}
          onKeyDown={(e) => {
            if (isEnter(e) && pathInput.trim()) load(pathInput.trim());
            else if (e.key === "Escape") setPathInput(cwd);
          }}
          onBlur={() => setPathInput(cwdRef.current)}
        />
      </div>

      {status.s === "connecting" && (
        <div className="flex h-8 shrink-0 items-center gap-2 border-b border-line px-3 text-xs text-muted">
          <LoaderCircle size={13} className="shrink-0 animate-spin" />
          <span className="truncate">{t("sftp.connecting", { name })}</span>
        </div>
      )}
      {status.s === "closed" && (
        <div className="flex h-9 shrink-0 items-center gap-2 border-b border-line px-3 text-xs">
          <span className="min-w-0 flex-1 truncate text-red-600 dark:text-red-400" title={status.message}>
            {status.message ?? t("terminal.status.closed")}
          </span>
          {status.fix && (
            <UseDirectButton
              fix={status.fix}
              onDone={() => connect(cwdRef.current || undefined)}
              trigger={(open) => (
                <Button size="sm" variant="primary" onClick={open}>
                  {t("conn.useDirect")}
                </Button>
              )}
            />
          )}
          <Button size="sm" onClick={() => connect(cwdRef.current || undefined)}>
            {t("terminal.reconnect")}
          </Button>
        </div>
      )}

      <div className={cx(COLS, "shrink-0 border-b border-line px-3 py-1.5 text-xs font-medium text-muted")}>
        <span>{t("sftp.col.name")}</span>
        <span className="text-right">{t("sftp.col.size")}</span>
        <span className={MTIME_COL}>{t("sftp.col.mtime")}</span>
        <span className={PERM_COL}>{t("sftp.col.perm")}</span>
      </div>
      <div
        ref={listEl}
        tabIndex={0}
        onKeyDown={onKey}
        onMouseDown={(e) => {
          if (e.target === e.currentTarget && e.button === 0) setSel(new Set());
        }}
        onContextMenu={(e) => {
          e.preventDefault();
          if (ready) setMenu({ at: { x: e.clientX, y: e.clientY }, items: dirMenu });
        }}
        onScroll={(e) => setView({ top: e.currentTarget.scrollTop, height: e.currentTarget.clientHeight })}
        className="min-h-0 flex-1 overflow-y-auto py-1 outline-none select-none"
      >
        <div style={{ height: entries.length * ROW_H, paddingTop: first * ROW_H }}>
          {entries.slice(first, last).map((e, k) => {
            const i = first + k;
            return (
              <div
                key={e.path}
                data-i={i}
                title={e.name}
                onMouseDown={(ev) => ev.button === 0 && click(ev, i)}
                onDoubleClick={() => open(e)}
                onContextMenu={(ev) => {
                  ev.preventDefault();
                  ev.stopPropagation();
                  if (!connected) return;
                  let list = selected;
                  if (!sel.has(e.path)) {
                    anchor.current = i;
                    setSel(new Set([e.path]));
                    list = [e];
                  }
                  setMenu({ at: { x: ev.clientX, y: ev.clientY }, items: fileMenu(list) });
                }}
                className={cx(COLS, "h-7 cursor-default items-center px-3 text-[13px]", sel.has(e.path) ? "bg-accent/12" : "hover:bg-subtle")}
              >
                <span className="flex min-w-0 items-center gap-2">
                  <EntryIcon e={e} />
                  <span className="truncate">{e.name}</span>
                </span>
                <SizeCell entry={e} size={sizes.get(e.path)} />
                <span className={cx(MTIME_COL, "text-xs text-muted tabular-nums")}>{e.mtime !== undefined ? formatTime(e.mtime) : ""}</span>
                <span className={cx(PERM_COL, "font-mono text-xs text-muted")}>{e.perm}</span>
              </div>
            );
          })}
        </div>
        {connected && !loading && entries.length === 0 && cwd && (
          <div className="pt-10 text-center text-xs text-muted">{t("sftp.emptyDir")}</div>
        )}
      </div>

      <div className="flex h-7 shrink-0 items-center gap-3 border-t border-line px-3 text-xs text-muted">
        <span>{t("sftp.items", { count: entries.length })}</span>
        {selected.length > 0 && <span>{t("sftp.selectedItems", { count: selected.length })}</span>}
        {selectedSize && <span className="tabular-nums">{t("sftp.selectedSize", { size: selectedSize })}</span>}
        {connected && sudo && (
          <span
            title={t("sftp.rootHint")}
            className="ml-auto rounded bg-amber-500/15 px-1 text-[10px] leading-4 font-semibold text-amber-600 dark:text-amber-400"
          >
            root
          </span>
        )}
      </div>

      {tasks.length > 0 && (
        <TransferQueue
          tasks={tasks}
          open={queueOpen}
          busy={busy}
          onToggle={() => setQueueOpen((v) => !v)}
          onCancel={(id) => panel.current && sftpApi.cancel(panel.current, id).catch(toast.error)}
          onClear={() => setTasks((list) => list.filter((x) => !finished(x.state)))}
        />
      )}

      {dropping && (
        <div className="pointer-events-none absolute inset-1 z-10 flex items-center justify-center rounded-xl border-2 border-dashed border-accent bg-accent/8">
          <div className="flex items-center gap-2 rounded-lg bg-surface px-4 py-2 text-sm shadow-lg">
            <Upload size={16} className="text-accent" />
            {t("sftp.dropHint", { path: cwd })}
          </div>
        </div>
      )}

      <ContextMenu at={menu?.at ?? null} items={menu?.items ?? []} onClose={() => setMenu(null)} />

      <SftpPreview
        entry={previewing?.entry ?? null}
        editable={!!previewing?.edit}
        connected={connected}
        connecting={status.s === "connecting"}
        connectionError={status.message}
        onReconnect={() => connect(cwdRef.current || undefined)}
        read={(path) => sftpApi.preview(panel.current ?? "", path)}
        save={async (path, text, size, mtime, retry) => {
          if (!panel.current) throw new Error(t("err.sftp.connectionLost"));
          if (target.current !== previewing?.target) throw new Error(t("err.sftp.targetChanged"));
          return sftpApi.save(panel.current, path, text, size, mtime, retry);
        }}
        saveConfirm={saveConfirm(previewing?.entry.path ?? "")}
        onSaved={refresh}
        onDownload={(e) => download([e])}
        onClose={() => {
          setPreviewing(null);
          listEl.current?.focus();
        }}
      />

      <CompressDialog
        entries={compressing}
        cwd={cwd}
        existing={new Set(entries.map((e) => e.name))}
        name={name}
        production={!!conn?.production}
        onRunCommand={onRunCommand}
        tools={() => sftpApi.archiveTools(panel.current ?? "", true)}
        onSubmit={(dest, file, format) => addTasks(sftpApi.compress(panel.current ?? "", compressing!.map((e) => e.path), dest, file, format))}
        onClose={() => {
          setCompressing(null);
          listEl.current?.focus();
        }}
      />

      <ExtractDialog
        entry={extracting}
        cwd={cwd}
        name={name}
        production={!!conn?.production}
        onRunCommand={onRunCommand}
        tools={() => sftpApi.archiveTools(panel.current ?? "", true)}
        onSubmit={(dest) => addTasks(sftpApi.extract(panel.current ?? "", extracting!.path, dest))}
        onClose={() => {
          setExtracting(null);
          listEl.current?.focus();
        }}
      />

      <DockerBuild
        entry={building}
        name={name}
        production={!!conn?.production}
        sudo={dockerSudo}
        read={(path) => sftpApi.preview(panel.current ?? "", path)}
        onRun={onRunCommand}
        onClose={() => setBuilding(null)}
      />

      <ScriptRun
        entry={scripting}
        name={name}
        production={!!conn?.production}
        sudo={connected && !!sudo}
        read={(path) => sftpApi.preview(panel.current ?? "", path)}
        onRun={onRunCommand}
        onClose={() => setScripting(null)}
      />

      <Dialog
        open={!!naming}
        onClose={() => setNaming(null)}
        title={t(naming?.entry ? "sftp.rename" : "sftp.newFolder")}
        width="max-w-sm"
        footer={
          <>
            <Button onClick={() => setNaming(null)}>{t("common.cancel")}</Button>
            <Button variant="primary" disabled={!nameValid} onClick={submitName}>
              {t("common.confirm")}
            </Button>
          </>
        }
      >
        <Input
          ref={nameInput}
          autoFocus
          invalid={!!naming?.value.trim() && !nameValid}
          placeholder={t("sftp.namePlaceholder")}
          value={naming?.value ?? ""}
          onChange={(e) => setNaming((n) => n && { ...n, value: e.target.value })}
          onKeyDown={(e) => isEnter(e) && submitName()}
        />
        <div className="mt-1.5 mb-1 text-xs text-muted">{t("sftp.nameHint")}</div>
      </Dialog>

      <Confirm
        open={!!deleting}
        title={t("sftp.deleteTitle")}
        message={
          deleting?.length === 1
            ? tx("sftp.deleteOne", { name: <span className="font-medium text-ink">{deleting[0].name}</span> })
            : t("sftp.deleteMany", { count: deleting?.length ?? 0 })
        }
        confirmText={t("common.delete")}
        danger
        onConfirm={() => deleting && remove(deleting)}
        onClose={() => {
          setDeleting(null);
          listEl.current?.focus();
        }}
      />

      <Confirm
        open={!!overwriting}
        title={t("sftp.overwriteTitle")}
        message={
          <>
            <div>
              {overwriting?.names.size === 1
                ? tx("sftp.overwriteOne", { name: <span className="font-medium text-ink">{[...overwriting.names][0]}</span> })
                : t("sftp.overwriteMany", { count: overwriting?.names.size ?? 0 })}
            </div>
            {overwriting && (
              <div className="mt-2 max-h-32 overflow-auto rounded-lg bg-subtle px-2.5 py-1.5 font-mono text-xs text-ink">
                {overwriting.paths.map((path, i) => overwriting.names.has(localName(path)) && (
                  <div key={i} className="break-all">
                    {path} → {join(overwriting.dir, localName(path))}
                  </div>
                ))}
              </div>
            )}
            <div className="mt-2 text-xs">{t("sftp.overwriteHint")}</div>
          </>
        }
        confirmText={t("sftp.overwrite")}
        danger
        onConfirm={() => {
          const o = overwriting;
          if (o && panel.current === o.id) run((id) => addTasks(sftpApi.upload(id, o.paths, o.dir, o.overwrite)));
        }}
        onClose={() => setOverwriting(null)}
      />

      <Confirm
        open={confirmRoot}
        title={t("sftp.sudoOn")}
        message={t("sftp.sudoProdConfirm", { name })}
        confirmText={t("sftp.sudoConfirm")}
        danger
        onConfirm={() => switchSudo(true)}
        onClose={() => setConfirmRoot(false)}
      />

      <Dialog
        open={!!asking}
        onClose={() => setAsking(null)}
        title={t("sftp.sudoPasswordTitle")}
        width="max-w-sm"
        footer={
          <>
            <Button onClick={() => setAsking(null)}>{t("common.cancel")}</Button>
            <Button variant="primary" disabled={!asking?.value} onClick={submitSudoPassword}>
              {t("common.confirm")}
            </Button>
          </>
        }
      >
        <div className="mb-2 text-sm text-muted">{t("sftp.sudoPasswordDesc", { user: conn?.user ?? "" })}</div>
        <PasswordInput
          autoFocus
          invalid={!!asking?.error}
          value={asking?.value ?? ""}
          onChange={(e) => setAsking((a) => a && { ...a, value: e.target.value, error: undefined })}
          onKeyDown={(e) => isEnter(e) && submitSudoPassword()}
        />
        <div className={cx("mt-1.5 mb-1 text-xs", asking?.error ? "text-red-600 dark:text-red-400" : "text-muted")}>
          {asking?.error ?? t("sftp.sudoPasswordHint")}
        </div>
      </Dialog>
    </div>
  );
}

function TransferQueue({
  tasks,
  open,
  busy,
  onToggle,
  onCancel,
  onClear,
}: {
  tasks: Task[];
  open: boolean;
  busy: number;
  onToggle: () => void;
  onCancel: (id: string) => void;
  onClear: () => void;
}) {
  const { t } = useI18n();
  return (
    <div className="shrink-0 border-t border-line bg-surface/60">
      <div className="flex h-8 items-center gap-2 px-2">
        <button onClick={onToggle} className="flex items-center gap-1 rounded-md px-1 text-xs font-medium text-muted hover:text-ink">
          <ChevronDown size={14} className={cx("transition-transform", !open && "-rotate-90")} />
          {busy ? t("sftp.transfersActive", { count: busy }) : t("sftp.transfers")}
        </button>
        <span className="flex-1" />
        {tasks.some((x) => finished(x.state)) && (
          <Button size="sm" variant="ghost" onClick={onClear}>
            {t("sftp.clearFinished")}
          </Button>
        )}
      </div>
      {open && (
        <div className="max-h-44 overflow-y-auto px-2 pb-2">
          {tasks.map((x) => (
            <TaskRow key={x.id} task={x} onCancel={() => onCancel(x.id)} />
          ))}
        </div>
      )}
    </div>
  );
}

const TASK_ICON = { upload: Upload, download: Download, compress: Archive, extract: PackageOpen };

function TaskRow({ task: x, onCancel }: { task: Task; onCancel: () => void }) {
  const { t } = useI18n();
  const pct = x.total > 0 ? Math.min(100, (x.done / x.total) * 100) : x.state === "done" ? 100 : 0;
  /** 压缩和解压在服务器上执行，没有字节进度。 */
  const onServer = x.direction === "compress" || x.direction === "extract";
  const Icon = TASK_ICON[x.direction];
  let info: string;
  switch (x.state) {
    case "queued":
      info = t("sftp.state.queued");
      break;
    case "running":
      info = onServer
        ? t(x.direction === "compress" ? "sftp.state.compressing" : "sftp.state.extracting")
        : `${pct.toFixed(0)}% · ${formatBytes(x.done)} / ${formatBytes(x.total)}${x.speed !== undefined ? ` · ${formatBytes(Math.round(x.speed))}/s` : ""}`;
      break;
    case "done":
      info = onServer ? t("sftp.state.done") : `${t("sftp.state.done")} · ${formatBytes(x.total)}`;
      break;
    case "failed":
      info = x.error ?? t("sftp.state.failed");
      break;
    case "cancelled":
      info = t("sftp.state.cancelled");
      break;
  }
  return (
    <div className="flex items-center gap-2 rounded-lg px-1.5 py-1 hover:bg-subtle" title={`${x.src} → ${x.dst}`}>
      <Icon size={14} className="shrink-0 text-muted" />
      <div className="min-w-0 flex-1">
        <div className="flex items-center gap-2 text-[13px]">
          <span className="min-w-0 flex-1 truncate">{x.name}</span>
          <span
            className={cx(
              "max-w-1/2 shrink-0 truncate text-xs tabular-nums",
              x.state === "failed" ? "text-red-600 dark:text-red-400" : x.state === "done" ? "text-emerald-600 dark:text-emerald-400" : "text-muted",
            )}
          >
            {info}
          </span>
        </div>
        {(x.state === "running" || x.state === "queued") && (
          <div className="mt-1 h-1 overflow-hidden rounded-full bg-subtle">
            {onServer ? (
              <div className="h-full w-full animate-pulse rounded-full bg-accent/70" />
            ) : (
              <div className="h-full rounded-full bg-accent transition-[width] duration-100" style={{ width: `${pct}%` }} />
            )}
          </div>
        )}
      </div>
      {!finished(x.state) && (
        <IconButton label={t("sftp.cancelTask")} size="sm" className="size-6" onClick={onCancel}>
          <X size={13} />
        </IconButton>
      )}
    </div>
  );
}

export default memo(SftpPanel);
