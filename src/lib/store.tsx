import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { accountApi, connApi, errorMessage, events, hostKeyApi, keyApi, settingsApi, tunnelApi, updateApi } from "./api";
import { setLanguage, t } from "./i18n";
import { settingsQueue, type SettingsEdit } from "./settingsQueue";
import { prepareRestart } from "./workspace";
import type {
  AccountView,
  ConnView,
  HostKeyPrompt,
  ProxyInput,
  Settings,
  SettingsInput,
  SshKey,
  Traffic,
  TrafficPoint,
  TunnelView,
  UpdateInfo,
  UpdateRoute,
} from "./types";

// ---------- 提示 ----------

export interface Toast {
  id: number;
  kind: "success" | "error" | "info";
  text: string;
  /** 点击提示时执行，执行后提示消失。 */
  onClick?: () => void;
}

interface ToastCtx {
  success: (text: string, onClick?: () => void) => void;
  error: (e: unknown, onClick?: () => void) => void;
  info: (text: string, onClick?: () => void) => void;
  dismiss: (id: number) => void;
}

/** 弹提示的方法，引用固定不变；提示列表单独放，弹出或消失时只有 Toaster 重新渲染。 */
const ToastContext = createContext<ToastCtx>(null!);
const ToastListContext = createContext<Toast[]>([]);
export const useToast = () => useContext(ToastContext);
export const useToastList = () => useContext(ToastListContext);

function ToastProvider({ children }: { children: ReactNode }) {
  const [toasts, setToasts] = useState<Toast[]>([]);
  const seq = useRef(0);
  const value = useMemo<ToastCtx>(() => {
    const dismiss = (id: number) => setToasts((l) => l.filter((t) => t.id !== id));
    const push = (kind: Toast["kind"], text: string, onClick?: () => void) => {
      const id = ++seq.current;
      setToasts((l) => [...l.slice(-3), { id, kind, text, onClick }]);
      // 可以点击的提示多留一会儿。
      setTimeout(() => dismiss(id), (kind === "error" ? 6000 : 3000) * (onClick ? 2 : 1));
    };
    return {
      dismiss,
      success: (t, onClick) => push("success", t, onClick),
      info: (t, onClick) => push("info", t, onClick),
      error: (e, onClick) => push("error", errorMessage(e), onClick),
    };
  }, []);
  return (
    <ToastContext.Provider value={value}>
      <ToastListContext.Provider value={toasts}>{children}</ToastListContext.Provider>
    </ToastContext.Provider>
  );
}

// ---------- 设置与主题 ----------

interface SettingsCtx {
  settings: Settings | null;
  dark: boolean;
  save: (patch: Partial<SettingsInput> | SettingsEdit) => Promise<void>;
  flushSettings: () => Promise<void>;
  setAutoLaunch: (enable: boolean) => Promise<void>;
  /** 返回保存后的设置。 */
  saveProxy: (input: ProxyInput) => Promise<Settings>;
}

const SettingsContext = createContext<SettingsCtx>(null!);
export const useSettings = () => useContext(SettingsContext);

function useSystemDark() {
  const [dark, setDark] = useState(() => matchMedia("(prefers-color-scheme: dark)").matches);
  useEffect(() => {
    const mq = matchMedia("(prefers-color-scheme: dark)");
    const fn = () => setDark(mq.matches);
    mq.addEventListener("change", fn);
    return () => mq.removeEventListener("change", fn);
  }, []);
  return dark;
}

