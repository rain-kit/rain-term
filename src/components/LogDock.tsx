import { writeText } from "@tauri-apps/plugin-clipboard-manager";
import type { ITheme } from "@xterm/xterm";
import { ArrowDownToLine, ChevronDown, ChevronUp, Copy, Eraser, ListFilter, LoaderCircle, Search, X } from "lucide-react";
import { memo, useEffect, useLayoutEffect, useMemo, useRef, useState, type KeyboardEvent, type ReactNode } from "react";
import { parseAnsi, spanStyle, type AnsiSpan } from "../lib/ansi";
import { errorMessage } from "../lib/api";
import { useI18n } from "../lib/i18n";
import { isEnter } from "../lib/reconnectKey";
import { useSettings, useToast } from "../lib/store";
import { terminalTheme } from "../lib/terminalThemes";
import type { LogLine } from "../lib/types";
import { ResizeHandle, type SizeSpec } from "./Resizer";
import { cx, IconButton, Menu } from "./ui";

/** 终端下方日志区的高度占标签内容区域的比例；容器日志和文件日志共用。 */
export const LOGS_HEIGHT: SizeSpec = { key: "docker.logsDock", initial: 0.4, min: 0.1, max: 0.85 };

/** 最多保留的日志行数，与后端 service/logbuf.rs 的 MAX_LINES 一致。 */
const MAX_LINES = 5000;
const TAILS = [100, 500, 1000, 5000];
const DEFAULT_TAIL = 500;
/** 打开日志后这么久还没有输出，就不再显示“正在读取”。 */
const LOADING_MS = 1500;
const FILTER_KEY = "docker.onlyMatches";

const loadFlag = (key: string) => localStorage.getItem(key) === "1";
const saveFlag = (key: string, v: boolean) => localStorage.setItem(key, v ? "1" : "0");
const loadTail = (key: string) => {
  const n = Number(localStorage.getItem(key));
  return TAILS.includes(n) ? n : DEFAULT_TAIL;
};

/** note 是插在日志中间的提示行；end 和 failed 一定是最后一条。 */
export type DockEvent =
  | { type: "lines"; lines: LogLine[] }
  | { type: "note"; text: string }
  | { type: "end"; text: string }
  | { type: "failed"; error: unknown };

/** 开始读取最近 tail 行并跟随，事件交给 emit；返回停止读取的函数。 */
export type OpenLogs = (tail: number, emit: (e: DockEvent) => void) => Promise<() => void>;

/** 从一行开头取出的时间，rest 是剩下的内容。 */
export type ParseTime = (text: string) => { time: string; rest: string } | null;

interface Row {
  n: number;
  /** 已格式化的本地时间。 */
  time?: string;
  /** 去掉控制序列后的文字，复制时用。 */
  text: string;
  /** text 的小写，搜索时用；提示行为空，不参与搜索。 */
  lower: string;
  spans: AnsiSpan[];
  err?: boolean;
  note?: boolean;
}

function toRow(line: LogLine, n: number, parseTime?: ParseTime): Row {
  const m = parseTime?.(line.text);
  const spans = parseAnsi(m ? m.rest : line.text);
  const text = spans.map((s) => s.text).join("");
  return { n, time: m?.time, text, lower: text.toLowerCase(), spans, err: line.err };
}

/** q 在 text 里不重叠的每次出现的位置。 */
function findAll(text: string, q: string): number[] {
  const out: number[] = [];
  for (let i = text.indexOf(q); i >= 0; i = text.indexOf(q, i + q.length)) out.push(i);
  return out;
}

/** 第几行的第几个匹配。 */
interface Hit {
  n: number;
  k: number;
}

const MARK = "rounded-[2px] bg-amber-300/70 dark:bg-amber-400/40";
const MARK_CUR = "rounded-[2px] bg-orange-500 text-white";

