import {
  ArrowDown,
  ArrowRight,
  ArrowUp,
  Copy,
  CopyPlus,
  Gauge,
  GripVertical,
  Link2,
  MoreHorizontal,
  Pencil,
  Play,
  Square,
  SquareTerminal,
  Terminal,
  Trash2,
} from "lucide-react";
import { useState, type HTMLAttributes } from "react";
import { directFix, tunnelApi } from "../../lib/api";
import {
  connAddress,
  formatBytes,
  formatDuration,
  isTunnelActive,
  isWindows,
  proxyEnvCommand,
  proxyUrl,
  SHELL_LABEL,
  tunnelRoute,
} from "../../lib/format";
import { useI18n } from "../../lib/i18n";
import { requestOpenConn, useConns, useSettings, useToast, useTraffic, useTunnels } from "../../lib/store";
import type { TunnelView } from "../../lib/types";
import { Button, Card, Confirm, cx, IconButton, Menu, type MenuItem } from "../ui";
import UseDirectButton from "../UseDirectButton";
import { StatusBadge, TypeBadge } from "./badges";
import SpeedDialog from "./SpeedDialog";

interface Props {
  tunnel: TunnelView;
  onEdit: (t: TunnelView) => void;
  dragging?: boolean;
  dragHandle?: HTMLAttributes<HTMLSpanElement>;
}

