import { Cable, Play, Plus, Search, Square } from "lucide-react";
import { useMemo, useState, type DragEvent, type HTMLAttributes, type ReactNode } from "react";
import { tunnelApi } from "../../lib/api";
import { isTunnelActive } from "../../lib/format";
import { useI18n } from "../../lib/i18n";
import { useConns, useToast, useTunnels } from "../../lib/store";
import type { TunnelView } from "../../lib/types";
import { Button, Empty, Input } from "../ui";
import PageBar from "./PageBar";
import TunnelCard from "./TunnelCard";

/** 全部启动，有启动失败的隧道时提示名称和原因。 */
export function useStartAll() {
  const { t, tm } = useI18n();
  const toast = useToast();
  return async () => {
    try {
      const failed = await tunnelApi.startAll();
      const names = Object.keys(failed);
      if (names.length) {
        const list = names.map((name) => t("tunnel.failedItem", { name, error: tm(failed[name]) })).join(t("tunnel.failedSep"));
        toast.error(t("tunnel.startFailed", { count: names.length, list }));
      }
    } catch (e) {
      toast.error(e);
    }
  };
}

/** 隧道卡片列表，可以拖动排序。 */
export default function TunnelsPage({ nav, onEdit }: { nav: ReactNode; onEdit: (t: TunnelView | null) => void }) {
  const { t } = useI18n();
  const { tunnels, loaded, reorder } = useTunnels();
  const { conns } = useConns();
  const toast = useToast();
  const startAll = useStartAll();
  const [q, setQ] = useState("");
  const [dragId, setDragId] = useState<string | null>(null);
  const [order, setOrder] = useState<string[] | null>(null);

  const filtered = useMemo(() => {
    const s = q.trim().toLowerCase();
    if (!s) return tunnels;
    const byId = new Map(conns.map((c) => [c.id, c]));
    return tunnels.filter((x) => {
      const c = byId.get(x.connId);
      return [x.name, c?.name ?? "", c?.host ?? "", x.targetHost ?? "", String(x.listenPort), String(x.targetPort ?? "")].some((v) =>
        v.toLowerCase().includes(s),
      );
    });
  }, [tunnels, conns, q]);

  // 拖动过程中按临时顺序显示，松开后提交。
  const shown = order ? order.map((id) => filtered.find((x) => x.id === id)!).filter(Boolean) : filtered;
  const canDrag = !q.trim();
  const anyRunning = tunnels.some((x) => isTunnelActive(x.status.state));
  const allRunning = tunnels.length > 0 && tunnels.every((x) => isTunnelActive(x.status.state));

  const dragProps = (id: string): HTMLAttributes<HTMLSpanElement> | undefined =>
    canDrag
      ? {
          draggable: true,
          onDragStart: (e) => {
            e.dataTransfer.effectAllowed = "move";
            const card = (e.currentTarget as HTMLElement).closest("[data-card]");
            if (card) e.dataTransfer.setDragImage(card, 20, 20);
            setDragId(id);
            setOrder(tunnels.map((x) => x.id));
          },
          onDragEnd: () => {
            if (order) reorder(order);
            setDragId(null);
            setOrder(null);
          },
        }
      : undefined;

  const onDragOver = (overId: string) => (e: DragEvent) => {
    if (!dragId || !order) return;
    e.preventDefault();
    if (overId === dragId) return;
    const next = order.filter((id) => id !== dragId);
    next.splice(next.indexOf(overId) + (order.indexOf(overId) > order.indexOf(dragId) ? 1 : 0), 0, dragId);
    setOrder(next);
  };

  return (
    <>
      <PageBar nav={nav}>
        {tunnels.length > 0 && (
          <>
            <div className="w-52">
              <Input
                placeholder={t("tunnel.search")}
                value={q}
                onChange={(e) => setQ(e.target.value)}
                suffix={<Search size={14} className="mr-1.5 text-muted" />}
              />
            </div>
            {anyRunning && (
              <Button icon={<Square size={13} />} onClick={() => tunnelApi.stopAll().catch(toast.error)}>
                {t("tunnel.stopAll")}
              </Button>
            )}
            {!allRunning && (
              <Button icon={<Play size={13} />} onClick={startAll}>
                {t("tunnel.startAll")}
              </Button>
            )}
            <Button variant="primary" icon={<Plus size={15} />} onClick={() => onEdit(null)}>
              {t("tunnel.new")}
            </Button>
          </>
        )}
      </PageBar>
      <div className="mt-3 min-h-0 flex-1 overflow-y-auto">
        {loaded && tunnels.length === 0 ? (
          <Empty
            icon={<Cable size={22} />}
            title={t("tunnel.empty")}
            desc={t("tunnel.emptyDesc")}
            action={
              <Button variant="primary" icon={<Plus size={15} />} onClick={() => onEdit(null)}>
                {t("tunnel.new")}
              </Button>
            }
          />
        ) : shown.length === 0 && q ? (
          <Empty icon={<Search size={22} />} title={t("tunnel.noMatch")} />
        ) : (
          <div className="grid grid-cols-1 gap-3 lg:grid-cols-2">
            {shown.map((x) => (
              <div key={x.id} data-card onDragOver={onDragOver(x.id)} onDrop={(e) => e.preventDefault()}>
                <TunnelCard tunnel={x} onEdit={onEdit} dragging={dragId === x.id} dragHandle={dragProps(x.id)} />
              </div>
            ))}
          </div>
        )}
      </div>
    </>
  );
}
