import { Boxes, ChevronRight, Container, Download, Layers, ListChecks, ListFilter, LoaderCircle, Play, Replace, RotateCw, Search, Square, Upload } from "lucide-react";
import { useState, type ReactNode } from "react";
import { dockerApi, errorMessage } from "../lib/api";
import { formatBytes, formatDockerTime, formatPercent } from "../lib/format";
import { useTransfers } from "../lib/dockerTransfer";
import type { RecreateTask } from "../lib/dockerRecreate";
import { useI18n } from "../lib/i18n";
import { useToast } from "../lib/store";
import type { ComposeAction, ContainerAction, ContainerInfo, DockerInfo } from "../lib/types";
import {
  actionMenu,
  actingLabel,
  composeActingLabel,
  containerStarted,
  containerUp,
  DOT,
  loadFlag,
  Note,
  recreateBlocked,
  recreateMenu,
  RUNNING_KEY,
  runningFirst,
  saveFlag,
  useContainerActions,
  usePolling,
  useTabRecreates,
} from "./DockerPanel";
import { PullDialog, PushDialog, TransferList } from "./DockerTransfer";
import { Button, Confirm, ContextMenu, cx, Dialog, IconButton, Input, Tag, type MenuItem } from "./ui";

type Page = "containers" | "compose" | "images";

/** 关掉窗口再打开时停在上次看的页。 */
let lastPage: Page = "containers";

const th = "h-8 px-3 text-left font-medium text-muted whitespace-nowrap";
const td = "px-3 py-1.5 align-middle";

const shortId = (id: string) => id.replace(/^sha256:/, "").slice(0, 12);

function Toolbar({ q, onQ, placeholder, children, summary }: { q: string; onQ: (v: string) => void; placeholder: string; children?: ReactNode; summary?: ReactNode }) {
  return (
    <div className="flex h-12 shrink-0 items-center gap-2 border-b border-line px-4">
      <div className="w-64">
        <Input
          className="h-7.5 text-[13px]"
          placeholder={placeholder}
          value={q}
          onChange={(e) => onQ(e.target.value)}
          suffix={<Search size={13} className="mr-1.5 text-muted" />}
        />
      </div>
      {children}
      <div className="min-w-0 flex-1 truncate text-right text-xs text-muted">{summary}</div>
    </div>
  );
}

/** 第一次读取中、读取失败或列表为空时的提示；返回 null 时显示列表。 */
function status(list: unknown[] | null, error: unknown, loading: string): ReactNode {
  if (!list && error) return <Note error>{errorMessage(error)}</Note>;
  if (!list)
    return (
      <Note>
        <LoaderCircle size={16} className="mx-auto mb-2 animate-spin" />
        {loading}
      </Note>
    );
  return null;
}

/** 已经有数据时读取失败，显示在列表上方，下次读取成功后消失。 */
function StaleError({ error }: { error: unknown }) {
  if (!error) return null;
  return (
    <div className="truncate border-b border-line px-4 py-1.5 text-xs text-red-600 dark:text-red-400" title={errorMessage(error)}>
      {errorMessage(error)}
    </div>
  );
}

const dash = <span className="text-muted">—</span>;