export default function TunnelCard({ tunnel, onEdit, dragging, dragHandle }: Props) {
  const { t, tm, tx } = useI18n();
  const toast = useToast();
  const shell = useSettings().settings?.tunnel.shell ?? (isWindows ? "powershell" : "bash");
  const conn = useConns().conns.find((c) => c.id === tunnel.connId);
  const live = useTraffic().current?.tunnels[tunnel.id];
  const { closeDialog } = useTunnels();
  const [busy, setBusy] = useState(false);
  const [confirmDelete, setConfirmDelete] = useState(false);
  const [speedOpen, setSpeedOpen] = useState(false);
  const route = tunnelRoute(tunnel, conn);
  const st = tunnel.status.state;
  const active = isTunnelActive(st);
  const bytesUp = live?.totalUp ?? tunnel.bytesUp;
  const bytesDown = live?.totalDown ?? tunnel.bytesDown;
  const activeConns = live?.active ?? tunnel.activeConns;
  const fix = directFix(tunnel.status.error);

  const run = async (fn: () => Promise<unknown>, ok?: string) => {
    setBusy(true);
    try {
      await fn();
      if (ok) toast.success(ok);
    } catch (e) {
      toast.error(e);
    } finally {
      setBusy(false);
    }
  };

  const copy = async (text: string, ok = t("tunnel.copied", { text })) => {
    try {
      await navigator.clipboard.writeText(text);
      toast.success(ok);
    } catch (e) {
      toast.error(e);
    }
  };

  const items: MenuItem[] = [
    { label: t("common.edit"), icon: <Pencil size={14} />, onClick: () => onEdit(tunnel) },
    {
      label: t("tunnel.card.duplicate"),
      icon: <CopyPlus size={14} />,
      onClick: () => run(() => tunnelApi.duplicate(tunnel.id), t("tunnel.card.duplicated")),
    },
    {
      label: t("tunnel.card.openTerminal"),
      icon: <SquareTerminal size={14} />,
      disabled: !conn,
      onClick: () => {
        if (!conn) return;
        closeDialog();
        requestOpenConn(conn.id);
      },
    },
  ];
  if (active) {
    items.push({
      label: t("tunnel.card.speed"),
      icon: <Gauge size={14} />,
      disabled: st !== "connected",
      title: st !== "connected" ? t("tunnel.card.speedNotConnected") : undefined,
      onClick: () => setSpeedOpen(true),
    });
  }
  if (tunnel.type === "dynamic") {
    items.push({
      label: t("tunnel.card.copyEnv"),
      icon: <Terminal size={14} />,
      divider: true,
      onClick: () => copy(proxyEnvCommand(tunnel, shell), t("tunnel.card.envCopied", { shell: SHELL_LABEL[shell] })),
    });
    items.push({ label: t("tunnel.card.copySocks"), icon: <Link2 size={14} />, onClick: () => copy(proxyUrl(tunnel)) });
    if (tunnel.enableHttp) {
      items.push({ label: t("tunnel.card.copyHttp"), icon: <Copy size={14} />, onClick: () => copy(proxyUrl(tunnel, "http")) });
    }
  }
  items.push({ label: t("common.delete"), icon: <Trash2 size={14} />, danger: true, divider: true, onClick: () => setConfirmDelete(true) });

  return (
    <Card className={cx("group p-3.5 transition-shadow", dragging ? "opacity-40" : "hover:shadow-md")}>
      <div className="flex items-start gap-2">
        <span
          {...dragHandle}
          className="-ml-1.5 mt-0.5 cursor-grab text-muted/0 transition-colors group-hover:text-muted/60 active:cursor-grabbing"
          title={t("tunnel.card.dragSort")}
        >
          <GripVertical size={16} />
        </span>
        <div className="min-w-0 flex-1">
          <div className="flex items-center gap-2">
            <span className="truncate font-semibold" title={tunnel.name}>
              {tunnel.name}
            </span>
            <TypeBadge type={tunnel.type} />
            {tunnel.autoStart && <span className="shrink-0 text-[11px] text-muted">{t("tunnel.autoStart")}</span>}
          </div>
          <div className="mt-1.5 flex items-center gap-1.5 overflow-hidden font-mono text-xs whitespace-nowrap text-muted [&>span]:truncate">
            <span title={route.from}>{route.from}</span>
            <ArrowRight size={12} className="shrink-0" />
            <span title={conn ? connAddress(conn) : undefined} className={cx("font-sans", !conn && "text-red-600 dark:text-red-400")}>
              {route.via}
            </span>
            <ArrowRight size={12} className="shrink-0" />
            <span title={route.to}>{route.to}</span>
          </div>
        </div>
        <div className="flex items-center gap-1">
          {active ? (
            <Button size="sm" icon={<Square size={12} fill="currentColor" />} disabled={busy} onClick={() => run(() => tunnelApi.stop(tunnel.id))}>
              {t("tunnel.stop")}
            </Button>
          ) : (
            <Button
              size="sm"
              variant="primary"
              icon={<Play size={12} fill="currentColor" />}
              disabled={busy}
              onClick={() => run(() => tunnelApi.start(tunnel.id))}
            >
              {t("tunnel.start")}
            </Button>
          )}
          <Menu
            items={items}
            trigger={(open) => (
              <IconButton label={t("common.more")} size="sm" onClick={open}>
                <MoreHorizontal size={16} />
              </IconButton>
            )}
          />
        </div>
      </div>

      <div className="mt-3 flex items-center gap-4 border-t border-line pt-2.5 text-xs">
        <StatusBadge state={st} attempt={tunnel.status.attempt} />
        {st === "connected" && (
          <span className="text-muted">{t("tunnel.card.connectedFor", { duration: formatDuration(tunnel.status.since) })}</span>
        )}
        <span className="flex-1" />
        {active && (
          <span className="flex items-center gap-3 text-muted tabular-nums">
            <span>{t("tunnel.connCount", { count: activeConns })}</span>
            <span className="flex items-center gap-0.5" title={t("tunnel.card.totalUp")}>
              <ArrowUp size={12} className="text-up" />
              {formatBytes(bytesUp)}
            </span>
            <span className="flex items-center gap-0.5" title={t("tunnel.card.totalDown")}>
              <ArrowDown size={12} className="text-down" />
              {formatBytes(bytesDown)}
            </span>
          </span>
        )}
      </div>
      {tunnel.status.error && (st === "failed" || st === "reconnecting") && (
        <div
          className={cx(
            "selectable mt-2.5 rounded-lg px-2.5 py-1.5 text-xs break-words",
            st === "failed" ? "bg-red-500/8 text-red-700 dark:text-red-300" : "bg-amber-500/10 text-amber-700 dark:text-amber-300",
          )}
        >
          {tm(tunnel.status.error)}
          {fix && (
            <UseDirectButton
              fix={fix}
              onDone={() => st === "failed" && run(() => tunnelApi.start(tunnel.id))}
              trigger={(open) => (
                <button type="button" className="ml-2 font-medium text-accent hover:underline" onClick={open}>
                  {t("conn.useDirect")}
                </button>
              )}
            />
          )}
        </div>
      )}

      <Confirm
        open={confirmDelete}
        title={t("tunnel.card.deleteTitle")}
        message={tx("tunnel.card.deleteMessage", { name: <span className="font-medium text-ink">{tunnel.name}</span> })}
        confirmText={t("common.delete")}
        danger
        onConfirm={() => run(() => tunnelApi.remove(tunnel.id), t("tunnel.deleted"))}
        onClose={() => setConfirmDelete(false)}
      />
      {speedOpen && <SpeedDialog tunnel={tunnel} onClose={() => setSpeedOpen(false)} />}
    </Card>
  );
}
