import { Activity, Container, CopyPlus, FolderOpen, Monitor, PlugZap, SquareTerminal, X, type LucideIcon } from "lucide-react";
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import ConnList from "../components/ConnList";
import DockerLogs from "../components/DockerLogs";
import DockerManager from "../components/DockerManager";
import DockerPanel from "../components/DockerPanel";
import DockerRecreate, { resultOf } from "../components/DockerRecreate";
import FileLogs from "../components/FileLogs";
import { LOGS_HEIGHT } from "../components/LogDock";
import ModeLayout from "../components/ModeLayout";
import MonitorPanel from "../components/MonitorPanel";
import QuickConnect from "../components/QuickConnect";
import RdpView from "../components/RdpView";
import { useStoredSize } from "../components/Resizer";
import SftpPanel from "../components/SftpPanel";
import SidePanel from "../components/SidePanel";
import TabBar, { type TabStatus } from "../components/TabBar";
import TerminalView from "../components/TerminalView";
import { Button, Confirm, cx, Empty, IconButton, type MenuItem } from "../components/ui";
import { dockerApi, events, workspaceApi } from "../lib/api";
import { removeTabTransfers } from "../lib/dockerTransfer";
import { findTask, recreateTarget, removeTabTasks, removeTask, type RecreateTarget, type RecreateTask } from "../lib/dockerRecreate";
import { defaultTab, isIncognito } from "../lib/format";
import { useI18n } from "../lib/i18n";
import { onOpenConnRequest, useConns, useSettings, useToast } from "../lib/store";
import { layoutWriter, prepareClose, registerRestartGuard } from "../lib/workspace";
import type { ConnView, ContainerInfo, DockerInfo, FileEntry, PanelMode, PanelPosition, TabKind } from "../lib/types";
import type { MessageKey } from "../locales/zh-CN";

/** 与后端 service/workspace.rs 的 MAX_RECENT 一致。 */
const MAX_RECENT = 20;
/** 侧栏显示服务器状态、SFTP、容器还是隐藏，默认显示服务器状态。 */
const PANEL_KEY = "panel.mode";
/** 侧栏在右侧还是下方，默认右侧。 */
const POSITION_KEY = "panel.position";

/** 只记住是否隐藏；显示时启动后总是先显示服务器状态，服务器上的 Docker 可能已经不能用了。 */
const loadPanel = (): PanelMode | null => (localStorage.getItem(PANEL_KEY) === "none" ? null : "monitor");

interface Tab {
  key: string;
  kind: TabKind;
  connId: string;
  /** 打开时的连接名，连接被删除后仍用它显示。 */
  name: string;
  /** 同一连接同一类标签的第几个，从 1 开始。 */
  seq: number;
  status: TabStatus;
  /** 侧栏 SFTP 排队中和传输中的任务数。 */
  busy: number;
  /** 侧栏里打开过 SFTP；之后一直保留到标签关闭，切换或隐藏侧栏不会中断传输。 */
  sftp: boolean;
  /** shell 最近报告的当前目录，侧栏 SFTP 跟随终端时使用。 */
  cwd?: string;
  /** 连上后检测到服务器上可以使用 Docker；没有安装、没有权限等不可用时为空，不显示容器按钮。 */
  docker?: DockerInfo;
  /** 在终端下方查看的日志：容器或 SFTP 上的文件，同一时间只有一个；断线期间保留，重连后接着显示。 */
  logs?: { kind: "docker"; id: string; name: string } | { kind: "file"; path: string; name: string };
  /** 侧栏 SFTP 面板当前的 ID，文件日志用它读取；断开期间为空。 */
  sftpPanel?: string;
}

interface TabHandlers {
  onStatus: (s: TabStatus) => void;
  onCwd: (path: string) => void;
  onBusy: (n: number) => void;
  onSftpPanel: (id: string | null) => void;
  onViewLog: (e: FileEntry) => void;
  onRunner: (run: ((command: string) => boolean) | null) => void;
  onRunCommand: (command: string) => boolean;
}

const needsConfirm = (x: Tab) => x.status === "connected" || x.busy > 0;