/** 对整个 compose 项目执行启动、停止、重启、up、down；停止、重启和 down 先确认。 */
function useComposeActions(connId: string, sudo: boolean, connName: string, production: boolean) {
  const { t } = useI18n();
  const toast = useToast();
  const [busy, setBusy] = useState<{ name: string; action: ComposeAction } | null>(null);
  const [ask, setAsk] = useState<{ p: Project; action: Exclude<ComposeAction, "start" | "up"> } | null>(null);
  const [tick, setTick] = useState(0);

  const run = async (p: Project, action: ComposeAction) => {
    setBusy({ name: p.name, action });
    try {
      await dockerApi.composeAction(connId, p.containers[0].id, sudo, action);
      setTick((n) => n + 1);
    } catch (e) {
      toast.error(e);
    } finally {
      setBusy(null);
    }
  };

  const request = (p: Project, action: ComposeAction) => {
    if (action === "start" || action === "up") void run(p, action);
    else setAsk({ p, action });
  };

  const blockedOf = (p: Project, recreating: boolean) => {
    if (recreating) return t("docker.recreating");
    if (busy?.name === p.name) return composeActingLabel(t, busy.action);
    if (busy) return t("docker.acting");
    return undefined;
  };

  const confirm = ask && (
    <Confirm
      open
      title={t(ask.action === "stop" ? "docker.composeStopTitle" : ask.action === "restart" ? "docker.composeRestartTitle" : "docker.composeDownTitle")}
      message={
        <>
          <div>
            {ask.action === "stop"
              ? t("docker.composeStopMessage", { name: ask.p.name })
              : ask.action === "restart"
                ? t("docker.composeRestartMessage", { name: ask.p.name })
                : t("docker.composeDownMessage", { name: ask.p.name })}
          </div>
          {production && <div className="mt-2 text-red-600 dark:text-red-400">{t("docker.actionProd", { name: connName })}</div>}
        </>
      }
      confirmText={t(ask.action === "stop" ? "docker.composeStop" : ask.action === "restart" ? "docker.composeRestart" : "docker.composeDown")}
      danger
      onConfirm={() => void run(ask.p, ask.action)}
      onClose={() => setAsk(null)}
    />
  );

  return { busy, tick, request, blockedOf, confirm };
}

function composeMenu(
  t: ReturnType<typeof useI18n>["t"],
  p: Project,
  blocked: string | undefined,
  onAction: (p: Project, action: ComposeAction) => void,
): MenuItem[] {
  const started = p.containers.every(containerStarted);
  const up = p.containers.some(containerUp);
  const noFiles = !p.dir || !p.files.length ? t("docker.composeNoFiles") : undefined;
  return [
    {
      label: t("docker.composeStart"),
      icon: <Play size={14} />,
      disabled: started || !!blocked,
      title: blocked ?? (started ? t("docker.composeAlreadyRunning") : undefined),
      onClick: () => onAction(p, "start"),
    },
    {
      label: t("docker.composeStop"),
      icon: <Square size={14} />,
      danger: true,
      disabled: !up || !!blocked,
      title: blocked ?? (!up ? t("docker.composeNotRunning") : undefined),
      onClick: () => onAction(p, "stop"),
    },
    {
      label: t("docker.composeRestart"),
      icon: <RotateCw size={14} />,
      disabled: !up || !!blocked,
      title: blocked ?? (!up ? t("docker.composeNotRunning") : undefined),
      onClick: () => onAction(p, "restart"),
    },
    {
      label: t("docker.composeUp"),
      icon: <Play size={14} />,
      disabled: !!blocked || !!noFiles,
      title: blocked ?? noFiles,
      onClick: () => onAction(p, "up"),
    },
    {
      label: t("docker.composeDown"),
      icon: <Square size={14} />,
      danger: true,
      divider: true,
      disabled: !!blocked || !!noFiles,
      title: blocked ?? noFiles,
      onClick: () => onAction(p, "down"),
    },
  ];
}

function CpuCell({ c }: { c: ContainerInfo }) {
  return <td className={cx(td, "text-right tabular-nums")}>{c.cpu !== undefined ? formatPercent(c.cpu) : dash}</td>;
}

/** 内存占用，下面一行是上限，悬停显示占上限的比例。 */
function MemCell({ c }: { c: ContainerInfo }) {
  const pct = c.mem !== undefined && c.memLimit ? (c.mem / c.memLimit) * 100 : undefined;
  return (
    <td className={cx(td, "text-right tabular-nums")} title={pct !== undefined ? formatPercent(pct) : undefined}>
      {c.mem !== undefined ? (
        <>
          <div>{formatBytes(c.mem)}</div>
          {c.memLimit && <div className="text-[11px] text-muted">/ {formatBytes(c.memLimit)}</div>}
        </>
      ) : (
        dash
      )}
    </td>
  );
}

/** 运行中容器的 CPU 和内存合计。 */
function usage(list: ContainerInfo[]) {
  const running = list.filter((c) => c.state === "running");
  const sum = (f: (c: ContainerInfo) => number | undefined) => running.reduce((n, c) => n + (f(c) ?? 0), 0);
  return { running: running.length, cpu: formatPercent(sum((c) => c.cpu)), mem: formatBytes(sum((c) => c.mem)) };
}

