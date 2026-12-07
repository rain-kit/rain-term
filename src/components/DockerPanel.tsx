import { writeText } from "@tauri-apps/plugin-clipboard-manager";
import { ArrowDownToLine, ChevronDown, Clock, Copy, Eraser, Gauge, ListFilter, LoaderCircle, RotateCw, X } from "lucide-react";
import type { ITheme } from "@xterm/xterm";
import { memo, useEffect, useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { parseAnsi, spanStyle, type AnsiSpan } from "../lib/ansi";
import { dockerApi, errorMessage } from "../lib/api";
import { formatBytes, formatLogTime, formatPercent } from "../lib/format";
import { useI18n } from "../lib/i18n";
import { useSettings, useToast } from "../lib/store";
import { terminalTheme } from "../lib/terminalThemes";
import type { ContainerInfo, DockerInfo, LogLine } from "../lib/types";
import { usePageVisible } from "../lib/visible";
import { ResizeHandle, useStoredSize, type SizeSpec } from "./Resizer";
import { cx, IconButton, Menu } from "./ui";

/** 侧栏可见时刷新容器列表的间隔。 */
const REFRESH_MS = 5000;
/** 最多保留的日志行数，与后端 service/docker.rs 的 MAX_LINES 一致。 */
const MAX_LINES = 5000;
const TAILS = [100, 500, 1000, 5000];
const DEFAULT_TAIL = 500;
/** 打开日志后这么久还没有输出，就不再显示“正在读取”。 */
const LOADING_MS = 1500;
const RUNNING_KEY = "docker.runningOnly";
const STATS_KEY = "docker.stats";
const TIME_KEY = "docker.timestamps";
const TAIL_KEY = "docker.tail";
/** 日志区占容器列表和日志总高度的比例。 */
const LOGS_HEIGHT: SizeSpec = { key: "docker.logsHeight", initial: 0.6, min: 0.15, max: 0.9 };

const loadFlag = (key: string) => localStorage.getItem(key) === "1";
const saveFlag = (key: string, v: boolean) => localStorage.setItem(key, v ? "1" : "0");
const loadTail = () => {
  const n = Number(localStorage.getItem(TAIL_KEY));
  return TAILS.includes(n) ? n : DEFAULT_TAIL;
};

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

/** docker logs -t 加在每行开头的时间戳。 */
const STAMP = /^(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d+)?(?:Z|[+-]\d\d:\d\d)) ?/;

interface Row {
  n: number;
  /** 已格式化的本地时间。 */
  time?: string;
  /** 去掉控制序列后的文字，复制时用。 */
  text: string;
  spans: AnsiSpan[];
  err?: boolean;
}

function toRow(line: LogLine, n: number): Row {
  const m = STAMP.exec(line.text);
  const spans = parseAnsi(m ? line.text.slice(m[0].length) : line.text);
  return { n, time: m ? formatLogTime(m[1]) : undefined, text: spans.map((s) => s.text).join(""), spans, err: line.err };
}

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

/** 一行日志，按日志里的颜色控制序列显示颜色；没有指定颜色的部分，标准错误显示为红色。 */
const LogRow = memo(function LogRow({ row, time, theme }: { row: Row; time: boolean; theme: ITheme }) {
  return (
    <div className={cx("break-all whitespace-pre-wrap", row.err && "text-red-600 dark:text-red-400")}>
      {time && row.time && <span className="mr-2 text-muted">{row.time}</span>}
      {row.spans.map((s, i) => (
        <span key={i} style={spanStyle(s, theme)}>
          {s.text}
        </span>
      ))}
    </div>
  );
});

type LogState = { s: "loading" } | { s: "live" } | { s: "end"; code?: number } | { s: "failed"; error: unknown };

