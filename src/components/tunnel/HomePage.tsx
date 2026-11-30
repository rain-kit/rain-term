import { ArrowDown, ArrowUp, Cable, LineChart, List, Network, Play, Plus, Square } from "lucide-react";
import { useState, type ReactNode } from "react";
import { tunnelApi } from "../../lib/api";
import { formatBytes, formatRate, isTunnelActive } from "../../lib/format";
import { useI18n } from "../../lib/i18n";
import { useToast, useTraffic, useTunnels } from "../../lib/store";
import { useDailyUsage, type DayUsage } from "../../lib/usage";
import { Button, Card, cx, Segmented, Select } from "../ui";
import PageBar from "./PageBar";
import TrafficChart from "./TrafficChart";
import { useStartAll } from "./TunnelsPage";
import UsageChart from "./UsageChart";

function Stat({
  label,
  value,
  sub,
  icon,
  tone,
  onClick,
}: {
  label: string;
  value: ReactNode;
  sub?: ReactNode;
  icon: ReactNode;
  tone: string;
  onClick?: () => void;
}) {
  const body = (
    <Card className={cx("flex items-start gap-3 p-3 text-left", onClick && "h-full transition-colors hover:border-accent/40")}>
      <div className={cx("flex size-9 shrink-0 items-center justify-center rounded-xl", tone)}>{icon}</div>
      <div className="min-w-0">
        <div className="text-xs text-muted">{label}</div>
        <div className="mt-0.5 truncate text-xl leading-6 font-semibold tabular-nums">{value}</div>
        {sub && <div className="mt-0.5 truncate text-xs text-muted tabular-nums">{sub}</div>}
      </div>
    </Card>
  );
  if (!onClick) return body;
  return (
    <button type="button" className="block w-full cursor-pointer rounded-xl" onClick={onClick}>
      {body}
    </button>
  );
}

function Legend() {
  const { t } = useI18n();
  return (
    <>
      <span className="flex items-center gap-1.5 text-muted">
        <span className="h-0.5 w-3 rounded bg-up" />
        {t("tunnel.upload")}
      </span>
      <span className="flex items-center gap-1.5 text-muted">
        <span className="h-0.5 w-3 rounded bg-down" />
        {t("tunnel.download")}
      </span>
    </>
  );
}