const TAB_ICONS: Record<TabKind, LucideIcon> = { term: SquareTerminal, rdp: Monitor };

const CLOSE_TITLE: Record<TabKind, MessageKey> = { term: "terminal.closeTitle", rdp: "rdp.closeTitle" };

function TabIcon({ kind, size, className }: { kind: TabKind; size: number; className?: string }) {
  const Icon = TAB_ICONS[kind];
  return <Icon size={size} className={className} />;
}

export default function Terminal({
  visible,
  quickConnect,
  onQuickConnectClose,
  onShow,
}: {
  /** 终端页正在显示；打开设置时为 false，标签按切到后台处理。 */
  visible: boolean;
  quickConnect: boolean;
  onQuickConnectClose: () => void;
  /** 从快速连接打开标签后切回终端页。 */
  onShow: () => void;
}) {
  const { t, tx } = useI18n();
  const { settings, flushSettings } = useSettings();
  const { conns, loaded } = useConns();
  const [tabs, setTabs] = useState<Tab[]>([]);
  const [active, setActive] = useState<string | null>(null);
  const [closing, setClosing] = useState<Tab[]>([]);
  const [recent, setRecent] = useState<string[]>([]);
  const [restored, setRestored] = useState(false);
  const [restoreAttempt, setRestoreAttempt] = useState(0);
  const [writer] = useState(layoutWriter);
  const [prompt, setPrompt] = useState<{ count: number; answer: (ok: boolean) => void } | null>(null);
  const [panel, setPanel] = useState(loadPanel);
  const seq = useRef(0);
  const toast = useToast();
  /** 更换镜像弹窗对应的标签和容器（或 compose 服务）。 */
  const [recreate, setRecreate] = useState<RecreateTarget | null>(null);
  const recreateRef = useRef(recreate);
  recreateRef.current = recreate;
  /** 打开着容器管理窗口的标签。 */
  const [manage, setManage] = useState<string | null>(null);

  const [position, setPosition] = useState<PanelPosition>(() =>
    localStorage.getItem(POSITION_KEY) === "bottom" ? "bottom" : "right",
  );
  const [logsHeight, setLogsHeight, commitLogsHeight] = useStoredSize(LOGS_HEIGHT);

  const showPanel = (v: PanelMode | null) => {
    setPanel(v);
    localStorage.setItem(PANEL_KEY, v ?? "none");
  };
  const togglePanel = (v: PanelMode) => showPanel(panel === v ? null : v);
  /** 进入服务器时侧栏统一先显示服务器状态；隐藏着的保持隐藏。 */
  const enterServer = (kind: TabKind) => {
    if (kind === "term" && panel && panel !== "monitor") showPanel("monitor");
  };
  const movePanel = (p: PanelPosition) => {
    setPosition(p);
    localStorage.setItem(POSITION_KEY, p);
  };

  const names = useMemo(() => new Map(conns.map((c) => [c.id, c.name])), [conns]);
  const production = useMemo(() => new Set(conns.filter((c) => c.production).map((c) => c.id)), [conns]);
  const incognito = useMemo(() => new Set(conns.filter(isIncognito).map((c) => c.id)), [conns]);
  const connById = useMemo(() => new Map<string, ConnView>(conns.map((c) => [c.id, c])), [conns]);
  const rdpOf = (id: string) => {
    const c = connById.get(id);
    return c?.kind === "rdp" ? c : undefined;
  };
  const title = (tab: Tab) => {
    const name = names.get(tab.connId) ?? tab.name;
    return tab.seq > 1 ? `${name} (${tab.seq})` : name;
  };
  const current = tabs.find((x) => x.key === active);
  /** 侧栏跟随的终端标签；当前是远程桌面或未连接的标签时不显示侧栏。 */
  const panelTab = current?.kind === "term" && current.status !== "idle" ? current : undefined;

  const nextSeq = (list: Tab[], connId: string, kind: TabKind) =>
    Math.max(0, ...list.filter((x) => x.connId === connId && x.kind === kind).map((x) => x.seq)) + 1;

  const touch = (connId: string) => {
    setRecent((r) => [connId, ...r.filter((id) => id !== connId)].slice(0, MAX_RECENT));
    workspaceApi.touch(connId).catch(() => {});
  };

  // 恢复上次打开的标签，只显示不连接；连接已被删除的标签直接丢掉。
  useEffect(() => {
    if (!loaded || restored) return;
    let cancelled = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    workspaceApi
      .get()
      .then((ws) => {
        if (cancelled) return;
        const byId = new Map(conns.map((c) => [c.id, c]));
        const list: Tab[] = [];
        let activeKey: string | undefined;
        ws.tabs.forEach((w, i) => {
          const c = byId.get(w.connId);
          if (!c || w.kind === "sftp") return;
          const key = `t${++seq.current}`;
          const kind = w.kind;
          list.push({ key, kind, connId: c.id, name: c.name, seq: nextSeq(list, c.id, kind), status: "idle", busy: 0, sftp: false });
          if (i === ws.active) activeKey = key;
        });
        setRecent(ws.recent);
        if (list.length) {
          setTabs((cur) => [...list, ...cur]);
          setActive((cur) => cur ?? activeKey ?? list[0].key);
        }
        setRestored(true);
      })
      .catch((e) => {
        if (cancelled) return;
        const retry = () => setRestoreAttempt((i) => i + 1);
        if (restoreAttempt < 2) timer = setTimeout(retry, 1000);
        else toast.error(e, retry);
      });
    return () => {
      cancelled = true;
      clearTimeout(timer);
    };
  }, [loaded, restored, conns, restoreAttempt, toast]);

  // 标签的组成、顺序或当前标签变化时保存，下次启动时恢复。
  const layout = useMemo(() => tabs.map((x) => `${x.key}:${x.kind}:${x.connId}`).join(","), [tabs]);
  useLayoutEffect(() => {
    if (!restored) return;
    const i = tabs.findIndex((x) => x.key === active);
    const snapshot = tabs.map(({ connId, kind }) => ({ connId, kind }));
    writer.schedule(() => workspaceApi.saveTabs(snapshot, i >= 0 ? i : null));
    const timer = setTimeout(() => writer.flush().catch(toast.error), 300);
    return () => clearTimeout(timer);
  }, [restored, layout, active, writer, toast]);

  const open = (c: { id: string; name: string }, kind: TabKind) => {
    const key = `t${++seq.current}`;
    setTabs((list) => [...list, { key, kind, connId: c.id, name: c.name, seq: nextSeq(list, c.id, kind), status: "connecting", busy: 0, sftp: false }]);
    setActive(key);
    touch(c.id);
    enterServer(kind);
  };

  // 托盘菜单里点击最近连接：打开终端标签并切回终端页。
  const trayOpen = useRef((_id: string) => {});
  trayOpen.current = (id) => {
    const c = conns.find((x) => x.id === id);
    if (!c) return;
    open(c, defaultTab(c));
    onShow();
  };
  useEffect(() => {
    if (!restored) return;
    let queue = Promise.resolve();
    return events.onTrayOpen(() => {
      queue = queue.then(async () => {
        const ids = await workspaceApi.takeOpens();
        ids.forEach((id) => trayOpen.current(id));
      }).catch(toast.error);
    });
  }, [restored, toast]);
  useEffect(() => onOpenConnRequest((id) => trayOpen.current(id)), []);

  const connect = (tab: Tab) => {
    update(tab.key, { status: "connecting" });
    touch(tab.connId);
    enterServer(tab.kind);
  };

  const remove = (keys: string[]) => {
    const gone = new Set(keys);
    keys.forEach((k) => {
      handlerCache.current.delete(k);
      dockerGen.current.delete(k);
      removeTabTasks(k);
      removeTabTransfers(k);
    });
    if (recreate && gone.has(recreate.tabKey)) setRecreate(null);
    if (manage && gone.has(manage)) setManage(null);
    setTabs((list) => list.filter((x) => !gone.has(x.key)));
    if (active && gone.has(active)) {
      // 优先切到右边最近的剩余标签，没有时切到左边的。
      const i = tabs.findIndex((x) => x.key === active);
      const next = tabs.slice(i + 1).find((x) => !gone.has(x.key)) ?? tabs.slice(0, i).reverse().find((x) => !gone.has(x.key));
      setActive(next?.key ?? null);
    }
  };

  const askClose = (keys: string[]) => {
    const list = tabs.filter((x) => keys.includes(x.key));
    if (list.some(needsConfirm)) setClosing(list);
    else remove(keys);
  };

  // 没有字段变化时返回原数组，shell 每次报告相同目录不会重新渲染整个终端页。
  const update = useCallback(
    (key: string, patch: Partial<Pick<Tab, "status" | "busy" | "sftp" | "cwd" | "docker" | "logs" | "sftpPanel">>) =>
      setTabs((list) => {
        const i = list.findIndex((x) => x.key === key);
        const x = list[i];
        if (!x || !Object.entries(patch).some(([k, v]) => x[k as keyof Tab] !== v)) return list;
        const next = [...list];
        next[i] = { ...x, ...patch };
        return next;
      }),
    [],
  );

  const tabsRef = useRef(tabs);
  tabsRef.current = tabs;

  useEffect(() => {
    const ask = (count: number) => new Promise<boolean>((answer) => setPrompt({ count, answer }));
    const prepare = () => {
      const count = tabsRef.current.reduce((sum, tab) => sum + tab.busy, 0);
      return prepareClose(workspaceApi.show, count ? () => ask(count) : null, async () => {
        await flushSettings();
        try {
          await writer.flush();
        } catch (e) {
          await workspaceApi.show();
          if (!(await ask(0))) throw e;
        }
      });
    };
    const unregister = registerRestartGuard(prepare);
    const off = events.onWorkspaceClose(async (action) => {
      try {
        if (await prepare()) await workspaceApi.finishClose(action);
      } catch (e) {
        toast.error(e);
      }
    }, () => workspaceApi.closeReady().catch(toast.error));
    return () => { unregister(); off(); };
  }, [writer, flushSettings, toast]);

  // 终端连上后检测服务器上能不能用 Docker，断开后清掉，重连后重新检测；过期的检测结果丢弃。
  const dockerGen = useRef(new Map<string, number>());
  const detectDocker = (key: string, connected: boolean) => {
    const gen = (dockerGen.current.get(key) ?? 0) + 1;
    dockerGen.current.set(key, gen);
    if (!connected) {
      update(key, { docker: undefined });
      return;
    }
    const tab = tabsRef.current.find((x) => x.key === key);
    if (tab?.kind !== "term") return;
    dockerApi.detect(tab.connId).then(
      (st) => {
        if (dockerGen.current.get(key) === gen && st.state === "ok") update(key, { docker: { version: st.version, sudo: st.sudo } });
      },
      () => {},
    );
  };

  /** 各终端标签在终端里执行命令的函数，侧栏 SFTP 的 Docker 构建用它。 */
  const runners = useRef(new Map<string, (command: string) => boolean>());
  // 每个标签的回调只创建一次，配合 memo 的视图组件，props 不变时不重新渲染。
  const handlerCache = useRef(new Map<string, TabHandlers>());
  const handlers = (key: string) => {
    let h = handlerCache.current.get(key);
    if (!h) {
      h = {
        onStatus: (s) => {
          update(key, { status: s });
          detectDocker(key, s === "connected");
        },
        onCwd: (p) => update(key, { cwd: p }),
        onBusy: (n) => update(key, { busy: n }),
        onSftpPanel: (id) => update(key, { sftpPanel: id ?? undefined }),
        onViewLog: (e) => {
          const cur = tabsRef.current.find((x) => x.key === key)?.logs;
          if (cur?.kind !== "file" || cur.path !== e.path) update(key, { logs: { kind: "file", path: e.path, name: e.name } });
        },
        onRunner: (run) => {
          if (run) runners.current.set(key, run);
          else runners.current.delete(key);
        },
        onRunCommand: (command) => runners.current.get(key)?.(command) ?? false,
      };
      handlerCache.current.set(key, h);
    }
    return h;
  };

  /** 打开更换镜像的弹窗，compose 为 true 时（Compose 页）改配置文件；不是查看时丢掉上次已结束的任务，重新开始确认。 */
  const openRecreate = (tabKey: string, c: ContainerInfo, view: boolean, compose?: boolean) => {
    const target = recreateTarget(tabKey, c, compose);
    if (!view && findTask(tabKey, target.id)?.end) removeTask(tabKey, target.id);
    setRecreate(target);
  };

  /** 更换结束时弹出通知，点击通知切到那个标签重新打开弹窗；弹窗正开着时不用通知。 */
  const onRecreateEnd = useCallback((task: RecreateTask) => {
    const open = recreateRef.current;
    if (open?.tabKey === task.tabKey && open.id === task.container) return;
    const result = resultOf(task);
    if (!result) return;
    const text = t("recreate.toast", { name: task.name, result: result.text });
    const reopen = () => {
      if (!findTask(task.tabKey, task.container)) return;
      setActive(task.tabKey);
      setRecreate({ tabKey: task.tabKey, id: task.container, name: task.name });
    };
    if (result.tone === "ok") toast.success(text, reopen);
    else if (task.end?.type === "cancelled") toast.info(text, reopen);
    else toast.error(text, reopen);
  }, []);

  // 终端连上后才打开侧栏的 SFTP，复用终端的连接，不会单独再认证一次。
  useEffect(() => {
    if (panel === "sftp" && panelTab?.status === "connected" && !panelTab.sftp) update(panelTab.key, { sftp: true });
  }, [panel, panelTab?.key, panelTab?.status]);

  const reorder = (keys: string[]) =>
    setTabs((list) => {
      const rank = new Map(keys.map((k, i) => [k, i]));
      return [...list].sort((a, b) => (rank.get(a.key) ?? Infinity) - (rank.get(b.key) ?? Infinity));
    });

  const tabMenu = (key: string): MenuItem[] => {
    const i = tabs.findIndex((x) => x.key === key);
    const tab = tabs[i];
    if (!tab) return [];
    return [
      {
        label: t("terminal.duplicateTab"),
        icon: <CopyPlus size={14} />,
        disabled: !names.has(tab.connId),
        onClick: () => open({ id: tab.connId, name: names.get(tab.connId) ?? tab.name }, tab.kind),
      },
      { label: t("terminal.closeTab"), icon: <X size={14} />, divider: true, onClick: () => askClose([key]) },
      {
        label: t("terminal.closeOthers"),
        disabled: tabs.length < 2,
        onClick: () => askClose(tabs.filter((x) => x.key !== key).map((x) => x.key)),
      },
      {
        label: t("terminal.closeRight"),
        disabled: i === tabs.length - 1,
        onClick: () => askClose(tabs.slice(i + 1).map((x) => x.key)),
      },
    ];
  };

  const recreateTab = recreate ? tabs.find((x) => x.key === recreate.tabKey) : undefined;
  const manageTab = manage ? tabs.find((x) => x.key === manage) : undefined;
  // 断开或 Docker 不可用时关掉管理窗口，重连后不会自己再弹出来。
  useEffect(() => {
    if (manage && !manageTab?.docker) setManage(null);
  }, [manage, manageTab?.docker]);
  const closeOne = closing.length === 1 ? closing[0] : null;
  const closeName = <span className="font-medium text-ink">{closeOne && title(closeOne)}</span>;

  return (
    <>
      <ModeLayout
        list={
          <ConnList
            title={t("terminal.connections")}
            emptyDesc={t("conn.emptyDesc.terminal")}
            activeKey={active}
            activeConnId={current?.connId}
            onOpen={(c) => open(c, defaultTab(c))}
          />
        }
        icon={SquareTerminal}
        mainTitle={t("terminal.emptyTitle")}
        mainDesc={t("terminal.emptyDesc")}
      >
        {tabs.length > 0 && settings && (
          <>
            <TabBar
              tabs={tabs.map((x) => ({
                key: x.key,
                title: title(x),
                status: x.status,
                danger: production.has(x.connId),
                incognito: incognito.has(x.connId),
                icon: x.kind === "term" ? undefined : <TabIcon kind={x.kind} size={13} className="shrink-0" />,
              }))}
              active={active}
              onSelect={setActive}
              onClose={(key) => askClose([key])}
              onReorder={reorder}
              menu={tabMenu}
              actions={
                current?.kind === "term" && (
                  <>
                    <IconButton
                      label={t(panel === "monitor" ? "monitor.hide" : "monitor.show")}
                      size="sm"
                      className={cx(panel === "monitor" && "bg-accent/12 text-accent")}
                      onClick={() => togglePanel("monitor")}
                    >
                      <Activity size={15} />
                    </IconButton>
                    <IconButton
                      label={t(panel === "sftp" ? "sftp.hide" : "sftp.show")}
                      size="sm"
                      className={cx(panel === "sftp" && "bg-accent/12 text-accent")}
                      onClick={() => togglePanel("sftp")}
                    >
                      <FolderOpen size={15} />
                    </IconButton>
                    {current.docker && (
                      <IconButton
                        label={t(panel === "docker" ? "docker.hide" : "docker.show")}
                        size="sm"
                        className={cx(panel === "docker" && "bg-accent/12 text-accent")}
                        onClick={() => togglePanel("docker")}
                      >
                        <Container size={15} />
                      </IconButton>
                    )}
                  </>
                )
              }
            />
            <div className={cx("flex min-h-0 flex-1", position === "bottom" && "flex-col")}>
              <div className="flex min-h-0 min-w-0 flex-1 flex-col">
                {tabs.map((x) => (
                  <div key={x.key} className={cx("flex min-h-0 flex-1 flex-col", x.key !== active && "hidden")}>
                    {x.status === "idle" ? (
                      <div className="flex flex-1 flex-col justify-center overflow-y-auto px-6">
                        <Empty
                          icon={<TabIcon kind={x.kind} size={22} />}
                          title={title(x)}
                          desc={t("terminal.idleDesc")}
                          action={
                            <Button variant="primary" icon={<PlugZap size={14} />} onClick={() => connect(x)}>
                              {t("terminal.connect")}
                            </Button>
                          }
                        />
                      </div>
                    ) : x.kind === "term" ? (
                      <TerminalView
                        connId={x.connId}
                        name={title(x)}
                        active={visible && x.key === active}
                        production={production.has(x.connId)}
                        incognito={incognito.has(x.connId)}
                        onStatus={handlers(x.key).onStatus}
                        onCwd={handlers(x.key).onCwd}
                        onRunner={handlers(x.key).onRunner}
                      />
                    ) : (
                      <RdpView
                        connId={x.connId}
                        name={title(x)}
                        active={visible && x.key === active}
                        fit={rdpOf(x.connId)?.resolution !== "fixed"}
                        clipboard={rdpOf(x.connId)?.clipboard ?? true}
                        shareDir={rdpOf(x.connId)?.shareDir ?? ""}
                        onStatus={handlers(x.key).onStatus}
                      />
                    )}
                  </div>
                ))}
                {tabs.map((x) =>
                  x.logs?.kind === "docker" && x.docker ? (
                    <DockerLogs
                      key={`${x.key}:${x.logs.id}`}
                      connId={x.connId}
                      sudo={x.docker.sudo}
                      container={x.logs.id}
                      name={x.logs.name}
                      active={x.key === active}
                      height={logsHeight}
                      onResize={setLogsHeight}
                      onCommit={commitLogsHeight}
                      onClose={() => update(x.key, { logs: undefined })}
                    />
                  ) : x.logs?.kind === "file" && x.sftp ? (
                    <FileLogs
                      key={`${x.key}:${x.sftpPanel}:${x.logs.path}`}
                      panelId={x.sftpPanel}
                      path={x.logs.path}
                      name={x.logs.name}
                      active={x.key === active}
                      height={logsHeight}
                      onResize={setLogsHeight}
                      onCommit={commitLogsHeight}
                      onClose={() => update(x.key, { logs: undefined })}
                    />
                  ) : null,
                )}
              </div>
              <SidePanel
                mode={panel ?? "monitor"}
                visible={!!panel && !!panelTab && (panel !== "docker" || !!panelTab.docker)}
                position={position}
                onPosition={movePanel}
                onClose={() => showPanel(null)}
              >
                {panel === "monitor" && panelTab && (
                  <MonitorPanel key={panelTab.key} connId={panelTab.connId} connected={panelTab.status === "connected"} />
                )}
                {panel === "docker" && panelTab?.docker && (
                  <DockerPanel
                    key={panelTab.key}
                    tabKey={panelTab.key}
                    connId={panelTab.connId}
                    connName={title(panelTab)}
                    production={production.has(panelTab.connId)}
                    docker={panelTab.docker}
                    selected={panelTab.logs?.kind === "docker" ? panelTab.logs.id : undefined}
                    onSelect={(c) => update(panelTab.key, { logs: c ? { kind: "docker", id: c.id, name: c.name } : undefined })}
                    onRecreate={(c, view) => openRecreate(panelTab.key, c, view)}
                    onManage={() => setManage(panelTab.key)}
                  />
                )}
                {panel === "sftp" && panelTab && !panelTab.sftp && (
                  <div className="px-4 py-6 text-center text-xs text-muted">{t("sftp.waiting")}</div>
                )}
                {tabs
                  .filter((x) => x.sftp)
                  .map((x) => (
                    <div key={x.key} className={cx("flex min-h-0 flex-1 flex-col", (panel !== "sftp" || x.key !== panelTab?.key) && "hidden")}>
                      <SftpPanel
                        connId={x.connId}
                        name={title(x)}
                        active={panel === "sftp" && x.key === panelTab?.key}
                        termCwd={x.cwd}
                        onBusy={handlers(x.key).onBusy}
                        onPanel={handlers(x.key).onSftpPanel}
                        onViewLog={handlers(x.key).onViewLog}
                        dockerSudo={!!x.docker?.sudo}
                        onRunCommand={handlers(x.key).onRunCommand}
                      />
                    </div>
                  ))}
              </SidePanel>
            </div>
            <Confirm
              open={closing.length > 0}
              title={t(closeOne ? CLOSE_TITLE[closeOne.kind] : "terminal.closeManyTitle")}
              message={
                !closeOne
                  ? t("terminal.closeManyMessage", { count: closing.length, busy: closing.filter(needsConfirm).length })
                  : closeOne.busy > 0
                    ? tx("terminal.closeBusyMessage", { name: closeName, count: String(closeOne.busy) })
                    : tx(closeOne.kind === "rdp" ? "rdp.closeMessage" : "terminal.closeMessage", { name: closeName })
              }
              confirmText={t("common.close")}
              danger
              onConfirm={() => remove(closing.map((x) => x.key))}
              onClose={() => setClosing([])}
            />
            <DockerManager
              open={!!manageTab}
              tabKey={manageTab?.key ?? ""}
              connId={manageTab?.connId ?? ""}
              connName={manageTab ? title(manageTab) : ""}
              production={!!manageTab && production.has(manageTab.connId)}
              docker={manageTab?.docker}
              onRecreate={(c, view, compose) => manageTab && openRecreate(manageTab.key, c, view, compose)}
              onClose={() => setManage(null)}
            />
            <DockerRecreate
              target={recreateTab ? recreate : null}
              connId={recreateTab?.connId ?? ""}
              connName={recreateTab ? title(recreateTab) : ""}
              production={!!recreateTab && production.has(recreateTab.connId)}
              sudo={recreateTab?.status === "connected" ? recreateTab.docker?.sudo : undefined}
              onEnd={onRecreateEnd}
              onClose={() => setRecreate(null)}
            />
          </>
        )}
      </ModeLayout>
      <Confirm
        open={!!prompt}
        title={t("common.close")}
        message={prompt?.count ? t("terminal.closeTransfers", { count: prompt.count }) : t("terminal.closeUnsavedLayout")}
        danger
        confirmText={t("common.close")}
        onConfirm={() => prompt?.answer(true)}
        onClose={() => { prompt?.answer(false); setPrompt(null); }}
      />
      <QuickConnect
        open={quickConnect}
        recent={recent}
        onClose={onQuickConnectClose}
        onPick={(c) => {
          open(c, defaultTab(c));
          onShow();
        }}
      />
    </>
  );
}
