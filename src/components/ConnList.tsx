import { Cable, ChevronRight, CopyPlus, Download, FileInput, FolderInput, FolderPlus, Globe, Import, Monitor, MoreHorizontal, Pencil, Play, Plus, Search, Trash2, Upload, Waypoints, X } from "lucide-react";
import { useEffect, useMemo, useRef, useState, type HTMLAttributes, type ReactNode } from "react";
import { connApi } from "../lib/api";
import { loadGroupOrder, loadGroups, saveGroupOrder, saveGroups, sortGroups } from "../lib/groups";
import { colorClass, connAddress, isIncognito, isWindows, jumpRef } from "../lib/format";
import { useI18n } from "../lib/i18n";
import { isEnter } from "../lib/reconnectKey";
import { useConns, useToast, useTunnels } from "../lib/store";
import type { MessageKey } from "../locales/zh-CN";
import type { ConnView } from "../lib/types";
import BackupDialog, { type BackupTask } from "./BackupDialog";
import ConnEditor from "./ConnEditor";
import KindIcon from "./KindIcon";
import { ResizeHandle, useStoredSize, type SizeSpec } from "./Resizer";
import { Button, Confirm, ContextMenu, cx, Dialog, Field, IconButton, IncognitoBadge, Input, Menu, ProdBadge, type MenuItem } from "./ui";

interface Props {
  title: string;
  emptyDesc: string;
  /** 当前激活标签的 key 与所属连接 ID，切换标签时同步左侧选中项。 */
  activeKey?: string | null;
  activeConnId?: string;
  onOpen: (c: ConnView) => void;
}

/** 按下后移动超过这么多像素才开始拖动，避免点击时误触。 */
const DRAG_THRESHOLD = 4;

interface OtherSource {
  kind: string;
  label: MessageKey;
  hint: MessageKey;
  icon: ReactNode;
  run: () => Promise<number | null>;
  /** 主操作读本机保存的会话时，旁边的「选择文件」按钮。 */
  file?: () => Promise<number | null>;
}

/** 会话保存在注册表里的来源：Windows 上直接读本机，也可以选导出的文件；其他系统只能选文件。 */
function registrySource(kind: string, label: MessageKey, hint: MessageKey, fileHint: MessageKey, load: (file: boolean) => Promise<number | null>): OtherSource {
  return isWindows
    ? { kind, label, hint, icon: <Monitor size={16} />, run: () => load(false), file: () => load(true) }
    : { kind, label, hint: fileHint, icon: <FileInput size={16} />, run: () => load(true) };
}

/** 「从其他终端导入」里的来源，图标表示选文件、选文件夹还是读本机。新增一种终端时在这里加一项。 */
const OTHER_SOURCES: OtherSource[] = [
  { kind: "finalshell", label: "conn.importFinalShell", hint: "conn.importFinalShellHint", icon: <FolderInput size={16} />, run: connApi.importFinalShellDir },
  { kind: "moba", label: "conn.importMobaXterm", hint: "conn.importMobaXtermHint", icon: <FileInput size={16} />, run: connApi.importMobaXterm },
  { kind: "openssh", label: "conn.importSshConfig", hint: "conn.importSshConfigHint", icon: <FileInput size={16} />, run: connApi.importSshConfig },
  { kind: "xshell", label: "conn.importXshell", hint: "conn.importXshellHint", icon: <FolderInput size={16} />, run: connApi.importXshell },
  { kind: "securecrt", label: "conn.importSecureCrt", hint: "conn.importSecureCrtHint", icon: <FolderInput size={16} />, run: connApi.importSecureCrt },
  registrySource("putty", "conn.importPutty", "conn.importPuttyHint", "conn.importPuttyFileHint", connApi.importPutty),
  registrySource("winscp", "conn.importWinScp", "conn.importWinScpHint", "conn.importWinScpFileHint", connApi.importWinScp),
  { kind: "mremoteng", label: "conn.importMremoteng", hint: "conn.importMremotengHint", icon: <FileInput size={16} />, run: connApi.importMremoteng },
  { kind: "tabby", label: "conn.importTabby", hint: "conn.importTabbyHint", icon: <FileInput size={16} />, run: connApi.importTabby },
  { kind: "windterm", label: "conn.importWindTerm", hint: "conn.importWindTermHint", icon: <FileInput size={16} />, run: connApi.importWindTerm },
  { kind: "electerm", label: "conn.importElecterm", hint: "conn.importElectermHint", icon: <FileInput size={16} />, run: connApi.importElecterm },
];