/** 一个容器的日志：先显示最近若干行，再跟随新输出；滚到底部时自动跟随，往上翻看时暂停跟随。 */
function LogView({
  connId,
  sudo,
  container,
  name,
  height,
  onResize,
  onCommit,
  onClose,
}: {
  connId: string;
  sudo: boolean;
  container: string;
  name: string;
  height: number;
  onResize: (v: number) => void;
  onCommit: (v: number) => void;
  onClose: () => void;
}) {
  const { t } = useI18n();
  const toast = useToast();
  const { dark } = useSettings();
  // 日志区背景跟随界面明暗，颜色也用跟随界面明暗的那套终端配色。
  const theme = terminalTheme("auto", dark);
  const [rows, setRows] = useState<Row[]>([]);
  const [state, setState] = useState<LogState>({ s: "loading" });
  const [tail, setTail] = useState(loadTail);
  const [time, setTime] = useState(() => loadFlag(TIME_KEY));
  const [follow, setFollow] = useState(true);
  const scroller = useRef<HTMLDivElement>(null);
  const seq = useRef(0);

  useEffect(() => {
    setRows([]);
    setState({ s: "loading" });
    setFollow(true);
    let closed = false;
    let id: string | null = null;
    let timer: ReturnType<typeof setTimeout> | undefined;
    dockerApi
      .logsOpen(connId, container, tail, sudo, (e) => {
        if (closed) return;
        if (e.type === "lines") {
          const add = e.lines.map((l) => toRow(l, seq.current++));
          setRows((r) => {
            const next = r.concat(add);
            return next.length > MAX_LINES ? next.slice(next.length - MAX_LINES) : next;
          });
          setState((s) => (s.s === "loading" ? { s: "live" } : s));
        } else if (e.type === "end") setState({ s: "end", code: e.code });
        else setState({ s: "failed", error: e.error });
      })
      .then((x) => {
        if (closed) {
          dockerApi.logsClose(x).catch(() => {});
          return;
        }
        id = x;
        timer = setTimeout(() => setState((s) => (s.s === "loading" ? { s: "live" } : s)), LOADING_MS);
      })
      .catch((err) => !closed && setState({ s: "failed", error: err }));
    return () => {
      closed = true;
      clearTimeout(timer);
      if (id) dockerApi.logsClose(id).catch(() => {});
    };
  }, [connId, container, tail, sudo]);

  useLayoutEffect(() => {
    const el = scroller.current;
    if (el && follow) el.scrollTop = el.scrollHeight;
  }, [rows, follow, time, state]);

  const onScroll = () => {
    const el = scroller.current;
    if (!el) return;
    const atBottom = el.scrollHeight - el.scrollTop - el.clientHeight < 4;
    if (atBottom !== follow) setFollow(atBottom);
  };

  const pickTail = (n: number) => {
    setTail(n);
    localStorage.setItem(TAIL_KEY, String(n));
  };
  const toggleTime = () => {
    setTime(!time);
    saveFlag(TIME_KEY, !time);
  };
  const copy = () => {
    const text = rows.map((r) => (time && r.time ? `${r.time} ${r.text}` : r.text)).join("\n");
    writeText(text).then(() => toast.success(t("docker.logsCopied")), toast.error);
  };

  let notice: ReactNode = null;
  if (state.s === "loading") {
    notice = (
      <Note>
        <LoaderCircle size={16} className="mx-auto mb-2 animate-spin" />
        {t("docker.logsLoading")}
      </Note>
    );
  } else if (state.s === "failed") {
    notice = <div className="py-1 font-sans text-red-600 dark:text-red-400">{errorMessage(state.error)}</div>;
  } else if (state.s === "end") {
    notice = (
      <div className="py-1 font-sans text-muted">
        {state.code ? t("docker.logsEndedCode", { code: state.code }) : t("docker.logsEnded")}
      </div>
    );
  } else if (!rows.length) {
    notice = <Note>{t("docker.logsEmpty")}</Note>;
  }

  return (
    <section className="relative flex shrink-0 flex-col border-t border-line bg-canvas" style={{ height: `${height * 100}%` }}>
      <ResizeHandle spec={LOGS_HEIGHT} side="top" size={height} onChange={onResize} onCommit={onCommit} />
      <div className="flex h-8 shrink-0 items-center gap-0.5 border-b border-line pr-1 pl-3">
        <span className="min-w-0 flex-1 truncate font-medium" title={name}>
          {t("docker.logs")} · {name}
        </span>
        <Menu
          trigger={(open) => (
            <button
              type="button"
              onClick={open}
              className="flex h-6 shrink-0 items-center gap-0.5 rounded-md px-1.5 text-muted transition-colors hover:bg-subtle hover:text-ink"
            >
              {t("docker.tail", { count: tail })}
              <ChevronDown size={12} />
            </button>
          )}
          items={TAILS.map((n) => ({ label: t("docker.tail", { count: n }), checked: n === tail, onClick: () => pickTail(n) }))}
        />
        <IconButton label={t("docker.timestamps")} size="xs" className={cx(time && "bg-accent/12 text-accent")} onClick={toggleTime}>
          <Clock size={14} />
        </IconButton>
        <IconButton label={t("docker.copyLogs")} size="xs" disabled={!rows.length} onClick={copy}>
          <Copy size={14} />
        </IconButton>
        <IconButton label={t("docker.clearLogs")} size="xs" disabled={!rows.length} onClick={() => setRows([])}>
          <Eraser size={14} />
        </IconButton>
        <IconButton label={t("docker.closeLogs")} size="xs" onClick={onClose}>
          <X size={14} />
        </IconButton>
      </div>
      <div
        ref={scroller}
        onScroll={onScroll}
        className="min-h-0 flex-1 overflow-y-auto px-2.5 py-1.5 font-mono text-[11.5px] leading-[1.5] select-text"
      >
        {rows.map((r) => (
          <LogRow key={r.n} row={r} time={time} theme={theme} />
        ))}
        {notice}
      </div>
      {!follow && (
        <button
          type="button"
          onClick={() => setFollow(true)}
          className="absolute right-4 bottom-3 flex h-7 items-center gap-1 rounded-full border border-line bg-surface px-2.5 text-ink shadow-md transition-colors hover:bg-subtle"
        >
          <ArrowDownToLine size={13} />
          {t("docker.follow")}
        </button>
      )}
    </section>
  );
}