function ContainersPage({
  tabKey,
  connId,
  connName,
  production,
  docker,
  onRecreate,
}: {
  tabKey: string;
  connId: string;
  connName: string;
  production: boolean;
  docker: DockerInfo;
  onRecreate: (c: ContainerInfo, view: boolean) => void;
}) {
  const { t } = useI18n();
  const [q, setQ] = useState("");
  const [runningOnly, setRunningOnly] = useState(() => loadFlag(RUNNING_KEY));
  const [menu, setMenu] = useState<{ at: { x: number; y: number }; items: MenuItem[] } | null>(null);
  const { taskOf, reload } = useTabRecreates(tabKey);
  const actions = useContainerActions(connId, docker.sudo, connName, production);
  const { data: list, error } = usePolling(() => dockerApi.list(connId, docker.sudo, true), [connId, docker.sudo, reload, actions.tick]);

  const toggleRunning = () => {
    setRunningOnly(!runningOnly);
    saveFlag(RUNNING_KEY, !runningOnly);
  };

  const kw = q.trim().toLowerCase();
  const shown = runningFirst(list ?? []).filter(
    (c) => (!runningOnly || c.state === "running") && (!kw || c.name.toLowerCase().includes(kw) || c.image.toLowerCase().includes(kw) || c.id.startsWith(kw)),
  );
  const summary = list && t("dockerManager.containersSummary", { count: list.length, ...usage(list) });

  const empty = status(list, error, t("docker.loading"));
  return (
    <>
      <Toolbar q={q} onQ={setQ} placeholder={t("dockerManager.searchContainers")} summary={summary}>
        <IconButton label={t("docker.runningOnly")} size="sm" className={cx(runningOnly && "bg-accent/12 text-accent")} onClick={toggleRunning}>
          <ListFilter size={15} />
        </IconButton>
      </Toolbar>
      <StaleError error={list && error} />
      <div className="min-h-0 flex-1 overflow-auto">
        {empty ??
          (shown.length ? (
            <table className="w-full table-fixed text-xs select-none">
              <colgroup>
                <col className="w-[22%]" />
                <col className="w-[24%]" />
                <col className="w-[15%]" />
                <col className="w-18" />
                <col className="w-26" />
                <col />
                <col className="w-20" />
              </colgroup>
              <thead className="sticky top-0 z-10 bg-surface shadow-[inset_0_-1px_0_var(--color-line)]">
                <tr>
                  <th className={th}>{t("dockerManager.name")}</th>
                  <th className={th}>{t("docker.image")}</th>
                  <th className={th}>{t("dockerManager.status")}</th>
                  <th className={cx(th, "text-right")}>CPU</th>
                  <th className={cx(th, "text-right")}>{t("dockerManager.memory")}</th>
                  <th className={th}>{t("docker.ports")}</th>
                  <th className={th} />
                </tr>
              </thead>
              <tbody>
                {shown.map((c) => {
                  const task = taskOf(c);
                  const recreating = !!task && !task.end;
                  const acting = actions.busy?.id === c.id ? actions.busy.action : undefined;
                  const blocked = actions.blockedOf(c, recreating);
                  return (
                    <tr
                      key={c.id}
                      className="border-b border-line/60 hover:bg-subtle/60"
                      onContextMenu={(e) => {
                        e.preventDefault();
                        const items = [
                          ...actionMenu(t, c, blocked, actions.request),
                          ...recreateMenu(c, task, onRecreate).map((it, i) => (i === 0 ? { ...it, divider: true } : it)),
                        ];
                        setMenu({ at: { x: e.clientX, y: e.clientY }, items });
                      }}
                    >
                      <td className={td}>
                        <div className="flex items-center gap-2">
                          <span className={cx("size-2 shrink-0 rounded-full", DOT[c.state] ?? "bg-zinc-400")} />
                          <span className="min-w-0 truncate font-medium" title={c.name}>
                            {c.name}
                          </span>
                          {c.compose && <Tag>{c.compose}</Tag>}
                        </div>
                        <div className="truncate pl-4 font-mono text-[11px] text-muted" title={c.created && `${t("docker.created")}: ${formatDockerTime(c.created)}`}>
                          {shortId(c.id)}
                        </div>
                      </td>
                      <td className={cx(td, "truncate")} title={c.image}>
                        {c.image}
                      </td>
                      <StatusCell c={c} busy={recreating} acting={acting} />
                      <CpuCell c={c} />
                      <MemCell c={c} />
                      <td className={cx(td, "truncate text-muted")} title={c.ports}>
                        {c.ports || "—"}
                      </td>
                      <ActionsCell c={c} task={task} onRecreate={onRecreate} />
                    </tr>
                  );
                })}
              </tbody>
            </table>
          ) : (
            <Note>{t(kw ? "dockerManager.noMatch" : runningOnly && list?.length ? "docker.emptyRunning" : "docker.empty")}</Note>
          ))}
      </div>
      <ContextMenu at={menu?.at ?? null} items={menu?.items ?? []} onClose={() => setMenu(null)} />
      {actions.confirm}
    </>
  );
}