function SettingsProvider({ children }: { children: ReactNode }) {
  const toast = useToast();
  const [settings, setSettings] = useState<Settings | null>(null);
  const [{ enqueue, flushSettings }] = useState(() => settingsQueue(setSettings));
  const systemDark = useSystemDark();
  const theme = settings?.theme ?? "system";
  const dark = theme === "dark" || (theme === "system" && systemDark);

  useEffect(() => {
    const load = () => enqueue(() => settingsApi.get()).catch(toast.error);
    load();
    return events.onSettingsChanged(load);
  }, [enqueue, toast]);

  useEffect(() => {
    if (settings) setLanguage(settings.language, settings.systemLanguage);
  }, [settings?.language, settings?.systemLanguage]);

  useEffect(() => {
    document.documentElement.classList.toggle("dark", dark);
    document.documentElement.style.colorScheme = dark ? "dark" : "light";
  }, [dark]);

  const save = useCallback(
    async (patch: Partial<SettingsInput> | SettingsEdit) => {
      const edit = typeof patch === "function" ? patch : () => patch;
      await enqueue(async (base) => settingsApi.save(edit(base ?? await settingsApi.get())), edit);
    },
    [enqueue],
  );

  const setAutoLaunch = useCallback(async (enable: boolean) => {
    await enqueue(() => settingsApi.setAutoLaunch(enable));
  }, [enqueue]);

  const saveProxy = useCallback((input: ProxyInput) => enqueue(() => settingsApi.saveProxy(input)), [enqueue]);

  const value = useMemo(
    () => ({ settings, dark, save, flushSettings, setAutoLaunch, saveProxy }),
    [settings, dark, save, flushSettings, setAutoLaunch, saveProxy],
  );
  return <SettingsContext.Provider value={value}>{children}</SettingsContext.Provider>;
}

// ---------- 连接 ----------

interface ConnsCtx {
  conns: ConnView[];
  loaded: boolean;
  refresh: () => Promise<void>;
  /** 本地先调整顺序再提交，拖动时界面不闪动。 */
  reorder: (ids: string[]) => Promise<void>;
  /** 移到另一个分组并调整顺序，同样先改本地。 */
  move: (id: string, group: string, ids: string[]) => Promise<void>;
}

const ConnsContext = createContext<ConnsCtx>(null!);
export const useConns = () => useContext(ConnsContext);

function ConnsProvider({ children }: { children: ReactNode }) {
  const toast = useToast();
  const [conns, setConns] = useState<ConnView[]>([]);
  const [loaded, setLoaded] = useState(false);
  const request = useRef(0);
  const retries = useRef(0);
  const retryTimer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);

  const refresh = useCallback(async () => {
    clearTimeout(retryTimer.current);
    const id = ++request.current;
    try {
      const list = await connApi.list();
      if (id !== request.current) return;
      retries.current = 0;
      setConns(list);
      setLoaded(true);
    } catch (e) {
      if (id !== request.current) return;
      if (retries.current++ < 2) retryTimer.current = setTimeout(refresh, 1000);
      else toast.error(e, () => void refresh());
    }
  }, []);

  useEffect(() => {
    refresh();
    const off = events.onConnChanged(refresh);
    return () => {
      request.current++;
      clearTimeout(retryTimer.current);
      off();
    };
  }, [refresh]);

  const apply = useCallback(
    async (ids: string[], moved: { id: string; group: string } | null, submit: () => Promise<void>) => {
      setConns((list) => {
        const rank = new Map(ids.map((id, i) => [id, i]));
        return list
          .map((c) => (c.id === moved?.id ? { ...c, group: moved.group } : c))
          .sort((a, b) => (rank.get(a.id) ?? Infinity) - (rank.get(b.id) ?? Infinity));
      });
      try {
        await submit();
      } catch (e) {
        toast.error(e);
        refresh();
      }
    },
    [refresh],
  );

  const reorder = useCallback((ids: string[]) => apply(ids, null, () => connApi.reorder(ids)), [apply]);
  const move = useCallback(
    (id: string, group: string, ids: string[]) => apply(ids, { id, group }, () => connApi.move(id, group, ids)),
    [apply],
  );

  const value = useMemo(() => ({ conns, loaded, refresh, reorder, move }), [conns, loaded, refresh, reorder, move]);
  return <ConnsContext.Provider value={value}>{children}</ConnsContext.Provider>;
}

// ---------- 密钥管理 ----------

interface KeysCtx {
  keys: SshKey[];
  refresh: () => Promise<void>;
}

const KeysContext = createContext<KeysCtx>(null!);
export const useKeys = () => useContext(KeysContext);

