import { ArrowDown, ArrowUp, Gauge, LoaderCircle, RotateCw } from "lucide-react";
import { useEffect, useState, type ReactNode } from "react";
import { errorMessage, tunnelApi } from "../../lib/api";
import { formatMbps, formatRate } from "../../lib/format";
import { useI18n } from "../../lib/i18n";
import type { TunnelView } from "../../lib/types";
import { Button, cx, Dialog } from "../ui";

type Phase = "latency" | "upload" | "download" | "done" | "failed";

interface Result {
  phase: Phase;
  ms?: number;
  upload?: number;
  download?: number;
  error?: string;
}

const START: Result = { phase: "latency" };

/** 隧道测速：打开后立即开始，关闭时取消。 */
export default function SpeedDialog({ tunnel, onClose }: { tunnel: TunnelView; onClose: () => void }) {
  const { t, tm } = useI18n();
  const [round, setRound] = useState(0);
  const [r, setR] = useState<Result>(START);
  const running = r.phase !== "done" && r.phase !== "failed";
  const connected = tunnel.status.state === "connected";

  useEffect(() => {
    let closed = false;
    let testId: string | undefined;
    setR(START);
    tunnelApi
      .speedStart(tunnel.id, (e) => {
        if (closed) return;
        switch (e.type) {
          case "latency":
            setR((p) => ({ ...p, phase: "upload", ms: e.ms }));
            break;
          case "upload":
            setR((p) => ({ ...p, phase: e.done ? "download" : "upload", upload: e.rate }));
            break;
          case "download":
            setR((p) => ({ ...p, phase: e.done ? "done" : "download", download: e.rate }));
            break;
          case "failed":
            setR((p) => ({ ...p, phase: "failed", error: tm(e.error) }));
        }
      })
      .then((id) => {
        testId = id;
        if (closed) tunnelApi.speedCancel(id).catch(() => {});
      })
      .catch((e) => !closed && setR((p) => ({ ...p, phase: "failed", error: errorMessage(e) })));
    return () => {
      closed = true;
      if (testId) tunnelApi.speedCancel(testId).catch(() => {});
    };
  }, [tunnel.id, round, tm]);

  return (
    <Dialog
      open
      onClose={onClose}
      title={t("tunnel.speed.title", { name: tunnel.name })}
      footer={
        <>
          <Button icon={<RotateCw size={14} />} disabled={running || !connected} onClick={() => setRound((n) => n + 1)}>
            {t("tunnel.speed.again")}
          </Button>
          <Button variant="primary" onClick={onClose}>
            {t("common.close")}
          </Button>
        </>
      }
    >
      <div className="grid grid-cols-3 gap-2">
        <Tile
          icon={<Gauge size={13} />}
          label={t("tunnel.speed.latency")}
          value={r.ms === undefined ? undefined : t("tunnel.speed.ms", { ms: r.ms < 1 ? "<1" : Math.round(r.ms) })}
          active={r.phase === "latency"}
        />
        <Tile
          icon={<ArrowUp size={13} className="text-up" />}
          label={t("tunnel.upload")}
          value={r.upload === undefined ? undefined : formatRate(r.upload)}
          sub={r.upload === undefined ? undefined : formatMbps(r.upload)}
          active={r.phase === "upload"}
        />
        <Tile
          icon={<ArrowDown size={13} className="text-down" />}
          label={t("tunnel.download")}
          value={r.download === undefined ? undefined : formatRate(r.download)}
          sub={r.download === undefined ? undefined : formatMbps(r.download)}
          active={r.phase === "download"}
        />
      </div>
      {r.error && (
        <div className="selectable mt-3 rounded-lg bg-red-500/8 px-2.5 py-1.5 text-xs break-words text-red-700 dark:text-red-300">{r.error}</div>
      )}
      <div className="mt-3 text-xs leading-relaxed text-muted">{t("tunnel.speed.hint")}</div>
    </Dialog>
  );
}

function Tile({ icon, label, value, sub, active }: { icon: ReactNode; label: string; value?: string; sub?: string; active: boolean }) {
  return (
    <div className={cx("min-w-0 rounded-xl border px-3 py-2.5 transition-colors", active ? "border-accent/50 bg-accent/5" : "border-line")}>
      <div className="flex items-center gap-1 text-xs text-muted">
        {icon}
        <span className="flex-1 truncate">{label}</span>
        {active && <LoaderCircle size={12} className="shrink-0 animate-spin text-accent" />}
      </div>
      <div className="mt-1.5 truncate text-base font-semibold tabular-nums">{value ?? "–"}</div>
      <div className="h-4 truncate text-[11px] text-muted tabular-nums">{sub}</div>
    </div>
  );
}
