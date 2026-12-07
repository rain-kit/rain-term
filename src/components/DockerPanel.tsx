import { Gauge, ListFilter, LoaderCircle, RotateCw } from "lucide-react";
import { useEffect, useState, type ReactNode } from "react";
import { dockerApi, errorMessage } from "../lib/api";
import { formatBytes, formatPercent } from "../lib/format";
import { useI18n } from "../lib/i18n";
import type { ContainerInfo, DockerInfo } from "../lib/types";
import { usePageVisible } from "../lib/visible";
import { cx, IconButton } from "./ui";

/** 侧栏可见时刷新容器列表的间隔。 */
const REFRESH_MS = 5000;
const RUNNING_KEY = "docker.runningOnly";
const STATS_KEY = "docker.stats";

const loadFlag = (key: string) => localStorage.getItem(key) === "1";
const saveFlag = (key: string, v: boolean) => localStorage.setItem(key, v ? "1" : "0");

const DOT: Record<string, string> = {
  running: "bg-emerald-500",
  paused: "bg-amber-500",
  restarting: "animate-pulse bg-amber-500",
  created: "bg-sky-500",
  removing: "bg-red-500",
  dead: "bg-red-500",
};

/** 运行中的排在前面，其余保持 docker ps 的顺序（新创建的在前）。 */
const runningFirst = (list: ContainerInfo[]) =>
  [...list].sort((a, b) => Number(b.state === "running") - Number(a.state === "running"));

function Note({ children, error }: { children: ReactNode; error?: boolean }) {
  return <div className={cx("px-1 py-6 text-center leading-relaxed", error ? "text-red-600 dark:text-red-400" : "text-muted")}>{children}</div>;
}

function ContainerRow({ c, active, onClick }: { c: ContainerInfo; active: boolean; onClick: () => void }) {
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
        <span className="max-w-1/2 shrink-0 truncate">{c.status}</span>
      </span>
    </button>
  );
}

/** 侧栏里的容器列表；点击容器在终端下方查看它的日志，再点一次关闭。只用终端已建立的 SSH 连接。 */
export default function DockerPanel({
  connId,
  docker,
  selected,
  onSelect,
}: {
  connId: string;
  docker: DockerInfo;
  /** 正在查看日志的容器 ID。 */
  selected?: string;
  onSelect: (c: ContainerInfo | null) => void;
}) {
  const { t } = useI18n();
  const visible = usePageVisible();
  const [list, setList] = useState<ContainerInfo[] | null>(null);
  const [error, setError] = useState<unknown>(null);
  const [loading, setLoading] = useState(false);
  const [reload, setReload] = useState(0);
  const [runningOnly, setRunningOnly] = useState(() => loadFlag(RUNNING_KEY));
  const [stats, setStats] = useState(() => loadFlag(STATS_KEY));

  // 窗口最小化时停止刷新；上一次没读完不会再发下一次。
  useEffect(() => {
    if (!visible) return;
    let stop = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const load = () => {
      setLoading(true);
      dockerApi
        .list(connId, docker.sudo, stats)
        .then((l) => {
          if (stop) return;
          setList(l);
          setError(null);
        })
        .catch((e) => !stop && setError(e))
        .finally(() => {
          if (stop) return;
          setLoading(false);
          timer = setTimeout(load, REFRESH_MS);
        });
    };
    load();
    return () => {
      stop = true;
      clearTimeout(timer);
      setLoading(false);
    };
  }, [connId, docker.sudo, stats, visible, reload]);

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
          shown.map((c) => <ContainerRow key={c.id} c={c} active={c.id === selected} onClick={() => onSelect(c.id === selected ? null : c)} />)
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
        <IconButton label={t("docker.refresh")} size="sm" onClick={() => setReload((n) => n + 1)}>
          <RotateCw size={15} className={cx(loading && "animate-spin")} />
        </IconButton>
      </div>
      <div className="min-h-0 flex-1 overflow-x-hidden overflow-y-auto p-1.5 select-none">{body}</div>
    </div>
  );
}