/** 侧栏里的容器：上面是容器列表，点击容器后下面显示它的日志。只用终端已建立的 SSH 连接。 */
export default function DockerPanel({ connId, docker }: { connId: string; docker: DockerInfo }) {
  const { t } = useI18n();
  const visible = usePageVisible();
  const [list, setList] = useState<ContainerInfo[] | null>(null);
  const [error, setError] = useState<unknown>(null);
  const [loading, setLoading] = useState(false);
  const [reload, setReload] = useState(0);
  const [runningOnly, setRunningOnly] = useState(() => loadFlag(RUNNING_KEY));
  const [stats, setStats] = useState(() => loadFlag(STATS_KEY));
  const [selected, setSelected] = useState<{ id: string; name: string } | null>(null);
  const [height, setHeight, commitHeight] = useStoredSize(LOGS_HEIGHT);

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
          shown.map((c) => (
            <ContainerRow
              key={c.id}
              c={c}
              active={c.id === selected?.id}
              onClick={() => setSelected(c.id === selected?.id ? null : { id: c.id, name: c.name })}
            />
          ))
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
      <div className="relative flex min-h-0 flex-1 flex-col">
        <div className="min-h-0 flex-1 overflow-x-hidden overflow-y-auto p-1.5 select-none">{body}</div>
        {selected && (
          <LogView
            key={selected.id}
            connId={connId}
            sudo={docker.sudo}
            container={selected.id}
            name={selected.name}
            height={height}
            onResize={setHeight}
            onCommit={commitHeight}
            onClose={() => setSelected(null)}
          />
        )}
      </div>
    </div>
  );
}