function KeysProvider({ children }: { children: ReactNode }) {
  const toast = useToast();
  const [keys, setKeys] = useState<SshKey[]>([]);
  const refresh = useCallback(async () => {
    try {
      setKeys(await keyApi.list());
    } catch (e) {
      toast.error(e);
    }
  }, []);
  useEffect(() => {
    refresh();
    return events.onKeysChanged(refresh);
  }, [refresh]);
  const value = useMemo(() => ({ keys, refresh }), [keys, refresh]);
  return <KeysContext.Provider value={value}>{children}</KeysContext.Provider>;
}

// ---------- 登录用户 ----------

interface AccountsCtx {
  accounts: AccountView[];
  refresh: () => Promise<void>;
}

const AccountsContext = createContext<AccountsCtx>(null!);
export const useAccounts = () => useContext(AccountsContext);

function AccountsProvider({ children }: { children: ReactNode }) {
  const toast = useToast();
  const [accounts, setAccounts] = useState<AccountView[]>([]);
  const refresh = useCallback(async () => {
    try {
      setAccounts(await accountApi.list());
    } catch (e) {
      toast.error(e);
    }
  }, []);
  useEffect(() => {
    refresh();
    return events.onAccountsChanged(refresh);
  }, [refresh]);
  const value = useMemo(() => ({ accounts, refresh }), [accounts, refresh]);
  return <AccountsContext.Provider value={value}>{children}</AccountsContext.Provider>;
}

// ---------- 隧道 ----------

/** 隧道窗口的打开状态；newForConn 表示打开后直接新建一条经由这个连接的隧道。 */
export interface TunnelsDialogState {
  open: boolean;
  newForConn?: string;
}

interface TunnelsCtx {
  tunnels: TunnelView[];
  loaded: boolean;
  refresh: () => Promise<void>;
  /** 本地先调整顺序再提交，拖动时界面不闪动。 */
  reorder: (ids: string[]) => Promise<void>;
  dialog: TunnelsDialogState;
  openDialog: (newForConn?: string) => void;
  closeDialog: () => void;
}

const TunnelsContext = createContext<TunnelsCtx>(null!);
export const useTunnels = () => useContext(TunnelsContext);

/** 隧道列表和状态，顶栏的隧道按钮也要用，所以一直挂着；流量另见 TrafficProvider。 */
function TunnelsProvider({ children }: { children: ReactNode }) {
  const toast = useToast();
  const [tunnels, setTunnels] = useState<TunnelView[]>([]);
  const [loaded, setLoaded] = useState(false);
  const [dialog, setDialog] = useState<TunnelsDialogState>({ open: false });
  const openDialog = useCallback((newForConn?: string) => setDialog({ open: true, newForConn }), []);
  const closeDialog = useCallback(() => setDialog({ open: false }), []);

  const refresh = useCallback(async () => {
    try {
      setTunnels(await tunnelApi.list());
    } catch (e) {
      toast.error(e);
    } finally {
      setLoaded(true);
    }
  }, []);

  useEffect(() => {
    refresh();
    const offs = [
      events.onTunnelChanged(refresh),
      events.onTunnelStatus((s) => setTunnels((list) => list.map((x) => (x.id === s.tunnelId ? { ...x, status: s } : x)))),
    ];
    return () => offs.forEach((f) => f());
  }, [refresh]);

  const reorder = useCallback(
    async (ids: string[]) => {
      setTunnels((list) => ids.map((id) => list.find((x) => x.id === id)!).filter(Boolean));
      try {
        await tunnelApi.reorder(ids);
      } catch (e) {
        toast.error(e);
        refresh();
      }
    },
    [refresh],
  );

  const value = useMemo(
    () => ({ tunnels, loaded, refresh, reorder, dialog, openDialog, closeDialog }),
    [tunnels, loaded, refresh, reorder, dialog, openDialog, closeDialog],
  );
  return <TunnelsContext.Provider value={value}>{children}</TunnelsContext.Provider>;
}

const openConnListeners = new Set<(id: string) => void>();

/** 打开这个连接的标签并切回终端页（例如隧道卡片的“打开终端”），由终端页处理。 */
export const requestOpenConn = (id: string) => openConnListeners.forEach((f) => f(id));

