import { VenetianMask, X } from "lucide-react";
import { useEffect, useRef, useState, type ReactNode } from "react";
import { useI18n } from "../lib/i18n";
import { ContextMenu, cx, type MenuItem } from "./ui";

/** idle：从上次的工作区恢复、还没有连接。 */
export type TabStatus = "idle" | "connecting" | "connected" | "closed";

export interface TabItem {
  key: string;
  title: string;
  icon?: ReactNode;
  status?: TabStatus;
  /** 生产环境的连接，标签显示红色。 */
  danger?: boolean;
  /** 无痕模式的连接，标签显示面具图标。 */
  incognito?: boolean;
}

const dot: Record<TabStatus, string> = {
  idle: "border border-zinc-400 dark:border-zinc-500",
  connecting: "bg-amber-500 animate-pulse",
  connected: "bg-emerald-500",
  closed: "bg-zinc-400 dark:bg-zinc-500",
};

/** 按下后横向移动超过这么多像素才开始拖动，避免点击时误触。 */
const DRAG_THRESHOLD = 4;

/** 右侧标签栏：点击切换，中键或关闭按钮关闭，拖动排序，右键菜单。 */
export default function TabBar({
  tabs,
  active,
  onSelect,
  onClose,
  onReorder,
  menu,
  actions,
}: {
  tabs: TabItem[];
  active: string | null;
  onSelect: (key: string) => void;
  onClose: (key: string) => void;
  onReorder: (keys: string[]) => void;
  /** 标签的右键菜单。 */
  menu: (key: string) => MenuItem[];
  /** 标签栏最右边的按钮。 */
  actions?: ReactNode;
}) {
  const { t } = useI18n();
  const bar = useRef<HTMLDivElement>(null);
  const [drag, setDrag] = useState<{ key: string; order: string[] } | null>(null);
  const [ctx, setCtx] = useState<{ at: { x: number; y: number }; key: string } | null>(null);

  // 用指针事件拖动排序：Windows 上原生的文件拖放处理会让 WebView 里的 HTML5 拖放失效。
  const pointer = useRef<{ key: string; x: number; order: string[] | null } | null>(null);
  const latest = useRef({ keys: [] as string[], onReorder });
  latest.current = { keys: tabs.map((x) => x.key), onReorder };
  useEffect(() => {
    const move = (e: PointerEvent) => {
      const p = pointer.current;
      if (!p) return;
      if (!p.order) {
        if (Math.abs(e.clientX - p.x) < DRAG_THRESHOLD) return;
        p.order = latest.current.keys;
        setDrag({ key: p.key, order: p.order });
      }
      const els = [...(bar.current?.querySelectorAll<HTMLElement>("[data-tab]") ?? [])];
      const el = els.find((x) => {
        const r = x.getBoundingClientRect();
        return e.clientX >= r.left && e.clientX < r.right;
      });
      const over = el?.dataset.tab;
      if (!el || !over || over === p.key) return;
      const { order } = p;
      const right = order.indexOf(over) > order.indexOf(p.key);
      // 越过目标标签的中线才交换，宽度不同的标签交换后不会来回跳。
      const r = el.getBoundingClientRect();
      if (right ? e.clientX < r.left + r.width / 2 : e.clientX > r.left + r.width / 2) return;
      const next = order.filter((k) => k !== p.key);
      next.splice(next.indexOf(over) + (right ? 1 : 0), 0, p.key);
      p.order = next;
      setDrag({ key: p.key, order: next });
    };
    const end = (commit: boolean) => () => {
      const p = pointer.current;
      pointer.current = null;
      if (!p?.order) return;
      if (commit) latest.current.onReorder(p.order);
      setDrag(null);
    };
    const [up, cancel] = [end(true), end(false)];
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerup", up);
    window.addEventListener("pointercancel", cancel);
    window.addEventListener("blur", cancel);
    return () => {
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerup", up);
      window.removeEventListener("pointercancel", cancel);
      window.removeEventListener("blur", cancel);
    };
  }, []);

  // 切换到新标签或标签较多溢出时，把当前标签滚进可视区域。
  useEffect(() => {
    if (!active || !bar.current) return;
    bar.current.querySelector<HTMLElement>(`[data-tab="${CSS.escape(active)}"]`)?.scrollIntoView({
      block: "nearest",
      inline: "nearest",
    });
  }, [active]);

  const byKey = new Map(tabs.map((x) => [x.key, x]));
  const shown = drag ? drag.order.map((k) => byKey.get(k)).filter((x) => x !== undefined) : tabs;

  return (
    <div className="flex h-9 shrink-0 bg-subtle/85 shadow-[inset_0_-1px_0_0_var(--color-line)] dark:bg-canvas">
      <div
        ref={bar}
        onWheel={(e) => {
          if (e.deltaY && !e.deltaX && bar.current) bar.current.scrollLeft += e.deltaY;
        }}
        className={cx(
          "flex min-w-0 flex-1 items-end gap-0.5 overflow-x-auto px-1.5 [scrollbar-width:none] [&::-webkit-scrollbar]:hidden",
          drag && "cursor-grabbing",
        )}
      >
        {shown.map((tab, i) => {
          const isActive = tab.key === active;
          const nextInactive = i < shown.length - 1 && shown[i + 1].key !== active;
          const tone = tab.danger ? "danger" : tab.incognito ? "incognito" : "normal";
          return (
            <div
              key={tab.key}
              data-tab={tab.key}
              title={tab.status ? `${tab.title} · ${t(`terminal.status.${tab.status}` as const)}` : tab.title}
              onPointerDown={(e) => {
                if (e.button === 0) pointer.current = { key: tab.key, x: e.clientX, order: null };
              }}
              onMouseDown={(e) => {
                if (e.button === 1) {
                  e.preventDefault();
                  onClose(tab.key);
                } else if (e.button === 0) onSelect(tab.key);
              }}
              onContextMenu={(e) => {
                e.preventDefault();
                onSelect(tab.key);
                setCtx({ at: { x: e.clientX, y: e.clientY }, key: tab.key });
              }}
              className={cx(
                "group relative flex max-w-52 min-w-28 shrink-0 cursor-default items-center gap-1.5 rounded-t-lg pr-1 pl-2.5 text-[13px] select-none",
                isActive
                  ? cx(
                      "z-10 h-8 overflow-hidden border-x bg-surface bg-linear-to-b to-transparent font-semibold shadow-[0_1px_4px_rgba(0,0,0,0.08)] dark:bg-subtle dark:shadow-[0_1px_6px_rgba(0,0,0,0.45)]",
                      tone === "danger"
                        ? "border-red-500/35 from-red-500/15 via-red-500/4 text-red-600 dark:border-red-400/40 dark:from-red-500/24 dark:via-red-500/7 dark:text-red-400"
                        : tone === "incognito"
                          ? "border-indigo-500/35 from-indigo-500/15 via-indigo-500/4 text-indigo-600 dark:border-indigo-400/40 dark:from-indigo-500/24 dark:via-indigo-500/7 dark:text-indigo-300"
                          : "border-line from-accent/12 via-accent/3 text-ink dark:border-zinc-700 dark:from-accent/22 dark:via-accent/6",
                    )
                  : cx(
                      "mb-px h-7",
                      tone === "danger"
                        ? "bg-red-500/6 text-red-600/75 hover:bg-red-500/12 hover:text-red-600 dark:bg-red-500/10 dark:text-red-400/75 dark:hover:bg-red-500/16 dark:hover:text-red-300"
                        : tone === "incognito"
                          ? "bg-indigo-500/6 text-indigo-600/75 hover:bg-indigo-500/12 hover:text-indigo-600 dark:bg-indigo-500/10 dark:text-indigo-400/75 dark:hover:bg-indigo-500/16 dark:hover:text-indigo-300"
                          : "text-muted hover:bg-surface/75 hover:text-ink dark:hover:bg-surface",
                      nextInactive &&
                        "after:pointer-events-none after:absolute after:top-1.5 after:-right-[1.5px] after:bottom-1.5 after:w-px after:bg-line hover:after:opacity-0 [&:has(+_:hover)]:after:opacity-0",
                    ),
              )}
            >
              {isActive && (
                <span
                  className={cx(
                    "pointer-events-none absolute inset-x-0 top-0 h-[3px]",
                    tone === "danger" ? "bg-red-500" : tone === "incognito" ? "bg-indigo-500 dark:bg-indigo-400" : "bg-accent",
                  )}
                />
              )}
              {tab.status && (
                <span className={cx("size-1.5 shrink-0 rounded-full", dot[tab.status], !isActive && "opacity-60 group-hover:opacity-100")} />
              )}
              {tab.incognito && (
                <VenetianMask
                  size={13}
                  className={cx("shrink-0 text-indigo-500 dark:text-indigo-400", !isActive && "opacity-70 group-hover:opacity-100")}
                />
              )}
              {tab.icon && (
                <span className={cx("flex shrink-0", isActive && tone === "normal" && "text-accent", !isActive && "opacity-65 group-hover:opacity-100")}>
                  {tab.icon}
                </span>
              )}
              <span className="min-w-0 flex-1 truncate">{tab.title}</span>
              <button
                aria-label={t("terminal.closeTab")}
                title={t("terminal.closeTab")}
                onPointerDown={(e) => e.stopPropagation()}
                onMouseDown={(e) => e.stopPropagation()}
                onClick={() => onClose(tab.key)}
                className={cx(
                  "flex size-5 shrink-0 items-center justify-center rounded text-muted hover:bg-black/8 hover:text-ink dark:hover:bg-white/10",
                  !isActive && "opacity-0 group-hover:opacity-100",
                )}
              >
                <X size={13} />
              </button>
            </div>
          );
        })}
      </div>
      {actions && <div className="flex shrink-0 items-center gap-0.5 px-1.5">{actions}</div>}
      <ContextMenu at={ctx?.at ?? null} items={ctx ? menu(ctx.key) : []} onClose={() => setCtx(null)} />
    </div>
  );
}