/** 按颜色分段显示，再按搜索匹配切开，匹配的部分高亮；cur 是当前匹配在这一行里的序号。 */
function renderSpans(spans: AnsiSpan[], theme: ITheme, starts: number[] | undefined, len: number, cur: number) {
  const out: ReactNode[] = [];
  let pos = 0;
  for (const s of spans) {
    const style = spanStyle(s, theme);
    let i = 0;
    while (i < s.text.length) {
      const abs = pos + i;
      let end = s.text.length;
      let mark = -1;
      const m = starts ? starts.findIndex((st) => st + len > abs) : -1;
      if (m >= 0) {
        if (starts![m] <= abs) {
          end = Math.min(end, starts![m] + len - pos);
          mark = m;
        } else end = Math.min(end, starts![m] - pos);
      }
      const piece = s.text.slice(i, end);
      out.push(
        mark < 0 ? (
          <span key={out.length} style={style}>
            {piece}
          </span>
        ) : (
          <mark
            key={out.length}
            style={{ ...style, backgroundColor: undefined, color: mark === cur ? undefined : (style?.color ?? "inherit") }}
            className={mark === cur ? MARK_CUR : MARK}
          >
            {piece}
          </mark>
        ),
      );
      i = end;
    }
    pos += s.text.length;
  }
  return out;
}

/** 一行日志，按日志里的颜色控制序列显示颜色；没有指定颜色的部分，标准错误显示为红色。 */
const LogRow = memo(function LogRow({
  row,
  time,
  theme,
  starts,
  len,
  cur,
}: {
  row: Row;
  time: boolean;
  theme: ITheme;
  starts?: number[];
  len: number;
  cur: number;
}) {
  if (row.note)
    return (
      <div data-n={row.n} className="flex items-center gap-2 py-0.5 font-sans text-muted select-none">
        <span className="h-px flex-1 bg-line" />
        {row.text}
        <span className="h-px flex-1 bg-line" />
      </div>
    );
  return (
    <div data-n={row.n} className={cx("break-all whitespace-pre-wrap", row.err && "text-red-600 dark:text-red-400")}>
      {time && row.time && <span className="mr-2 text-muted">{row.time}</span>}
      {renderSpans(row.spans, theme, starts, len, cur)}
    </div>
  );
});

function Note({ children }: { children: ReactNode }) {
  return <div className="px-1 py-6 text-center font-sans leading-relaxed text-muted">{children}</div>;
}

type LogState = { s: "loading" } | { s: "live" } | { s: "end"; text: string } | { s: "failed"; error: unknown };

/**
 * 终端下方的日志区：先显示最近若干行，再跟随新输出；滚到底部时自动跟随，往上翻看时暂停跟随。
 * 放在标签内容区域里作为直接子元素，拖动上边缘调整高度。openKey 变化或切换行数时重新打开。
 */