export function onOpenConnRequest(fn: (id: string) => void) {
  openConnListeners.add(fn);
  return () => {
    openConnListeners.delete(fn);
  };
}

// ---------- 隧道流量 ----------

/** 与后端 service/traffic.rs 的 HISTORY_SIZE 一致。 */
export const HISTORY_SIZE = 90;

interface TrafficCtx {
  current: Traffic | null;
  history: TrafficPoint[];
}

const TrafficContext = createContext<TrafficCtx>({ current: null, history: [] });
export const useTraffic = () => useContext(TrafficContext);

/** 实时流量，只在隧道窗口里挂载：打开时先拉一次最近 90 秒，之后跟着每秒的事件更新。 */
export function TrafficProvider({ children }: { children: ReactNode }) {
  const [state, setState] = useState<TrafficCtx>({ current: null, history: [] });
  useEffect(() => {
    Promise.all([tunnelApi.traffic(), tunnelApi.trafficHistory()])
      .then(([c, h]) =>
        setState((s) => {
          const last = h.length ? h[h.length - 1].t : 0;
          return { current: s.current ?? c, history: [...h, ...s.history.filter((p) => p.t > last)].slice(-HISTORY_SIZE) };
        }),
      )
      .catch(() => {});
    return events.onTunnelTraffic((tr) => {
      const sampled = tr.time ? Date.parse(tr.time) : NaN;
      const t = Number.isFinite(sampled) ? sampled : Date.now();
      setState((s) => ({
        current: tr,
        history: [...s.history.filter((p) => p.t > t - HISTORY_SIZE * 1000 && p.t < t), { t, up: tr.up, down: tr.down }].slice(-HISTORY_SIZE),
      }));
    });
  }, []);
  return <TrafficContext.Provider value={state}>{children}</TrafficContext.Provider>;
}

// ---------- 主机指纹确认 ----------

interface HostKeyCtx {
  prompts: HostKeyPrompt[];
  answer: (p: HostKeyPrompt, accept: boolean) => Promise<void>;
}

const HostKeyContext = createContext<HostKeyCtx>(null!);
export const useHostKeys = () => useContext(HostKeyContext);

function HostKeyProvider({ children }: { children: ReactNode }) {
  const toast = useToast();
  const [prompts, setPrompts] = useState<HostKeyPrompt[]>([]);
  useEffect(() => {
    hostKeyApi
      .pending()
      .then((l) => setPrompts((cur) => merge(cur, l)))
      .catch(() => {});
    const offPrompt = events.onHostKey((p) => setPrompts((cur) => merge(cur, [p])));
    const offDone = events.onHostKeyDone((id) => setPrompts((cur) => cur.filter((p) => p.requestId !== id)));
    return () => {
      offPrompt();
      offDone();
    };
  }, []);
  const answer = useCallback(async (p: HostKeyPrompt, accept: boolean) => {
    setPrompts((cur) => cur.filter((x) => x.requestId !== p.requestId));
    try {
      await hostKeyApi.answer(p.requestId, accept);
    } catch (e) {
      toast.error(e);
    }
  }, []);
  const value = useMemo(() => ({ prompts, answer }), [prompts, answer]);
  return <HostKeyContext.Provider value={value}>{children}</HostKeyContext.Provider>;
}

function merge(cur: HostKeyPrompt[], add: HostKeyPrompt[]) {
  const ids = new Set(cur.map((p) => p.requestId));
  return [...cur, ...add.filter((p) => !ids.has(p.requestId))];
}

// ---------- 版本更新 ----------

interface UpdateCtx {
  info: UpdateInfo | null;
  checking: boolean;
  /** 主动检查，结果用提示告知。route 为空时直接访问。 */
  check: (route?: UpdateRoute) => Promise<void>;
  installing: boolean;
  /** 下载进度百分比，大小未知时为 null，收到安装事件才进入安装阶段。 */
  progress: number | null | "installing";
  install: (route?: UpdateRoute) => Promise<void>;
  /** 更新窗口（新版本的更新内容和更新按钮） */
  dialogOpen: boolean;
  setDialogOpen: (open: boolean) => void;
  /** 最近一次经跳板机检查或更新时选的连接 ID，没选过时为空。 */
  lastJump: string | null;
}