function DailyTable({ days }: { days: DayUsage[] }) {
  const { t } = useI18n();
  const rows = [...days].reverse();
  const th = "px-3 py-1.5 font-medium shadow-[inset_0_-1px_0_var(--color-line)]";
  return (
    <div className="min-h-0 flex-1 overflow-y-auto">
      <table className="w-full table-fixed text-left text-[13px]">
        <thead className="sticky top-0 z-10 bg-surface text-xs text-muted">
          <tr>
            <th className={th}>{t("tunnel.usage.col.date")}</th>
            <th className={cx(th, "text-right")}>{t("tunnel.upload")}</th>
            <th className={cx(th, "text-right")}>{t("tunnel.download")}</th>
            <th className={cx(th, "text-right")}>{t("tunnel.usage.col.sum")}</th>
          </tr>
        </thead>
        <tbody className="divide-y divide-line text-xs tabular-nums">
          {rows.map((d, i) => (
            <tr key={d.date} className="hover:bg-subtle/60">
              <td className="px-3 py-1.5">
                <span className="inline-flex items-center gap-2">
                  {d.date}
                  {i === 0 && <span className="rounded bg-accent/10 px-1.5 text-[10px] font-medium text-accent">{t("tunnel.usage.today")}</span>}
                </span>
              </td>
              <td className="px-3 py-1.5 text-right text-amber-600 dark:text-amber-400">{formatBytes(d.up)}</td>
              <td className="px-3 py-1.5 text-right text-emerald-600 dark:text-emerald-400">{formatBytes(d.down)}</td>
              <td className="px-3 py-1.5 text-right font-medium">{formatBytes(d.up + d.down)}</td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}

function DailyCard() {
  const { t } = useI18n();
  const { tunnels } = useTunnels();
  const [tunnelId, setTunnelId] = useState("");
  const [view, setView] = useState<"chart" | "table">("chart");
  const filterable = tunnels.length > 1;
  const { days, total } = useDailyUsage(filterable ? tunnelId : "");
  return (
    <Card className="flex min-h-40 flex-[1.12] flex-col p-3.5">
      <div className="mb-1.5 flex shrink-0 items-center gap-3 text-xs">
        <span className="flex min-w-0 flex-1 items-center gap-2.5 truncate tabular-nums">
          <span className="text-sm font-medium">{t("tunnel.usage.daily")}</span>
          <span className="text-muted">
            {t("tunnel.usage.total")} <span className="font-semibold text-ink">{formatBytes(total.up + total.down)}</span>
          </span>
          <span className="inline-flex items-center gap-0.5 font-semibold text-ink">
            <ArrowUp size={11} className="text-up" />
            {formatBytes(total.up)}
          </span>
          <span className="inline-flex items-center gap-0.5 font-semibold text-ink">
            <ArrowDown size={11} className="text-down" />
            {formatBytes(total.down)}
          </span>
        </span>
        {view === "chart" && <Legend />}
        {filterable && (
          <Select
            className="w-40"
            value={tunnelId}
            onChange={setTunnelId}
            options={[{ value: "", label: t("tunnel.conns.allTunnels") }, ...tunnels.map((x) => ({ value: x.id, label: x.name }))]}
          />
        )}
        <Segmented
          value={view}
          onChange={setView}
          options={[
            {
              value: "chart",
              label: (
                <>
                  <LineChart size={14} />
                  {t("tunnel.usage.view.chart")}
                </>
              ),
            },
            {
              value: "table",
              label: (
                <>
                  <List size={14} />
                  {t("tunnel.usage.view.table")}
                </>
              ),
            },
          ]}
        />
      </div>
      {view === "chart" ? (
        <div className="min-h-0 flex-1">
          <UsageChart days={days} />
        </div>
      ) : (
        <DailyTable days={days} />
      )}
    </Card>
  );
}

export type TunnelsPageId = "home" | "tunnels" | "conns" | "logs";

/** 概览：统计卡片、最近 90 秒的实时流量和每日流量。 */
export default function HomePage({ nav, onNew, onNavigate }: { nav: ReactNode; onNew: () => void; onNavigate: (page: TunnelsPageId) => void }) {
  const { t } = useI18n();
  const { tunnels } = useTunnels();
  const { current, history } = useTraffic();
  const toast = useToast();
  const startAll = useStartAll();
  const running = tunnels.filter((x) => isTunnelActive(x.status.state)).length;
  const connected = tunnels.filter((x) => x.status.state === "connected").length;
  const problems = tunnels.filter((x) => x.status.state === "failed" || x.status.state === "reconnecting").length;

  return (
    <>
      <PageBar nav={nav}>
        {tunnels.length > 0 &&
          (running > 0 ? (
            <Button icon={<Square size={13} />} onClick={() => tunnelApi.stopAll().catch(toast.error)}>
              {t("tunnel.stopAll")}
            </Button>
          ) : (
            <Button icon={<Play size={13} />} onClick={startAll}>
              {t("tunnel.startAll")}
            </Button>
          ))}
        <Button variant="primary" icon={<Plus size={15} />} onClick={onNew}>
          {t("tunnel.new")}
        </Button>
      </PageBar>
      <div className="mt-3 flex min-h-0 flex-1 flex-col gap-3 overflow-y-auto">
        <div className="grid shrink-0 grid-cols-2 gap-3 md:grid-cols-4">
          <Stat
            label={t("tunnel.title")}
            value={`${connected} / ${tunnels.length}`}
            sub={
              problems > 0 ? (
                <span className="text-amber-600 dark:text-amber-400">{t("tunnel.problems", { count: problems })}</span>
              ) : (
                t("tunnel.home.running", { count: running })
              )
            }
            icon={<Cable size={18} />}
            tone="bg-accent/10 text-accent"
            onClick={() => onNavigate("tunnels")}
          />
          <Stat
            label={t("tunnel.home.activeConns")}
            value={current?.active ?? 0}
            icon={<Network size={18} />}
            tone="bg-violet-500/10 text-violet-600 dark:text-violet-400"
            onClick={() => onNavigate("conns")}
          />
          <Stat
            label={t("tunnel.upload")}
            value={formatRate(current?.up ?? 0)}
            sub={t("tunnel.home.total", { size: formatBytes(current?.totalUp ?? 0) })}
            icon={<ArrowUp size={18} />}
            tone="bg-amber-500/10 text-amber-600 dark:text-amber-400"
          />
          <Stat
            label={t("tunnel.download")}
            value={formatRate(current?.down ?? 0)}
            sub={t("tunnel.home.total", { size: formatBytes(current?.totalDown ?? 0) })}
            icon={<ArrowDown size={18} />}
            tone="bg-emerald-500/10 text-emerald-600 dark:text-emerald-400"
          />
        </div>

        <Card className="flex min-h-36 flex-1 flex-col p-3.5">
          <div className="mb-1.5 flex shrink-0 items-center gap-4 text-xs">
            <span className="flex-1 text-sm font-medium">{t("tunnel.home.realtime")}</span>
            <Legend />
          </div>
          <div className="min-h-0 flex-1">
            <TrafficChart history={history} />
          </div>
        </Card>

        <DailyCard />
      </div>
    </>
  );
}