export default function LogDock({
  title,
  tip,
  openKey,
  open,
  tailKey,
  parseTime,
  showTime = false,
  tools,
  active,
  height,
  onResize,
  onCommit,
  onClose,
}: {
  title: string;
  /** 鼠标悬停在标题上时显示。 */
  tip?: string;
  openKey: string;
  open: OpenLogs;
  /** 记住所选行数的本地存储 key。 */
  tailKey: string;
  /** 从每行开头取出时间；不传时不取。 */
  parseTime?: ParseTime;
  /** 显示取出的时间。 */
  showTime?: boolean;
  /** 行数选择后面额外的工具栏按钮。 */
  tools?: ReactNode;
  /** 所在标签是当前标签；不是时隐藏，日志照常接收。 */
  active: boolean;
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
  const [tail, setTail] = useState(() => loadTail(tailKey));
  const [follow, setFollow] = useState(true);
  const [query, setQuery] = useState("");
  const [onlyMatches, setOnlyMatches] = useState(() => loadFlag(FILTER_KEY));
  const [cur, setCur] = useState<Hit | null>(null);
  const scroller = useRef<HTMLDivElement>(null);
  const input = useRef<HTMLInputElement>(null);
  const seq = useRef(0);
  const openRef = useRef(open);
  openRef.current = open;
  const parseRef = useRef(parseTime);
  parseRef.current = parseTime;

  useEffect(() => {
    setRows([]);
    setState({ s: "loading" });
    setFollow(true);
    let closed = false;
    let stop: (() => void) | undefined;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const push = (add: Row[]) => {
      setRows((r) => {
        const next = r.concat(add);
        return next.length > MAX_LINES ? next.slice(next.length - MAX_LINES) : next;
      });
      setState((s) => (s.s === "loading" ? { s: "live" } : s));
    };
    openRef
      .current(tail, (e) => {
        if (closed) return;
        if (e.type === "lines") push(e.lines.map((l) => toRow(l, seq.current++, parseRef.current)));
        else if (e.type === "note") push([{ n: seq.current++, text: e.text, lower: "", spans: [], note: true }]);
        else if (e.type === "end") setState({ s: "end", text: e.text });
        else setState({ s: "failed", error: e.error });
      })
      .then((s) => {
        if (closed) {
          s();
          return;
        }
        stop = s;
        timer = setTimeout(() => setState((st) => (st.s === "loading" ? { s: "live" } : st)), LOADING_MS);
      })
      .catch((err) => !closed && setState({ s: "failed", error: err }));
    return () => {
      closed = true;
      clearTimeout(timer);
      stop?.();
    };
  }, [openKey, tail]);

  const q = query.toLowerCase();
  const hits = useMemo(() => {
    const byRow = new Map<number, number[]>();
    const list: Hit[] = [];
    if (!q) return { byRow, list };
    for (const r of rows) {
      const starts = findAll(r.lower, q);
      if (!starts.length) continue;
      byRow.set(r.n, starts);
      starts.forEach((_, k) => list.push({ n: r.n, k }));
    }
    return { byRow, list };
  }, [rows, q]);
  const curIdx = cur ? hits.list.findIndex((h) => h.n === cur.n && h.k === cur.k) : -1;
  const shown = q && onlyMatches ? rows.filter((r) => hits.byRow.has(r.n)) : rows;

  // 输入搜索内容时跳到最新的一个匹配。
  useEffect(() => {
    const last = hits.list[hits.list.length - 1];
    setCur(last ? { ...last } : null);
  }, [q]);

  useLayoutEffect(() => {
    const el = scroller.current;
    if (el && follow) el.scrollTop = el.scrollHeight;
  }, [rows, follow, showTime, state, active, onlyMatches]);

  // 跳到当前匹配；跳完后是否还在底部决定是否继续跟随。
  useLayoutEffect(() => {
    const el = scroller.current;
    if (!cur || !el) return;
    el.querySelector(`[data-n="${cur.n}"]`)?.scrollIntoView({ block: "nearest" });
    setFollow(el.scrollHeight - el.scrollTop - el.clientHeight < 4);
  }, [cur]);

  const onScroll = () => {
    const el = scroller.current;
    if (!el) return;
    const atBottom = el.scrollHeight - el.scrollTop - el.clientHeight < 4;
    if (atBottom !== follow) setFollow(atBottom);
  };

  const step = (d: 1 | -1) => {
    const len = hits.list.length;
    if (!len) return;
    const i = curIdx < 0 ? (d > 0 ? 0 : len - 1) : (curIdx + d + len) % len;
    setCur({ ...hits.list[i] });
  };

  const onSearchKey = (e: KeyboardEvent<HTMLInputElement>) => {
    if (isEnter(e)) {
      e.preventDefault();
      step(e.shiftKey ? -1 : 1);
    } else if (e.key === "Escape") {
      e.preventDefault();
      setQuery("");
      scroller.current?.focus();
    }
  };

  const onKeyDown = (e: KeyboardEvent<HTMLElement>) => {
    if ((e.ctrlKey || e.metaKey) && !e.altKey && e.key.toLowerCase() === "f") {
      e.preventDefault();
      input.current?.focus();
      input.current?.select();
    }
  };

  const pickTail = (n: number) => {
    setTail(n);
    localStorage.setItem(tailKey, String(n));
  };
  const toggleOnlyMatches = () => {
    setOnlyMatches(!onlyMatches);
    saveFlag(FILTER_KEY, !onlyMatches);
  };
  const lines = shown.filter((r) => !r.note);
  const copy = () => {
    const text = lines.map((r) => (showTime && r.time ? `${r.time} ${r.text}` : r.text)).join("\n");
    writeText(text).then(() => toast.success(t("logs.copied")), toast.error);
  };

  let notice: ReactNode = null;
  if (state.s === "loading") {
    notice = (
      <Note>
        <LoaderCircle size={16} className="mx-auto mb-2 animate-spin" />
        {t("logs.loading")}
      </Note>
    );
  } else if (state.s === "failed") {
    notice = <div className="py-1 font-sans text-red-600 dark:text-red-400">{errorMessage(state.error)}</div>;
  } else if (state.s === "end") {
    notice = <div className="py-1 font-sans text-muted">{state.text}</div>;
  } else if (!rows.length) {
    notice = <Note>{t("logs.empty")}</Note>;
  } else if (!shown.length) {
    notice = <Note>{t("logs.noMatch")}</Note>;
  }

  return (
    <section
      onKeyDown={onKeyDown}
      className={cx("relative flex shrink-0 flex-col border-t border-line bg-canvas text-xs", !active && "hidden")}
      style={{ height: `${height * 100}%` }}
    >
      <ResizeHandle spec={LOGS_HEIGHT} side="top" size={height} onChange={onResize} onCommit={onCommit} />
      <div className="flex h-9 shrink-0 items-center gap-0.5 border-b border-line pr-1 pl-3 select-none">
        <span className="mr-2 min-w-0 flex-1 truncate font-medium" title={tip ?? title}>
          {title}
        </span>
        <div className="flex h-6.5 w-64 min-w-28 shrink items-center gap-1.5 rounded-md border border-line bg-surface px-2 focus-within:border-accent">
          <Search size={13} className="shrink-0 text-muted" />
          <input
            ref={input}
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            onKeyDown={onSearchKey}
            placeholder={t("logs.search")}
            aria-label={t("logs.search")}
            spellCheck={false}
            className="min-w-0 flex-1 bg-transparent outline-none placeholder:text-muted"
          />
          {query && (
            <span className={cx("shrink-0 tabular-nums", hits.list.length ? "text-muted" : "text-red-600 dark:text-red-400")}>
              {!hits.list.length
                ? t("logs.noMatch")
                : curIdx >= 0
                  ? t("logs.searchCount", { cur: curIdx + 1, total: hits.list.length })
                  : hits.list.length}
            </span>
          )}
        </div>
        <IconButton label={t("logs.searchPrev")} size="xs" disabled={!hits.list.length} onClick={() => step(-1)}>
          <ChevronUp size={14} />
        </IconButton>
        <IconButton label={t("logs.searchNext")} size="xs" disabled={!hits.list.length} onClick={() => step(1)}>
          <ChevronDown size={14} />
        </IconButton>
        <IconButton
          label={t("logs.onlyMatches")}
          size="xs"
          className={cx(onlyMatches && "bg-accent/12 text-accent")}
          onClick={toggleOnlyMatches}
        >
          <ListFilter size={14} />
        </IconButton>
        <span className="mx-1 h-4 border-l border-line" />
        <Menu
          trigger={(open) => (
            <button
              type="button"
              onClick={open}
              className="flex h-6 shrink-0 items-center gap-0.5 rounded-md px-1.5 text-muted transition-colors hover:bg-subtle hover:text-ink"
            >
              {t("logs.tail", { count: tail })}
              <ChevronDown size={12} />
            </button>
          )}
          items={TAILS.map((n) => ({ label: t("logs.tail", { count: n }), checked: n === tail, onClick: () => pickTail(n) }))}
        />
        {tools}
        <IconButton label={t("logs.copy")} size="xs" disabled={!lines.length} onClick={copy}>
          <Copy size={14} />
        </IconButton>
        <IconButton label={t("logs.clear")} size="xs" disabled={!rows.length} onClick={() => setRows([])}>
          <Eraser size={14} />
        </IconButton>
        <IconButton label={t("logs.close")} size="xs" onClick={onClose}>
          <X size={14} />
        </IconButton>
      </div>
      <div
        ref={scroller}
        tabIndex={-1}
        onScroll={onScroll}
        className="min-h-0 flex-1 overflow-y-auto px-3 py-1.5 font-mono text-[12px] leading-[1.5] outline-none select-text"
      >
        {shown.map((r) => (
          <LogRow
            key={r.n}
            row={r}
            time={showTime}
            theme={theme}
            starts={hits.byRow.get(r.n)}
            len={q.length}
            cur={cur?.n === r.n ? cur.k : -1}
          />
        ))}
        {notice}
      </div>
      {!follow && (
        <button
          type="button"
          onClick={() => setFollow(true)}
          className="absolute right-5 bottom-3 flex h-7 items-center gap-1 rounded-full border border-line bg-surface px-2.5 text-ink shadow-md transition-colors hover:bg-subtle"
        >
          <ArrowDownToLine size={13} />
          {t("logs.follow")}
        </button>
      )}
    </section>
  );
}