const UpdateContext = createContext<UpdateCtx>(null!);
export const useUpdate = () => useContext(UpdateContext);

const LAST_JUMP_KEY = "update.lastJump";

function UpdateProvider({ children }: { children: ReactNode }) {
  const toast = useToast();
  const [info, setInfo] = useState<UpdateInfo | null>(null);
  const [checking, setChecking] = useState(false);
  const [dialogOpen, setDialogOpen] = useState(false);
  const [lastJump, setLastJump] = useState(() => localStorage.getItem(LAST_JUMP_KEY));
  const remember = useCallback((via?: string) => {
    if (!via) return;
    localStorage.setItem(LAST_JUMP_KEY, via);
    setLastJump(via);
  }, []);
  // 选过的服务器被删除后不再记住它。
  const { conns, loaded } = useConns();
  useEffect(() => {
    if (!loaded || !lastJump || conns.some((c) => c.id === lastJump)) return;
    localStorage.removeItem(LAST_JUMP_KEY);
    setLastJump(null);
  }, [conns, loaded, lastJump]);
  const seen = useRef<string | undefined>(undefined);
  const manual = useRef(false);

  // 托盘点“发现新版本”时打开更新窗口：主窗口新建时在加载后取请求，已打开时收到事件再取。
  useEffect(() => {
    const take = () =>
      updateApi
        .takeOpenRequest()
        .then((yes) => yes && setDialogOpen(true))
        .catch(() => {});
    take();
    return events.onUpdateOpen(take);
  }, []);

  useEffect(() => {
    updateApi
      .status()
      .then((u) => {
        seen.current = u.latest;
        setInfo(u);
      })
      .catch(() => {});
    // 后台定时检查发现新版本时提示一次，主动检查的结果由 check 自己提示。
    return events.onUpdate((u) => {
      if (!manual.current && u.hasUpdate && u.latest !== seen.current) toast.info(t("update.found", { version: u.latest ?? "" }));
      seen.current = u.latest;
      setInfo(u);
    });
  }, []);

  const check = useCallback(async (route?: UpdateRoute) => {
    remember(route?.via);
    manual.current = true;
    setChecking(true);
    try {
      const u = await updateApi.check(route);
      setInfo(u);
      if (u.hasUpdate) setDialogOpen(true);
      else toast.success(t("update.upToDate"));
    } catch (e) {
      toast.error(e);
    } finally {
      manual.current = false;
      setChecking(false);
    }
  }, []);

  const [installing, setInstalling] = useState(false);
  const [progress, setProgress] = useState<UpdateCtx["progress"]>(null);
  useEffect(() => events.onUpdateProgress((p) => setProgress(
    p.installing ? "installing" : p.total ? Math.min(100, Math.floor((p.downloaded / p.total) * 100)) : null,
  )), []);

  const install = useCallback(async (route?: UpdateRoute) => {
    try {
      if (!(await prepareRestart())) return;
      remember(route?.via);
      setInstalling(true);
      setProgress(null);
      await updateApi.install(route);
    } catch (e) {
      toast.error(e);
    } finally {
      setInstalling(false);
      setProgress(null);
    }
  }, []);

  const value = useMemo(
    () => ({ info, checking, check, installing, progress, install, dialogOpen, setDialogOpen, lastJump }),
    [info, checking, check, installing, progress, install, dialogOpen, lastJump],
  );
  return <UpdateContext.Provider value={value}>{children}</UpdateContext.Provider>;
}

export function AppProvider({ children }: { children: ReactNode }) {
  return (
    <ToastProvider>
      <SettingsProvider>
        <ConnsProvider>
          <KeysProvider>
            <AccountsProvider>
              <UpdateProvider>
                <TunnelsProvider>
                  <HostKeyProvider>{children}</HostKeyProvider>
                </TunnelsProvider>
              </UpdateProvider>
            </AccountsProvider>
          </KeysProvider>
        </ConnsProvider>
      </SettingsProvider>
    </ToastProvider>
  );
}
