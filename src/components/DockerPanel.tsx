import { Gauge, ListFilter, ListChecks, LoaderCircle, Maximize2, Play, Replace, RotateCw, Square } from "lucide-react";
import { useEffect, useRef, useState, type ReactNode } from "react";
import { dockerApi, errorMessage } from "../lib/api";
import { recreateTarget, useRecreateTasks, type RecreateTask } from "../lib/dockerRecreate";
import { formatBytes, formatPercent } from "../lib/format";
import { t as translate, useI18n } from "../lib/i18n";
import { useToast } from "../lib/store";
import type { ComposeAction, ContainerAction, ContainerInfo, DockerInfo } from "../lib/types";
import { usePageVisible } from "../lib/visible";
import { Confirm, ContextMenu, cx, IconButton, type MenuItem } from "./ui";

/** 容器列表可见时刷新的间隔。 */
const REFRESH_MS = 5000;
export const RUNNING_KEY = "docker.runningOnly";
const STATS_KEY = "docker.stats";

export const loadFlag = (key: string) => localStorage.getItem(key) === "1";
export const saveFlag = (key: string, v: boolean) => localStorage.setItem(key, v ? "1" : "0");

export const DOT: Record<string, string> = {
  running: "bg-emerald-500",
  paused: "bg-amber-500",
  restarting: "animate-pulse bg-amber-500",
  created: "bg-sky-500",
  removing: "bg-red-500",
  dead: "bg-red-500",
};

/** 运行中的排在前面，其余保持 docker ps 的顺序（新创建的在前）。 */
export const runningFirst = (list: ContainerInfo[]) =>
  [...list].sort((a, b) => Number(b.state === "running") - Number(a.state === "running"));

export function Note({ children, error }: { children: ReactNode; error?: boolean }) {
  return <div className={cx("px-1 py-6 text-center leading-relaxed", error ? "text-red-600 dark:text-red-400" : "text-muted")}>{children}</div>;
}

/** 窗口可见时定时读取，上一次没读完不会再发下一次；deps 变化时立即重新读取，窗口最小化时停止。 */
export function usePolling<T>(load: () => Promise<T>, deps: unknown[]) {
  const visible = usePageVisible();
  const [data, setData] = useState<T | null>(null);
  const [error, setError] = useState<unknown>(null);
  useEffect(() => {
    if (!visible) return;
    let stop = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const run = () => {
      load()
        .then((d) => {
          if (stop) return;
          setData(d);
          setError(null);
        })
        .catch((e) => !stop && setError(e))
        .finally(() => {
          if (!stop) timer = setTimeout(run, REFRESH_MS);
        });
    };
    run();
    return () => {
      stop = true;
      clearTimeout(timer);
    };
  }, [visible, ...deps]);
  return { data, error };
}

/** 这个标签的更换镜像任务；每走一步（备份、创建、删除旧容器）都让 reload 加一，用来立即刷新列表。 */
export function useTabRecreates(tabKey: string) {
  const tasks = useRecreateTasks().filter((x) => x.tabKey === tabKey);
  const [reload, setReload] = useState(0);
  const progress = tasks.map((x) => `${x.container}:${x.steps.filter((s) => s.status !== "wait").length}:${x.end?.type ?? ""}`).join(",");
  const lastProgress = useRef(progress);
  useEffect(() => {
    if (progress === lastProgress.current) return;
    lastProgress.current = progress;
    setReload((n) => n + 1);
  }, [progress]);
  /** compose 为 true 时（Compose 页的项目）看整个 compose 项目的任务。 */
  const taskOf = (c: ContainerInfo, compose = false) => {
    const key = recreateTarget(tabKey, c, compose).id;
    return tasks.find((x) => x.container === key);
  };
  return { taskOf, reload };
}

/** 不能更换镜像的原因；可以更换时为空。compose 管理的容器只能在 Compose 页按项目更换。 */
export function recreateBlocked(c: ContainerInfo, task?: RecreateTask) {
  if (c.compose) return translate("docker.recreateCompose", { project: c.compose });
  if (c.autoRemove) return translate("docker.recreateAutoRemove");
  if (task && !task.end) return translate("docker.recreating");
  return undefined;
}