function useCollapsed(key: string) {
  const storageKey = `connList.collapsed.${key}`;
  const [collapsed, setCollapsed] = useState<Set<string>>(() => {
    try {
      return new Set(JSON.parse(localStorage.getItem(storageKey) ?? "[]") as string[]);
    } catch {
      return new Set();
    }
  });
  const toggle = (group: string) =>
    setCollapsed((cur) => {
      const next = new Set(cur);
      if (!next.delete(group)) next.add(group);
      localStorage.setItem(storageKey, JSON.stringify([...next]));
      return next;
    });
  return [collapsed, toggle] as const;
}

/** 列表宽度占整体的比例。 */
const WIDTH: SizeSpec = { key: "connList.width", initial: 0.25, min: 0.05, max: 0.6 };

/** 左侧的连接列表：按分组显示，搜索，拖动排序，右键菜单。 */
export default function ConnList({ title, emptyDesc, activeKey, activeConnId, onOpen }: Props) {
  const { t, tx } = useI18n();
  const toast = useToast();
  const { conns, loaded, reorder, move } = useConns();
  const { tunnels, openDialog: openTunnels } = useTunnels();
  const listRef = useRef<HTMLDivElement>(null);
  const [q, setQ] = useState("");
  const [selected, setSelected] = useState<string | null>(null);

  useEffect(() => {
    setSelected(activeConnId ?? null);
    if (!activeConnId) return;
    listRef.current?.querySelector<HTMLElement>(`[data-conn="${CSS.escape(activeConnId)}"]`)?.scrollIntoView({ block: "nearest" });
  }, [activeKey, activeConnId]);
  const [editor, setEditor] = useState<{ open: boolean; conn: ConnView | null; group?: string }>({ open: false, conn: null });
  const [menu, setMenu] = useState<{ at: { x: number; y: number }; conn: ConnView } | null>(null);
  const [deleting, setDeleting] = useState<ConnView | null>(null);
  const deletingTunnels = useMemo(() => (deleting ? tunnels.filter((x) => x.connId === deleting.id) : []), [deleting, tunnels]);
  const [inUse, setInUse] = useState<{ conn: ConnView; users: ConnView[] } | null>(null);
  const [collapsed, toggleGroup] = useCollapsed("ssh");
  /** 拖动中的连接、临时顺序、原分组和要放进的分组。 */
  const [drag, setDrag] = useState<{ id: string; order: string[]; from: string; group: string } | null>(null);
  const [storedGroups, setStoredGroups] = useState(loadGroups);
  const [groupOrder, setGroupOrder] = useState(loadGroupOrder);
  /** 拖动中的分组和临时的分组顺序。 */
  const [groupDrag, setGroupDrag] = useState<{ name: string; order: string[] } | null>(null);
  const [naming, setNaming] = useState(false);
  const [groupName, setGroupName] = useState("");
  const [groupError, setGroupError] = useState("");
  const [otherOpen, setOtherOpen] = useState(false);
  const [backup, setBackup] = useState<BackupTask | null>(null);
  const [width, setWidth, commitWidth] = useStoredSize(WIDTH);

  const filtered = useMemo(() => {
    const s = q.trim().toLowerCase();
    if (!s) return conns;
    return conns.filter((c) => [c.name, connAddress(c), c.group ?? "", c.note ?? ""].some((v) => v.toLowerCase().includes(s)));
  }, [conns, q]);

  // 拖动过程中按临时顺序显示，松开后提交。
  const shown = useMemo(() => {
    if (!drag) return filtered;
    const rank = new Map(drag.order.map((id, i) => [id, i]));
    return [...filtered].sort((a, b) => rank.get(a.id)! - rank.get(b.id)!);
  }, [filtered, drag]);

  // 有名字的分组按首次出现的顺序排在前面，未分组的放最后。
  // 拖动时分组顺序按拖动前算，被拖空的分组和“未分组”也留着，可以拖进去。
  const groups = useMemo(() => {
    const map = new Map<string, ConnView[]>();
    if (drag) {
      for (const c of filtered) map.set(c.group ?? "", []);
      map.set("", []);
    }
    for (const c of shown) {
      const g = drag?.id === c.id ? drag.group : (c.group ?? "");
      if (!map.has(g)) map.set(g, []);
      map.get(g)!.push(c);
    }
    const ungrouped = map.get("");
    map.delete("");
    const list = [...map.entries()];
    if (ungrouped) list.push(["", ungrouped]);
    return list;
  }, [shown, filtered, drag]);

  // 显式新建的分组没有连接时也显示。分组按拖动排好的顺序，没排过的在后面：先是显式新建的，再按连接里的顺序；未分组的放最后。
  const rows = useMemo(() => {
    const qn = q.trim().toLowerCase();
    const byGroup = new Map(groups);
    const seen = new Set<string>();
    const list: [string, ConnView[]][] = [];
    for (const name of storedGroups) {
      const items = byGroup.get(name) ?? [];
      const nameHit = !qn || name.toLowerCase().includes(qn);
      if (items.length > 0 || nameHit) list.push([name, items]);
      seen.add(name);
    }
    for (const [g, items] of groups) {
      if (!g || seen.has(g)) continue;
      list.push([g, items]);
    }
    const order = groupDrag?.order ?? groupOrder;
    const rank = new Map(order.map((g, i) => [g, i]));
    list.sort(([a], [b]) => (rank.get(a) ?? order.length) - (rank.get(b) ?? order.length));
    const ungrouped = byGroup.get("");
    if (ungrouped) list.push(["", ungrouped]);
    return list;
  }, [groups, storedGroups, q, groupOrder, groupDrag]);
  const rowsRef = useRef(rows);
  rowsRef.current = rows;

  const knownGroups = useMemo(() => {
    const names = new Set(storedGroups);
    for (const c of conns) if (c.group) names.add(c.group);
    return names;
  }, [conns, storedGroups]);

  const openNew = (group?: string) => setEditor({ open: true, conn: null, group });

  const saveOrder = (order: string[]) => {
    setGroupOrder(order);
    saveGroupOrder(order);
  };
  /** 全部有名字的分组，按界面上的先后；搜索时没显示出来的也在里面，保存顺序时不会丢掉它们的位置。 */
  const allGroups = useRef<string[]>([]);
  allGroups.current = sortGroups([...knownGroups], groupOrder);

  // 新建的分组放在最后（未分组之前），并滚动到能看见。
  const addGroup = (name: string) => {
    const next = [...storedGroups.filter((g) => g !== name), name];
    setStoredGroups(next);
    saveGroups(next);
    saveOrder([...allGroups.current.filter((g) => g !== name), name]);
    requestAnimationFrame(() =>
      listRef.current?.querySelector(`[data-group-box="${CSS.escape(name)}"]`)?.scrollIntoView({ block: "nearest" }),
    );
  };

  const removeGroup = (name: string) => {
    const next = storedGroups.filter((g) => g !== name);
    setStoredGroups(next);
    saveGroups(next);
    if (groupOrder.includes(name)) saveOrder(groupOrder.filter((g) => g !== name));
  };

  const submitGroup = () => {
    const name = groupName.trim();
    if (!name) {
      setGroupError(t("conn.groupRequired"));
      return;
    }
    if (knownGroups.has(name)) {
      setGroupError(t("conn.groupExists"));
      return;
    }
    addGroup(name);
    setNaming(false);
  };

  const byId = useMemo(() => new Map(conns.map((c) => [c.id, c])), [conns]);
  const searching = !!q.trim();

  const run = async (fn: () => Promise<unknown>, ok?: string) => {
    try {
      await fn();
      if (ok) toast.success(ok);
    } catch (e) {
      toast.error(e);
    }
  };

  const askDelete = (c: ConnView) => {
    const users = conns.filter((x) => jumpRef(x) === c.id);
    if (users.length) setInUse({ conn: c, users });
    else setDeleting(c);
  };

  const importOthers = (load: () => Promise<number | null>) =>
    run(async () => {
      const n = await load();
      if (n !== null) toast.success(t("conn.imported", { count: n }));
    });

  const importBackup = () =>
    run(async () => {
      const path = await connApi.pickImport();
      if (path) setBackup({ mode: "import", path });
    });

  const exportConns = (ids: string[] = []) => setBackup({ mode: "export", ids });

  const itemMenu = (c: ConnView): MenuItem[] => [
    { label: t("common.open"), icon: <Play size={14} />, onClick: () => onOpen(c) },
    { label: t("common.edit"), icon: <Pencil size={14} />, onClick: () => setEditor({ open: true, conn: c }) },
    { label: t("conn.duplicate"), icon: <CopyPlus size={14} />, onClick: () => run(() => connApi.duplicate(c.id), t("conn.duplicated")) },
    ...(c.kind === "ssh" ? [{ label: t("conn.newTunnel"), icon: <Cable size={14} />, onClick: () => openTunnels(c.id) }] : []),
    { label: t("conn.export"), icon: <Upload size={14} />, onClick: () => exportConns([c.id]) },
    { label: t("common.delete"), icon: <Trash2 size={14} />, danger: true, divider: true, onClick: () => askDelete(c) },
  ];

  // 用指针事件拖动排序：Windows 上原生的文件拖放处理会让 WebView 里的 HTML5 拖放失效。
  // 拖到其他分组的连接上就插到那个位置，拖到分组标题上就放到该分组最后。
  const pointer = useRef<{ id: string; x: number; y: number; from: string; group: string; order: string[] | null; over?: string } | null>(null);
  useEffect(() => {
    const groupOf = (id: string) => (id === pointer.current?.id ? pointer.current.group : (byId.get(id)?.group ?? ""));
    /** 按界面上分组的先后排好，保证分组顺序不因为拖动改变。 */
    const byRows = (order: string[]) => {
      const rank = new Map(rowsRef.current.map(([g], i) => [g, i]));
      const at = (id: string) => rank.get(groupOf(id)) ?? rank.size;
      return [...order].sort((a, b) => at(a) - at(b));
    };
    const onMove = (e: PointerEvent) => {
      const p = pointer.current;
      if (!p) return;
      if (!p.order) {
        if (Math.hypot(e.clientX - p.x, e.clientY - p.y) < DRAG_THRESHOLD) return;
        p.order = byRows(conns.map((x) => x.id));
        setDrag({ id: p.id, order: p.order, from: p.from, group: p.group });
      }
      const el = document.elementFromPoint(e.clientX, e.clientY);
      const over = el?.closest<HTMLElement>("[data-conn]")?.dataset.conn;
      const header = el?.closest<HTMLElement>("[data-group]")?.dataset.group;
      // 同一行只插入一次，避免连续移动或松手时反复交换前后位置。
      if (over && over === p.over) return;
      p.over = over;
      const { order } = p;
      let next = order.filter((id) => id !== p.id);
      let group = p.group;
      if (over && over !== p.id) {
        group = byId.get(over)?.group ?? "";
        next.splice(next.indexOf(over) + (order.indexOf(over) > order.indexOf(p.id) ? 1 : 0), 0, p.id);
      } else if (header !== undefined) {
        group = header;
        let last = next.length - 1;
        while (last >= 0 && (byId.get(next[last])?.group ?? "") !== header) last--;
        // 分组里还没有连接时顺序不变，提交时会按分组重新排好。
        if (last >= 0) next.splice(last + 1, 0, p.id);
        else next = order;
      } else return;
      if (group === p.group && next.every((id, i) => id === order[i])) return;
      p.order = next;
      p.group = group;
      setDrag({ id: p.id, order: next, from: p.from, group });
    };
    const end = (e?: PointerEvent) => {
      const p = pointer.current;
      if (!p?.order) {
        pointer.current = null;
        return;
      }
      if (e) {
        // 快速拖动时最后一个移动事件可能还没到达实际落点。
        onMove(e);
        const ids = byRows(p.order);
        if (p.group !== p.from) move(p.id, p.group, ids);
        else reorder(ids);
      }
      pointer.current = null;
      setDrag(null);
    };
    const up = end;
    const cancel = () => end();
    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", up);
    window.addEventListener("pointercancel", cancel);
    window.addEventListener("blur", cancel);
    return () => {
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", up);
      window.removeEventListener("pointercancel", cancel);
      window.removeEventListener("blur", cancel);
    };
  }, [conns, byId, reorder, move]);

  // 拖动分组标题调整分组顺序，经过别的分组就换到它的位置；松开后连接的保存顺序也按分组排好。未分组固定在最后。
  const groupPointer = useRef<{ name: string; x: number; y: number; order: string[] | null } | null>(null);
  /** 刚拖完分组时松开鼠标会触发标题的点击，不能当成折叠。 */
  const groupDragged = useRef(false);
  useEffect(() => {
    const onMove = (e: PointerEvent) => {
      const p = groupPointer.current;
      if (!p) return;
      if (!p.order) {
        if (Math.hypot(e.clientX - p.x, e.clientY - p.y) < DRAG_THRESHOLD) return;
        p.order = allGroups.current;
        setGroupDrag({ name: p.name, order: p.order });
      }
      const over = document.elementFromPoint(e.clientX, e.clientY)?.closest<HTMLElement>("[data-group-box]")?.dataset.groupBox;
      if (!over || over === p.name) return;
      const { order } = p;
      const next = order.filter((g) => g !== p.name);
      next.splice(next.indexOf(over) + (order.indexOf(over) > order.indexOf(p.name) ? 1 : 0), 0, p.name);
      p.order = next;
      setGroupDrag({ name: p.name, order: next });
    };
    const end = (commit: boolean) => () => {
      const p = groupPointer.current;
      groupPointer.current = null;
      if (!p?.order) return;
      setGroupDrag(null);
      groupDragged.current = true;
      setTimeout(() => (groupDragged.current = false));
      if (!commit) return;
      const order = p.order;
      saveOrder(order);
      const rank = new Map(order.map((g, i) => [g, i]));
      const at = (c: ConnView) => (c.group ? (rank.get(c.group) ?? order.length) : order.length + 1);
      const ids = [...conns].sort((a, b) => at(a) - at(b)).map((c) => c.id);
      if (ids.some((id, i) => id !== conns[i].id)) reorder(ids);
    };
    const [up, cancel] = [end(true), end(false)];
    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", up);
    window.addEventListener("pointercancel", cancel);
    window.addEventListener("blur", cancel);
    return () => {
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", up);
      window.removeEventListener("pointercancel", cancel);
      window.removeEventListener("blur", cancel);
    };
  }, [conns, reorder]);

  const dragProps = (c: ConnView): HTMLAttributes<HTMLDivElement> => {
    if (searching) return {};
    return {
      onPointerDown: (e) => {
        const g = c.group ?? "";
        if (e.button === 0) pointer.current = { id: c.id, x: e.clientX, y: e.clientY, from: g, group: g, order: null };
      },
    };
  };

  const item = (c: ConnView) => {
    const ref = jumpRef(c);
    const refConn = ref ? byId.get(ref) : undefined;
    const color = colorClass(c.color);
    return (
      <div
        key={c.id}
        data-conn={c.id}
        {...dragProps(c)}
        onClick={() => setSelected(c.id)}
        onDoubleClick={() => onOpen(c)}
        onContextMenu={(e) => {
          e.preventDefault();
          e.stopPropagation();
          setSelected(c.id);
          setMenu({ at: { x: e.clientX, y: e.clientY }, conn: c });
        }}
        title={c.note || undefined}
        className={cx(
          "group flex items-center gap-2 rounded-lg px-2 py-1.5 select-none",
          selected === c.id ? "bg-accent/10" : "hover:bg-subtle",
          drag?.id === c.id && "opacity-40",
        )}
      >
        <KindIcon kind={c.kind} />
        <div className="min-w-0 flex-1">
          <div className="flex items-center gap-1.5">
            {color && <span className={cx("size-2 shrink-0 rounded-full", color)} />}
            <span className={cx("truncate text-[13px] font-medium", c.production && "text-red-600 dark:text-red-400")}>{c.name}</span>
            {c.production && <ProdBadge />}
            {isIncognito(c) && <IncognitoBadge />}
          </div>
          <div className="truncate font-mono text-[11px] text-muted">{connAddress(c)}</div>
        </div>
        {ref && (
          <span className="shrink-0 text-muted" title={t("conn.viaJump", { name: refConn?.name ?? t("conn.missing") })}>
            <Waypoints size={13} />
          </span>
        )}
        {c.proxy && (
          <span className="shrink-0 text-muted" title={t("conn.viaProxy")}>
            <Globe size={13} />
          </span>
        )}
      </div>
    );
  };

  return (
    <aside
      className={cx("relative flex min-w-0 shrink-0 flex-col border-r border-line bg-surface/60", (drag || groupDrag) && "cursor-grabbing")}
      style={{ width: `${width * 100}%` }}
    >
      <ResizeHandle spec={WIDTH} side="right" size={width} onChange={setWidth} onCommit={commitWidth} />
      <div className="shrink-0 px-3 pt-2.5">
        <Input
          className="h-8 text-[13px]"
          placeholder={t("conn.search")}
          value={q}
          onChange={(e) => setQ(e.target.value)}
          suffix={<Search size={13} className="mr-1.5 text-muted" />}
        />
      </div>
      <div className="flex h-11 shrink-0 items-center gap-1 pr-2 pl-4">
        <span className="flex-1 truncate text-xs font-semibold tracking-wide text-muted">{title}</span>
        <Menu
          items={[
            { label: t("conn.new"), icon: <Plus size={14} />, onClick: () => openNew() },
            {
              label: t("conn.newGroup"),
              icon: <FolderPlus size={14} />,
              onClick: () => {
                setGroupName("");
                setGroupError("");
                setNaming(true);
              },
            },
          ]}
          trigger={(open) => (
            <IconButton label={t("conn.add")} size="sm" onClick={open}>
              <Plus size={16} />
            </IconButton>
          )}
        />
        <Menu
          items={[
            { label: t("conn.exportAll"), icon: <Upload size={14} />, onClick: () => exportConns() },
            { label: t("conn.import"), icon: <Download size={14} />, onClick: importBackup },
            { label: t("conn.importOthers"), icon: <Import size={14} />, onClick: () => setOtherOpen(true) },
          ]}
          trigger={(open) => (
            <IconButton label={t("common.more")} size="sm" onClick={open}>
              <MoreHorizontal size={16} />
            </IconButton>
          )}
        />
      </div>

      <div ref={listRef} className="min-h-0 flex-1 overflow-y-auto px-2 pb-3">
        {loaded && conns.length === 0 && storedGroups.length === 0 ? (
          <div className="flex flex-col items-center px-3 pt-10 text-center">
            <div className="text-[13px] font-medium">{t("conn.empty")}</div>
            <div className="mt-1 text-xs text-muted">{emptyDesc}</div>
            <Button className="mt-4" size="sm" variant="primary" icon={<Plus size={14} />} onClick={() => openNew()}>
              {t("conn.new")}
            </Button>
          </div>
        ) : rows.length === 0 && searching ? (
          <div className="px-3 pt-10 text-center text-xs text-muted">{t("conn.noMatch")}</div>
        ) : (
          rows.map(([g, list]) => {
            // 只有未分组的连接时不显示分组标题。
            if (!g && rows.length === 1) return <div key="">{list.map(item)}</div>;
            const folded = collapsed.has(g) && !searching;
            const target = !!drag && drag.group === g && drag.group !== drag.from;
            return (
              <div
                key={g}
                data-group-box={g}
                className={cx(
                  "group/g mb-1 rounded-lg",
                  target && "bg-accent/10 ring-1 ring-accent/40",
                  groupDrag?.name === g && "bg-subtle opacity-60",
                )}
              >
                <div
                  data-group={g}
                  title={g && !searching ? t("conn.groupDragHint") : undefined}
                  onPointerDown={(e) => {
                    if (g && !searching && e.button === 0) groupPointer.current = { name: g, x: e.clientX, y: e.clientY, order: null };
                  }}
                  onClickCapture={(e) => {
                    if (!groupDragged.current) return;
                    e.stopPropagation();
                    e.preventDefault();
                  }}
                  className="flex items-center gap-0.5 rounded-md pr-0.5 text-[11px] font-semibold tracking-wide text-muted select-none"
                >
                  <button
                    className="flex min-w-0 flex-1 items-center gap-1 rounded-md px-1.5 py-1 text-left hover:text-ink"
                    onClick={() => toggleGroup(g)}
                  >
                    <ChevronRight size={13} className={cx("shrink-0 transition-transform", !folded && "rotate-90")} />
                    <span className="truncate">{g || t("conn.ungrouped")}</span>
                    <span className="ml-auto font-normal tabular-nums">{list.length}</span>
                  </button>
                  {g && (
                    <button
                      className="flex size-5 shrink-0 items-center justify-center rounded text-muted hover:bg-subtle hover:text-ink"
                      title={t("conn.newInGroup")}
                      onClick={() => openNew(g)}
                    >
                      <Plus size={12} />
                    </button>
                  )}
                  {g && list.length === 0 && (
                    <button
                      className="flex size-5 shrink-0 items-center justify-center rounded text-muted opacity-0 hover:bg-subtle hover:text-ink group-hover/g:opacity-100"
                      title={t("conn.deleteGroup")}
                      onClick={() => removeGroup(g)}
                    >
                      <X size={12} />
                    </button>
                  )}
                </div>
                {!folded && list.map(item)}
              </div>
            );
          })
        )}
      </div>

      <ContextMenu at={menu?.at ?? null} items={menu ? itemMenu(menu.conn) : []} onClose={() => setMenu(null)} />

      <ConnEditor open={editor.open} conn={editor.conn} group={editor.group} onClose={() => setEditor((s) => ({ ...s, open: false }))} />

      <BackupDialog task={backup} onClose={() => setBackup(null)} />

      <Dialog open={otherOpen} onClose={() => setOtherOpen(false)} title={t("conn.importOthers")} width="max-w-md">
        <p className="mb-2 text-sm text-muted">{t("conn.importOthersHint")}</p>
        <div className="mb-2 flex flex-col gap-1">
          {OTHER_SOURCES.map((src) => {
            const start = (load: () => Promise<number | null>) => {
              setOtherOpen(false);
              importOthers(load);
            };
            return (
              <div key={src.kind} className="flex items-center rounded-lg hover:bg-subtle">
                <button className="flex min-w-0 flex-1 items-center gap-3 px-2 py-2 text-left" onClick={() => start(src.run)}>
                  <span className="flex size-8 shrink-0 items-center justify-center rounded-lg bg-subtle text-muted">{src.icon}</span>
                  <span className="min-w-0 flex-1">
                    <span className="block text-sm font-medium">{t(src.label)}</span>
                    <span className="block text-xs text-muted">{t(src.hint)}</span>
                  </span>
                  {!src.file && <ChevronRight size={14} className="shrink-0 text-muted" />}
                </button>
                {src.file && (
                  <button
                    className="mr-1.5 shrink-0 rounded-md px-2 py-1 text-xs text-accent hover:bg-surface"
                    onClick={() => start(src.file!)}
                  >
                    {t("conn.importFromFile")}
                  </button>
                )}
              </div>
            );
          })}
        </div>
      </Dialog>

      <Dialog
        open={naming}
        onClose={() => setNaming(false)}
        title={t("conn.newGroup")}
        width="max-w-sm"
        footer={
          <>
            <Button onClick={() => setNaming(false)}>{t("common.cancel")}</Button>
            <Button variant="primary" onClick={submitGroup}>
              {t("common.confirm")}
            </Button>
          </>
        }
      >
        <Field label={t("conn.groupName")} error={groupError}>
          <Input
            autoFocus
            placeholder={t("conn.groupNamePlaceholder")}
            value={groupName}
            invalid={!!groupError}
            onChange={(e) => {
              setGroupName(e.target.value);
              if (groupError) setGroupError("");
            }}
            onKeyDown={(e) => {
              if (isEnter(e)) submitGroup();
            }}
          />
        </Field>
      </Dialog>

      <Confirm
        open={!!deleting}
        title={t("conn.deleteTitle")}
        message={
          <>
            {tx("conn.deleteMessage", { name: <span className="font-medium text-ink">{deleting?.name}</span> })}
            {deletingTunnels.length > 0 && (
              <>
                <div className="mt-2.5">{t("conn.deleteTunnels", { count: deletingTunnels.length })}</div>
                <ul className="mt-1.5 flex max-h-40 flex-col gap-1 overflow-y-auto">
                  {deletingTunnels.map((x) => (
                    <li key={x.id} className="flex items-center gap-2 rounded-lg bg-subtle/60 px-2.5 py-1.5 text-ink">
                      <Cable size={13} className="shrink-0 text-muted" />
                      <span className="truncate">{x.name}</span>
                    </li>
                  ))}
                </ul>
              </>
            )}
          </>
        }
        confirmText={t("common.delete")}
        danger
        onConfirm={() => deleting && run(() => connApi.remove(deleting.id), t("conn.deleted"))}
        onClose={() => setDeleting(null)}
      />

      <Dialog
        open={!!inUse}
        onClose={() => setInUse(null)}
        title={t("conn.inUseTitle")}
        width="max-w-sm"
        footer={<Button onClick={() => setInUse(null)}>{t("common.close")}</Button>}
      >
        <div className="text-sm text-muted">{tx("conn.inUseMessage", { name: <span className="font-medium text-ink">{inUse?.conn.name}</span> })}</div>
        <ul className="mt-2 mb-1 flex flex-col gap-1">
          {inUse?.users.map((u) => (
            <li key={u.id} className="flex items-center gap-2 text-sm">
              <KindIcon kind={u.kind} />
              <span className="truncate">{u.name}</span>
            </li>
          ))}
        </ul>
      </Dialog>
    </aside>
  );
}