function ImagesPage({ tabKey, connId, docker }: { tabKey: string; connId: string; docker: DockerInfo }) {
  const { t } = useI18n();
  const [q, setQ] = useState("");
  const [pulling, setPulling] = useState(false);
  const [pushing, setPushing] = useState<{ name: string; id: string } | null>(null);
  const [menu, setMenu] = useState<{ at: { x: number; y: number }; items: MenuItem[] } | null>(null);
  // 拉取或推送结束后立即刷新列表，推送时打上的新名称也会显示出来。
  const { finished } = useTransfers();
  const { data: list, error } = usePolling(() => dockerApi.images(connId, docker.sudo), [connId, docker.sudo, finished]);

  const kw = q.trim().toLowerCase();
  const shown = (list ?? []).filter((i) => !kw || `${i.repository}:${i.tag}`.toLowerCase().includes(kw) || shortId(i.id).startsWith(kw));
  // 同一个镜像有多个名称时只算一次。
  const unique = new Map((list ?? []).map((i) => [i.id, i]));
  const summary =
    list &&
    t("dockerManager.imagesSummary", {
      count: unique.size,
      size: formatBytes([...unique.values()].reduce((n, i) => n + (i.size ?? 0), 0)),
    });

  const empty = status(list, error, t("dockerManager.loadingImages"));
  return (
    <>
      <Toolbar q={q} onQ={setQ} placeholder={t("dockerManager.searchImages")} summary={summary}>
        <Button size="sm" icon={<Download size={14} />} onClick={() => setPulling(true)}>
          {t("pull.button")}
        </Button>
      </Toolbar>
      <TransferList tabKey={tabKey} />
      <StaleError error={list && error} />
      <div className="min-h-0 flex-1 overflow-auto">
        {empty ??
          (shown.length ? (
            <table className="w-full table-fixed text-xs">
              <colgroup>
                <col className="w-[36%]" />
                <col className="w-[14%]" />
                <col className="w-30" />
                <col className="w-22" />
                <col className="w-34" />
                <col />
                <col className="w-12" />
              </colgroup>
              <thead className="sticky top-0 z-10 bg-surface shadow-[inset_0_-1px_0_var(--color-line)]">
                <tr>
                  <th className={th}>{t("docker.image")}</th>
                  <th className={th}>{t("dockerManager.tag")}</th>
                  <th className={th}>ID</th>
                  <th className={cx(th, "text-right")}>{t("dockerManager.size")}</th>
                  <th className={th}>{t("docker.created")}</th>
                  <th className={th}>{t("dockerManager.usedBy")}</th>
                  <th className={th} />
                </tr>
              </thead>
              <tbody>
                {shown.map((i) => {
                  const untagged = i.repository === "<none>";
                  // 没有名称或版本的镜像要先打上名称才能推送。
                  const name = untagged || i.tag === "<none>" ? null : `${i.repository}:${i.tag}`;
                  const push = () => name && setPushing({ name, id: i.id });
                  const blocked = name ? undefined : t("push.untagged");
                  return (
                    <tr
                      key={`${i.id}:${i.repository}:${i.tag}`}
                      className="border-b border-line/60 hover:bg-subtle/60"
                      onContextMenu={(e) => {
                        e.preventDefault();
                        const items: MenuItem[] = [{ label: t("push.title"), icon: <Upload size={14} />, disabled: !name, title: blocked, onClick: push }];
                        setMenu({ at: { x: e.clientX, y: e.clientY }, items });
                      }}
                    >
                      <td className={cx(td, "break-all")} title={untagged ? undefined : i.repository}>
                        {untagged ? <span className="text-muted italic">{t("dockerManager.untagged")}</span> : i.repository}
                      </td>
                      <td className={cx(td, "break-all")} title={i.tag}>
                        {i.tag === "<none>" ? <span className="text-muted">—</span> : i.tag}
                      </td>
                      <td className={cx(td, "font-mono text-[11px] text-muted")} title={i.id}>
                        {shortId(i.id)}
                      </td>
                      <td className={cx(td, "text-right tabular-nums")}>{i.size !== undefined ? formatBytes(i.size) : "—"}</td>
                      <td className={cx(td, "truncate text-muted")} title={i.created}>
                        {formatDockerTime(i.created)}
                      </td>
                      <td className={cx(td, "truncate")} title={i.containers.join("\n")}>
                        {i.containers.length ? i.containers.join(", ") : <span className="text-muted">{t("dockerManager.unused")}</span>}
                      </td>
                      <td className={cx(td, "text-right whitespace-nowrap")}>
                        {/* 禁用的按钮不显示提示，原因放在外层。 */}
                        <span title={blocked} className="inline-flex">
                          <IconButton label={t("push.title")} size="xs" disabled={!name} onClick={push}>
                            <Upload size={14} />
                          </IconButton>
                        </span>
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          ) : (
            <Note>{t(kw ? "dockerManager.noMatch" : "dockerManager.noImages")}</Note>
          ))}
      </div>
      <PullDialog open={pulling} tabKey={tabKey} connId={connId} sudo={docker.sudo} onClose={() => setPulling(false)} />
      <PushDialog source={pushing} tabKey={tabKey} connId={connId} sudo={docker.sudo} onClose={() => setPushing(null)} />
      <ContextMenu at={menu?.at ?? null} items={menu?.items ?? []} onClose={() => setMenu(null)} />
    </>
  );
}

interface Project {
  name: string;
  dir?: string;
  files: string[];
  containers: ContainerInfo[];
}

/** 按容器上 docker compose 的标签分组，项目和服务按名称排序。 */
function projectsOf(list: ContainerInfo[]): Project[] {
  const map = new Map<string, Project>();
  for (const c of list) {
    if (!c.compose) continue;
    let p = map.get(c.compose);
    if (!p) map.set(c.compose, (p = { name: c.compose, files: [], containers: [] }));
    p.dir ??= c.composeDir;
    if (!p.files.length && c.composeFiles?.length) p.files = c.composeFiles;
    p.containers.push(c);
  }
  const byName = (a: string, b: string) => a.localeCompare(b);
  for (const p of map.values()) p.containers.sort((a, b) => byName(a.composeService ?? a.name, b.composeService ?? b.name) || byName(a.name, b.name));
  return [...map.values()].sort((a, b) => byName(a.name, b.name));
}

/** 各连接展开着的 compose 项目，默认都收起；关掉窗口再打开时保持。 */
const expandedProjects = new Map<string, Set<string>>();

/** 配置文件在工作目录下时只显示文件名。 */
const relative = (file: string, dir?: string) => (dir && file.startsWith(`${dir}/`) ? file.slice(dir.length + 1) : file);

/** 服务的状态，正在更换镜像或启动、停止、重启时显示进行中。 */
function StatusCell({ c, busy, acting }: { c: ContainerInfo; busy: boolean; acting?: ContainerAction }) {
  const { t } = useI18n();
  const label = acting ? actingLabel(t, acting) : busy ? t("docker.recreating") : undefined;
  return (
    <td className={cx(td, "truncate text-muted")} title={c.status}>
      {label ? (
        <span className="flex items-center gap-1 text-accent">
          <LoaderCircle size={11} className="shrink-0 animate-spin" />
          {label}
        </span>
      ) : (
        c.status
      )}
    </td>
  );
}

/** 查看更换进度、更换镜像两个按钮；blocked 是不能更换的原因。 */
function RecreateButtons({ task, blocked, onRecreate }: { task?: RecreateTask; blocked?: string; onRecreate: (view: boolean) => void }) {
  const { t } = useI18n();
  return (
    <>
      {task && (
        <IconButton label={t("docker.recreateView")} size="xs" onClick={() => onRecreate(true)}>
          <ListChecks size={14} />
        </IconButton>
      )}
      {/* 禁用的按钮不显示提示，原因放在外层。 */}
      <span title={blocked} className="inline-flex">
        <IconButton label={t("docker.recreate")} size="xs" disabled={!!blocked} onClick={() => onRecreate(false)}>
          <Replace size={14} />
        </IconButton>
      </span>
    </>
  );
}

/** 行尾的按钮：查看更换进度、更换镜像。 */
function ActionsCell({ c, task, onRecreate }: { c: ContainerInfo; task?: RecreateTask; onRecreate: (c: ContainerInfo, view: boolean) => void }) {
  return (
    <td className={cx(td, "text-right whitespace-nowrap")}>
      <RecreateButtons task={task} blocked={recreateBlocked(c, task)} onRecreate={(view) => onRecreate(c, view)} />
    </td>
  );
}

function ComposePage({
  tabKey,
  connId,
  connName,
  production,
  docker,
  onRecreate,
}: {
  tabKey: string;
  connId: string;
  connName: string;
  production: boolean;
  docker: DockerInfo;
  onRecreate: (c: ContainerInfo, view: boolean, compose: boolean) => void;
}) {
  const { t } = useI18n();
  const [q, setQ] = useState("");
  const [menu, setMenu] = useState<{ at: { x: number; y: number }; items: MenuItem[] } | null>(null);
  const { taskOf, reload } = useTabRecreates(tabKey);
  const actions = useContainerActions(connId, docker.sudo, connName, production);
  const projectActions = useComposeActions(connId, docker.sudo, connName, production);
  const [expanded, setExpanded] = useState(() => new Set(expandedProjects.get(connId)));
  const toggle = (name: string) => {
    const next = new Set(expanded);
    if (!next.delete(name)) next.add(name);
    expandedProjects.set(connId, next);
    setExpanded(next);
  };
  const { data: list, error } = usePolling(() => dockerApi.list(connId, docker.sudo, true), [connId, docker.sudo, reload, actions.tick, projectActions.tick]);

  const projects = projectsOf(list ?? []);
  const kw = q.trim().toLowerCase();
  const shown = projects
    .map((p) =>
      !kw || p.name.toLowerCase().includes(kw)
        ? p
        : { ...p, containers: p.containers.filter((c) => c.name.toLowerCase().includes(kw) || (c.composeService ?? "").toLowerCase().includes(kw)) },
    )
    .filter((p) => p.containers.length);
  const summary = list && t("dockerManager.composeSummary", { count: projects.length, containers: projects.reduce((n, p) => n + p.containers.length, 0) });

  const empty = status(list, error, t("docker.loading"));
  return (
    <>
      <Toolbar q={q} onQ={setQ} placeholder={t("dockerManager.searchCompose")} summary={summary} />
      <StaleError error={list && error} />
      <div className="min-h-0 flex-1 overflow-auto">
        {empty ??
          (shown.length ? (
            <table className="w-full table-fixed text-xs select-none">
              <colgroup>
                <col className="w-[16%]" />
                <col className="w-[20%]" />
                <col className="w-[15%]" />
                <col className="w-[22%]" />
                <col className="w-18" />
                <col className="w-26" />
                <col />
              </colgroup>
              <thead className="sticky top-0 z-10 bg-surface shadow-[inset_0_-1px_0_var(--color-line)]">
                <tr>
                  <th className={th}>{t("dockerManager.service")}</th>
                  <th className={th}>{t("dockerManager.containerName")}</th>
                  <th className={th}>{t("dockerManager.status")}</th>
                  <th className={th}>{t("docker.image")}</th>
                  <th className={cx(th, "text-right")}>CPU</th>
                  <th className={cx(th, "text-right")}>{t("dockerManager.memory")}</th>
                  <th className={th}>{t("docker.ports")}</th>
                </tr>
              </thead>
              {shown.map((p) => {
                const all = projects.find((x) => x.name === p.name) ?? p;
                const u = usage(all.containers);
                const dot = u.running === all.containers.length ? "bg-emerald-500" : u.running ? "bg-amber-500" : "bg-zinc-400";
                const files = p.files.map((f) => relative(f, p.dir)).join(", ");
                // 搜索时展开，直接看到匹配的服务。
                const open = !!kw || expanded.has(p.name);
                // 整个项目一起更换，用项目里任意一个容器读取配置。
                const first = all.containers[0];
                const task = taskOf(first, true);
                const busy = !!task && !task.end;
                const acting = projectActions.busy?.name === p.name ? projectActions.busy.action : undefined;
                const blocked = projectActions.blockedOf(all, busy) ?? (actions.busy ? t("docker.acting") : undefined);
                const recreate = (view: boolean) => onRecreate(first, view, true);
                const changing = new Set(busy ? task.changes?.map((c) => c.service) : []);
                const items: MenuItem[] = [
                  ...composeMenu(t, all, blocked, projectActions.request),
                  { label: t("docker.recreate"), icon: <Replace size={14} />, divider: true, disabled: !!blocked, title: blocked, onClick: () => recreate(false) },
                  ...(task ? [{ label: t("docker.recreateView"), icon: <ListChecks size={14} />, onClick: () => recreate(true) }] : []),
                ];
                return (
                  <tbody key={p.name}>
                    <tr
                      className="border-b border-line bg-subtle/50 hover:bg-subtle"
                      onContextMenu={(e) => {
                        e.preventDefault();
                        setMenu({ at: { x: e.clientX, y: e.clientY }, items });
                      }}
                    >
                      <td colSpan={7} className="p-0">
                        <div className="flex items-center pr-2">
                          <button
                            type="button"
                            aria-expanded={open}
                            title={t(open ? "dockerManager.collapse" : "dockerManager.expand")}
                            onClick={() => toggle(p.name)}
                            className="flex min-w-0 flex-1 items-start gap-1.5 px-3 py-2 text-left"
                          >
                            <ChevronRight size={14} className={cx("mt-0.5 shrink-0 text-muted transition-transform", open && "rotate-90")} />
                            <span className="flex min-w-0 flex-1 flex-col">
                              <span className="flex items-center gap-2">
                                <span className={cx("size-2 shrink-0 rounded-full", dot)} />
                                <span className="min-w-0 truncate text-[13px] font-semibold">{p.name}</span>
                                <Tag>{t("dockerManager.composeRunning", { running: u.running, total: all.containers.length })}</Tag>
                                {(acting || busy) && (
                                  <span className="flex shrink-0 items-center gap-1 text-accent">
                                    <LoaderCircle size={11} className="animate-spin" />
                                    {acting ? composeActingLabel(t, acting) : t("docker.recreating")}
                                  </span>
                                )}
                                <span className="min-w-0 flex-1" />
                                <span className="shrink-0 text-muted tabular-nums">
                                  CPU {u.cpu} · {t("dockerManager.memory")} {u.mem}
                                </span>
                              </span>
                              {(p.dir || files) && (
                                <span className="mt-0.5 flex min-w-0 gap-3 pl-4 font-mono text-[11px] text-muted">
                                  {p.dir && (
                                    <span className="min-w-0 truncate" title={p.dir}>
                                      {p.dir}
                                    </span>
                                  )}
                                  {files && (
                                    <span className="max-w-1/2 shrink-0 truncate" title={p.files.join("\n")}>
                                      {files}
                                    </span>
                                  )}
                                </span>
                              )}
                            </span>
                          </button>
                          <span className="flex shrink-0 items-center">
                            <RecreateButtons task={task} blocked={blocked} onRecreate={recreate} />
                          </span>
                        </div>
                      </td>
                    </tr>
                    {open &&
                      p.containers.map((c) => {
                        const recreating = !!c.composeService && changing.has(c.composeService);
                        const acting = actions.busy?.id === c.id ? actions.busy.action : undefined;
                        const blocked = actions.blockedOf(c, recreating || busy) ?? (projectActions.busy ? t("docker.acting") : undefined);
                        return (
                          <tr
                            key={c.id}
                            className="border-b border-line/60 hover:bg-subtle/60"
                            onContextMenu={(e) => {
                              e.preventDefault();
                              setMenu({ at: { x: e.clientX, y: e.clientY }, items: actionMenu(t, c, blocked, actions.request) });
                            }}
                          >
                            <td className={cx(td, "truncate font-medium")} title={c.composeService}>
                              <span className="flex items-center gap-2 pl-4">
                                <span className={cx("size-2 shrink-0 rounded-full", DOT[c.state] ?? "bg-zinc-400")} />
                                <span className="truncate">{c.composeService ?? "—"}</span>
                              </span>
                            </td>
                            <td className={cx(td, "truncate")} title={`${c.name}\nID: ${shortId(c.id)}`}>
                              {c.name}
                            </td>
                            <StatusCell c={c} busy={recreating} acting={acting} />
                            <td className={cx(td, "truncate")} title={c.image}>
                              {c.image}
                            </td>
                            <CpuCell c={c} />
                            <MemCell c={c} />
                            <td className={cx(td, "truncate text-muted")} title={c.ports}>
                              {c.ports || "—"}
                            </td>
                          </tr>
                        );
                      })}
                  </tbody>
                );
              })}
            </table>
          ) : kw && projects.length ? (
            <Note>{t("dockerManager.noMatch")}</Note>
          ) : (
            <Note>
              {t("dockerManager.noCompose")}
              <div className="mt-1 text-xs">{t("dockerManager.noComposeHint")}</div>
            </Note>
          ))}
      </div>
      <ContextMenu at={menu?.at ?? null} items={menu?.items ?? []} onClose={() => setMenu(null)} />
      {actions.confirm}
      {projectActions.confirm}
    </>
  );
}

/** 容器、Compose 和镜像的管理窗口，从侧栏的容器面板打开；左边切换页面。只用终端已建立的 SSH 连接。 */
export default function DockerManager({
  open,
  tabKey,
  connId,
  connName,
  production,
  docker,
  onRecreate,
  onClose,
}: {
  open: boolean;
  tabKey: string;
  connId: string;
  connName: string;
  production: boolean;
  docker?: DockerInfo;
  /** compose 为 true 时更换 compose 服务的镜像（来自 Compose 页）。 */
  onRecreate: (c: ContainerInfo, view: boolean, compose?: boolean) => void;
  onClose: () => void;
}) {
  const { t } = useI18n();
  const [page, setPage] = useState<Page>(lastPage);
  const pages: { id: Page; icon: ReactNode; label: string }[] = [
    { id: "containers", icon: <Container size={15} />, label: t("dockerManager.containers") },
    { id: "compose", icon: <Boxes size={15} />, label: "Compose" },
    { id: "images", icon: <Layers size={15} />, label: t("dockerManager.images") },
  ];
  const version = docker && t("docker.version", { version: docker.version });

  return (
    <Dialog
      open={open && !!docker}
      onClose={onClose}
      divided
      width="max-w-6xl"
      bodyClassName="p-0"
      title={
        <span className="flex min-w-0 items-center gap-2">
          <span className="flex size-6 shrink-0 items-center justify-center rounded-md bg-accent/12 text-accent">
            <Container size={14} />
          </span>
          <span className="shrink-0">{t("dockerManager.title")}</span>
          <span className="min-w-0 truncate text-xs font-normal text-muted">
            {connName} · {version}
            {docker?.sudo && ` · ${t("docker.viaSudo")}`}
          </span>
        </span>
      }
    >
      {docker && (
        <div className="flex h-[78vh] max-h-[calc(100vh-9rem)] min-h-96">
          <nav className="flex w-40 shrink-0 flex-col gap-0.5 border-r border-line p-2">
            {pages.map((x) => (
              <button
                key={x.id}
                type="button"
                onClick={() => {
                  lastPage = x.id;
                  setPage(x.id);
                }}
                className={cx(
                  "flex h-8 items-center gap-2 rounded-lg px-2.5 text-left text-sm transition-colors",
                  x.id === page ? "bg-subtle font-medium text-ink" : "text-muted hover:bg-subtle hover:text-ink",
                )}
              >
                {x.icon}
                <span className="min-w-0 flex-1 truncate">{x.label}</span>
              </button>
            ))}
          </nav>
          <div className="flex min-w-0 flex-1 flex-col">
            {page === "containers" && (
              <ContainersPage tabKey={tabKey} connId={connId} connName={connName} production={production} docker={docker} onRecreate={onRecreate} />
            )}
            {page === "compose" && (
              <ComposePage tabKey={tabKey} connId={connId} connName={connName} production={production} docker={docker} onRecreate={onRecreate} />
            )}
            {page === "images" && <ImagesPage tabKey={tabKey} connId={connId} docker={docker} />}
          </div>
        </div>
      )}
    </Dialog>
  );
}