/** 容器的右键菜单：更换镜像；有任务时可以查看进度和结果。 */
export function recreateMenu(c: ContainerInfo, task: RecreateTask | undefined, onRecreate: (c: ContainerInfo, view: boolean) => void): MenuItem[] {
  const reason = recreateBlocked(c, task);
  const items: MenuItem[] = [
    { label: translate("docker.recreate"), icon: <Replace size={14} />, disabled: !!reason, title: reason, onClick: () => onRecreate(c, false) },
  ];
  if (task) items.push({ label: translate("docker.recreateView"), icon: <ListChecks size={14} />, onClick: () => onRecreate(c, true) });
  return items;
}

const ACTION_ICON: Record<ContainerAction, ReactNode> = {
  start: <Play size={14} />,
  stop: <Square size={14} />,
  restart: <RotateCw size={14} />,
};

/** 运行中、暂停或正在重启时可以停止和重启；已在运行时不能再启动。 */
export const containerUp = (c: ContainerInfo) => c.state === "running" || c.state === "paused" || c.state === "restarting";
export const containerStarted = (c: ContainerInfo) => c.state === "running" || c.state === "restarting";

export function actingLabel(t: ReturnType<typeof useI18n>["t"], action: ContainerAction) {
  return t(action === "start" ? "docker.starting" : action === "stop" ? "docker.stopping" : "docker.restarting");
}

export function composeActingLabel(t: ReturnType<typeof useI18n>["t"], action: ComposeAction) {
  return t(
    action === "start"
      ? "docker.composeStarting"
      : action === "stop"
        ? "docker.composeStopping"
        : action === "restart"
          ? "docker.composeRestarting"
          : action === "up"
            ? "docker.composeUpping"
            : "docker.composeDowning",
  );
}

/** 启动、停止、重启；更换镜像进行中或正在操作这个容器时不能用。 */
export function actionMenu(
  t: ReturnType<typeof useI18n>["t"],
  c: ContainerInfo,
  blocked: string | undefined,
  onAction: (c: ContainerInfo, action: ContainerAction) => void,
): MenuItem[] {
  const started = containerStarted(c);
  const up = containerUp(c);
  return [
    {
      label: t("docker.start"),
      icon: ACTION_ICON.start,
      disabled: started || !!blocked,
      title: blocked ?? (started ? t("docker.alreadyRunning") : undefined),
      onClick: () => onAction(c, "start"),
    },
    {
      label: t("docker.stop"),
      icon: ACTION_ICON.stop,
      danger: true,
      disabled: !up || !!blocked,
      title: blocked ?? (!up ? t("docker.notRunning") : undefined),
      onClick: () => onAction(c, "stop"),
    },
    {
      label: t("docker.restart"),
      icon: ACTION_ICON.restart,
      disabled: !up || !!blocked,
      title: blocked ?? (!up ? t("docker.notRunning") : undefined),
      onClick: () => onAction(c, "restart"),
    },
  ];
}

/** 执行启动、停止、重启；停止和重启先确认。 */
export function useContainerActions(connId: string, sudo: boolean, connName: string, production: boolean) {
  const { t } = useI18n();
  const toast = useToast();
  const [busy, setBusy] = useState<{ id: string; action: ContainerAction } | null>(null);
  const [ask, setAsk] = useState<{ c: ContainerInfo; action: Exclude<ContainerAction, "start"> } | null>(null);
  const [tick, setTick] = useState(0);

  const run = async (c: ContainerInfo, action: ContainerAction) => {
    setBusy({ id: c.id, action });
    try {
      await dockerApi.action(connId, c.id, sudo, action);
      setTick((n) => n + 1);
    } catch (e) {
      toast.error(e);
    } finally {
      setBusy(null);
    }
  };

  const request = (c: ContainerInfo, action: ContainerAction) => {
    if (action === "start") void run(c, "start");
    else setAsk({ c, action });
  };

  const blockedOf = (c: ContainerInfo, recreating: boolean) => {
    if (recreating) return t("docker.recreating");
    if (busy?.id === c.id) return actingLabel(t, busy.action);
    if (busy) return t("docker.acting");
    return undefined;
  };

  const confirm = ask && (
    <Confirm
      open
      title={t(ask.action === "stop" ? "docker.stopTitle" : "docker.restartTitle")}
      message={
        <>
          <div>
            {ask.action === "stop"
              ? t(ask.c.autoRemove ? "docker.stopAutoRemove" : "docker.stopMessage", { name: ask.c.name })
              : t("docker.restartMessage", { name: ask.c.name })}
          </div>
          {production && <div className="mt-2 text-red-600 dark:text-red-400">{t("docker.actionProd", { name: connName })}</div>}
        </>
      }
      confirmText={t(ask.action === "stop" ? "docker.stop" : "docker.restart")}
      danger
      onConfirm={() => void run(ask.c, ask.action)}
      onClose={() => setAsk(null)}
    />
  );

  return { busy, tick, request, blockedOf, confirm };
}

function ContainerRow({
  c,
  active,
  recreating,
  acting,
  onClick,
  onMenu,
}: {
  c: ContainerInfo;
  active: boolean;
  /** 正在更换镜像。 */
  recreating: boolean;
  acting?: ContainerAction;
  onClick: () => void;
  onMenu: (at: { x: number; y: number }) => void;
}) {
  const { t } = useI18n();
  const tip = [
    c.name,
    `ID: ${c.id.slice(0, 12)}`,
    `${t("docker.image")}: ${c.image}`,
    ...(c.ports ? [`${t("docker.ports")}: ${c.ports}`] : []),
    ...(c.created ? [`${t("docker.created")}: ${c.created}`] : []),
    c.status,
    "",
    t("docker.viewLogs"),
  ].join("\n");
  return (
    <button
      type="button"
      title={tip}
      onClick={onClick}
      onContextMenu={(e) => {
        e.preventDefault();
        onMenu({ x: e.clientX, y: e.clientY });
      }}
      className={cx("flex w-full flex-col gap-0.5 rounded-md px-2 py-1.5 text-left", active ? "bg-accent/12" : "hover:bg-subtle")}
    >
      <span className="flex w-full items-center gap-2">
        <span className={cx("size-2 shrink-0 rounded-full", DOT[c.state] ?? "bg-zinc-400")} />
        <span className="min-w-0 flex-1 truncate font-medium">{c.name}</span>
        {c.cpu !== undefined && <span className="shrink-0 text-muted tabular-nums">{formatPercent(c.cpu)}</span>}
        {c.mem !== undefined && <span className="w-16 shrink-0 text-right text-muted tabular-nums">{formatBytes(c.mem)}</span>}
      </span>
      <span className="flex w-full items-center gap-2 pl-4 text-muted">
        <span className="min-w-0 flex-1 truncate">{c.image}</span>
        {acting || recreating ? (
          <span className="flex max-w-1/2 shrink-0 items-center gap-1 truncate text-accent">
            <LoaderCircle size={11} className="shrink-0 animate-spin" />
            {acting ? actingLabel(t, acting) : t("docker.recreating")}
          </span>
        ) : (
          <span className="max-w-1/2 shrink-0 truncate">{c.status}</span>
        )}
      </span>
    </button>
  );
}

/** 侧栏里的容器列表；点击容器在终端下方查看它的日志，再点一次关闭，右键可以启动、停止、重启或更换镜像。只用终端已建立的 SSH 连接。 */
export default function DockerPanel({
  tabKey,
  connId,
  connName,
  production,
  docker,
  selected,
  onSelect,
  onRecreate,
  onManage,
}: {
  /** 所在的终端标签，更换镜像的任务按标签保存。 */
  tabKey: string;
  connId: string;
  connName: string;
  production: boolean;
  docker: DockerInfo;
  /** 正在查看日志的容器 ID。 */
  selected?: string;
  onSelect: (c: ContainerInfo | null) => void;
  /** 打开更换镜像的弹窗；view 为 true 时查看已有任务的进度和结果。 */
  onRecreate: (c: ContainerInfo, view: boolean) => void;
  /** 打开容器和镜像的管理窗口。 */
  onManage: () => void;
}) {
  const { t } = useI18n();
  const [runningOnly, setRunningOnly] = useState(() => loadFlag(RUNNING_KEY));
  const [stats, setStats] = useState(() => loadFlag(STATS_KEY));
  const [menu, setMenu] = useState<{ at: { x: number; y: number }; items: MenuItem[] } | null>(null);
  const { taskOf, reload } = useTabRecreates(tabKey);
  const actions = useContainerActions(connId, docker.sudo, connName, production);
  const { data: list, error } = usePolling(() => dockerApi.list(connId, docker.sudo, stats), [connId, docker.sudo, stats, reload, actions.tick]);

  const toggleRunning = () => {
    setRunningOnly(!runningOnly);
    saveFlag(RUNNING_KEY, !runningOnly);
  };
  const toggleStats = () => {
    setStats(!stats);
    saveFlag(STATS_KEY, !stats);
  };

  const shown = runningFirst(list ?? []).filter((c) => !runningOnly || c.state === "running");
  const version = t("docker.version", { version: docker.version });

  let body: ReactNode;
  if (!list && error) body = <Note error>{errorMessage(error)}</Note>;
  else if (!list)
    body = (
      <Note>
        <LoaderCircle size={16} className="mx-auto mb-2 animate-spin" />
        {t("docker.loading")}
      </Note>
    );
  else
    body = (
      <>
        {!!error && (
          <div className="truncate px-2 py-1 text-red-600 dark:text-red-400" title={errorMessage(error)}>
            {errorMessage(error)}
          </div>
        )}
        {shown.length ? (
          shown.map((c) => {
            const task = taskOf(c);
            const recreating = !!task && !task.end;
            const acting = actions.busy?.id === c.id ? actions.busy.action : undefined;
            const blocked = actions.blockedOf(c, recreating);
            return (
              <ContainerRow
                key={c.id}
                c={c}
                active={c.id === selected}
                recreating={recreating}
                acting={acting}
                onClick={() => onSelect(c.id === selected ? null : c)}
                onMenu={(at) =>
                  setMenu({
                    at,
                    items: [
                      ...actionMenu(t, c, blocked, actions.request),
                      ...recreateMenu(c, task, onRecreate).map((it, i) => (i === 0 ? { ...it, divider: true } : it)),
                    ],
                  })
                }
              />
            );
          })
        ) : (
          <Note>{t(runningOnly && list.length ? "docker.emptyRunning" : "docker.empty")}</Note>
        )}
      </>
    );

  return (
    <div className="flex min-h-0 flex-1 flex-col text-xs">
      <div className="flex h-9 shrink-0 items-center gap-1 border-b border-line pr-1 pl-3 select-none">
        <span className="min-w-0 flex-1 truncate text-muted" title={docker.sudo ? `${version} · ${t("docker.viaSudo")}` : version}>
          {version}
          {docker.sudo && ` · ${t("docker.viaSudo")}`}
        </span>
        <IconButton label={t("docker.runningOnly")} size="sm" className={cx(runningOnly && "bg-accent/12 text-accent")} onClick={toggleRunning}>
          <ListFilter size={15} />
        </IconButton>
        <IconButton label={t("docker.showStats")} size="sm" className={cx(stats && "bg-accent/12 text-accent")} onClick={toggleStats}>
          <Gauge size={15} />
        </IconButton>
        <IconButton label={t("docker.manage")} size="sm" onClick={onManage}>
          <Maximize2 size={14} />
        </IconButton>
      </div>
      <div className="min-h-0 flex-1 overflow-x-hidden overflow-y-auto p-1.5 select-none">{body}</div>
      <ContextMenu at={menu?.at ?? null} items={menu?.items ?? []} onClose={() => setMenu(null)} />
      {actions.confirm}
    </div>
  );
}
