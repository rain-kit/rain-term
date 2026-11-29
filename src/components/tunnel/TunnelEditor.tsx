import { ArrowRight, ChevronDown } from "lucide-react";
import { useEffect, useMemo, useState, type ReactNode } from "react";
import { errorMessage, tunnelApi } from "../../lib/api";
import { connAddress, defaultTunnelName, hostPort, TUNNEL_TYPE_FLAG, tunnelTypeLabel } from "../../lib/format";
import { t, useI18n } from "../../lib/i18n";
import { useConns, useToast } from "../../lib/store";
import type { SaveTunnelReq, TunnelType, TunnelView } from "../../lib/types";
import { Button, cx, Dialog, Field, Input, PasswordInput, Select, SwitchRow, type SelectOption } from "../ui";

interface Form {
  name: string;
  type: TunnelType;
  connId: string;
  listenHost: string;
  listenPort: string;
  targetHost: string;
  targetPort: string;
  enableHttp: boolean;
  proxyUser: string;
  proxyPass: string;
  autoStart: boolean;
  autoReconnect: boolean;
  keepaliveSeconds: string;
  idleTimeoutSeconds: string;
  maxConns: string;
}

type Errors = Partial<Record<keyof Form, string>>;

const DYNAMIC_PORT = "1080";

function toForm(t: TunnelView | null, connId: string): Form {
  return {
    name: t?.name ?? "",
    type: t?.type ?? "dynamic",
    connId: t?.connId ?? connId,
    listenHost: t?.listenHost ?? "127.0.0.1",
    listenPort: t ? String(t.listenPort) : DYNAMIC_PORT,
    targetHost: t?.targetHost ?? "",
    targetPort: t?.targetPort ? String(t.targetPort) : "",
    enableHttp: t ? !!t.enableHttp : true,
    proxyUser: t?.proxyUser ?? "",
    proxyPass: "",
    autoStart: t?.autoStart ?? false,
    autoReconnect: t?.autoReconnect ?? true,
    keepaliveSeconds: String(t?.keepaliveSeconds ?? 15),
    idleTimeoutSeconds: String(t?.idleTimeoutSeconds ?? 300),
    maxConns: String(t?.maxConns ?? 512),
  };
}

const isLoopback = (h: string) => h === "localhost" || h === "::1" || h.startsWith("127.");

function portError(v: string, allowZero: boolean): string | undefined {
  if (v.trim() === "") return t("tunnel.editor.required");
  const n = Number(v);
  if (!Number.isInteger(n) || n < (allowZero ? 0 : 1) || n > 65535) return allowZero ? "0-65535" : "1-65535";
}

function numError(v: string, max: number): string | undefined {
  const n = Number(v || 0);
  if (!Number.isInteger(n) || n < -1 || n > max) return t("tunnel.editor.range", { min: -1, max });
}

function validate(f: Form, existing: TunnelView | null): Errors {
  const e: Errors = {};
  if (!f.connId) e.connId = t("tunnel.editor.err.conn");
  e.listenPort = portError(f.listenPort, f.type !== "remote");
  if (f.type !== "dynamic") {
    if (!f.targetHost.trim()) e.targetHost = t("tunnel.editor.err.targetHost");
    e.targetPort = portError(f.targetPort, false);
  } else {
    const hasPass = !!f.proxyPass || (!!existing?.hasProxyPass && !!f.proxyUser);
    if (f.proxyUser && !hasPass) e.proxyPass = t("tunnel.editor.err.proxyPass");
    if (!f.proxyUser && f.proxyPass) e.proxyUser = t("tunnel.editor.err.proxyUser");
    if (!isLoopback(f.listenHost.trim() || "127.0.0.1") && !f.proxyUser) {
      e.proxyUser = t("tunnel.editor.err.proxyAuthRequired");
    }
  }
  e.keepaliveSeconds = numError(f.keepaliveSeconds, 3600);
  e.idleTimeoutSeconds = numError(f.idleTimeoutSeconds, 86400 * 7);
  e.maxConns = numError(f.maxConns, 100000);
  (Object.keys(e) as (keyof Form)[]).forEach((k) => e[k] === undefined && delete e[k]);
  return e;
}

function toReq(f: Form, existing: TunnelView | null): SaveTunnelReq {
  const num = (s: string) => Number(s) || 0;
  const dynamic = f.type === "dynamic";
  return {
    id: existing?.id ?? "",
    name: f.name.trim(),
    type: f.type,
    connId: f.connId,
    listenHost: f.listenHost.trim(),
    listenPort: num(f.listenPort),
    targetHost: dynamic ? "" : f.targetHost.trim(),
    targetPort: dynamic ? 0 : num(f.targetPort),
    enableHttp: dynamic && f.enableHttp,
    proxyUser: dynamic ? f.proxyUser.trim() : "",
    proxyPass: dynamic ? f.proxyPass : "",
    clearProxyPass: !dynamic || !f.proxyUser.trim(),
    autoStart: f.autoStart,
    autoReconnect: f.autoReconnect,
    keepaliveSeconds: num(f.keepaliveSeconds),
    idleTimeoutSeconds: num(f.idleTimeoutSeconds),
    maxConns: num(f.maxConns),
  };
}

const typeStyle: Record<TunnelType, string> = {
  local: "bg-blue-500/10 text-blue-600 dark:text-blue-400",
  remote: "bg-violet-500/10 text-violet-600 dark:text-violet-400",
  dynamic: "bg-teal-500/10 text-teal-600 dark:text-teal-400",
};

function TypeOption({ type, selected, onClick }: { type: TunnelType; selected: boolean; onClick: () => void }) {
  const { t } = useI18n();
  return (
    <button
      type="button"
      onClick={onClick}
      className={cx(
        "flex-1 rounded-xl border-[1.5px] p-3 text-left transition-colors",
        selected ? "border-accent bg-accent/5" : "border-line hover:border-accent/40",
      )}
    >
      <div className="flex items-center gap-1.5 text-sm font-semibold">
        <span className={cx("rounded px-1 font-mono text-[11px]", typeStyle[type])}>{TUNNEL_TYPE_FLAG[type]}</span>
        <span className={selected ? "text-accent" : ""}>{tunnelTypeLabel(type)}</span>
      </div>
      <div className="mt-1 text-xs leading-snug text-muted">{t(`tunnel.editor.typeDesc.${type}`)}</div>
    </button>
  );
}

function Section({ title, extra, children }: { title: string; extra?: ReactNode; children: ReactNode }) {
  return (
    <section className="mt-5">
      <div className="mb-2.5 flex items-center">
        <h3 className="flex-1 text-xs font-semibold tracking-wide text-muted">{title}</h3>
        {extra}
      </div>
      <div className="flex flex-col gap-3">{children}</div>
    </section>
  );
}

const Row = ({ children }: { children: ReactNode }) => <div className="flex gap-3 [&>*]:flex-1">{children}</div>;
const portCls = "!flex-none w-28";

/** 新建或编辑隧道；connId 是新建时预先选中的 SSH 连接。 */
export default function TunnelEditor({
  open,
  tunnel,
  connId = "",
  onClose,
}: {
  open: boolean;
  tunnel: TunnelView | null;
  connId?: string;
  onClose: () => void;
}) {
  const { t } = useI18n();
  const toast = useToast();
  const { conns } = useConns();
  const [form, setForm] = useState<Form>(() => toForm(tunnel, connId));
  const [errors, setErrors] = useState<Errors>({});
  const [advanced, setAdvanced] = useState(false);
  const [saving, setSaving] = useState(false);

  useEffect(() => {
    if (open) {
      setForm(toForm(tunnel, connId));
      setErrors({});
      setAdvanced(false);
    }
  }, [open, tunnel, connId]);

  const sshConns = useMemo(() => conns.filter((c) => c.kind === "ssh"), [conns]);
  const conn = sshConns.find((c) => c.id === form.connId);
  const connOptions = useMemo(() => {
    // 按分组排在一起，未分组的放最后，组内保持列表顺序。
    const groups = [...new Set(sshConns.map((c) => c.group || ""))].sort((a, b) => (!a ? 1 : !b ? -1 : a.localeCompare(b)));
    const opts: SelectOption[] = groups.flatMap((g) =>
      sshConns
        .filter((c) => (c.group || "") === g)
        .map((c) => ({ value: c.id, label: c.name, sub: connAddress(c), group: g || t("conn.ungrouped") })),
    );
    if (!form.connId) opts.unshift({ value: "", label: t("tunnel.editor.connPlaceholder") });
    else if (!conn) opts.unshift({ value: form.connId, label: t("conn.missing") });
    return opts;
  }, [sshConns, form.connId, conn, t]);

  const set = <K extends keyof Form>(k: K, v: Form[K]) => {
    setForm((f) => ({ ...f, [k]: v }));
    if (errors[k]) setErrors((e) => ({ ...e, [k]: undefined }));
  };

  const setType = (type: TunnelType) =>
    setForm((f) => {
      let listenPort = f.listenPort;
      if (!tunnel) {
        if (type === "dynamic" && !listenPort) listenPort = DYNAMIC_PORT;
        if (type !== "dynamic" && listenPort === DYNAMIC_PORT) listenPort = "";
      }
      return { ...f, type, listenPort };
    });

  const submit = async (start: boolean) => {
    const errs = validate(form, tunnel);
    setErrors(errs);
    if (Object.keys(errs).length > 0) {
      if (errs.keepaliveSeconds || errs.idleTimeoutSeconds || errs.maxConns) setAdvanced(true);
      return;
    }
    setSaving(true);
    try {
      const saved = await tunnelApi.save(toReq(form, tunnel));
      if (start) {
        try {
          await tunnelApi.start(saved.id);
        } catch (e) {
          toast.error(t("tunnel.editor.startFailed", { error: errorMessage(e) }));
          onClose();
          return;
        }
      }
      toast.success(t(tunnel ? "tunnel.saved" : start ? "tunnel.editor.createdStarted" : "tunnel.editor.created"));
      onClose();
    } catch (e) {
      toast.error(e);
    } finally {
      setSaving(false);
    }
  };

  const f = form;
  const listen = hostPort(f.listenHost || "127.0.0.1", Number(f.listenPort) || 0);
  const target = hostPort(f.targetHost || t("tunnel.editor.preview.target"), Number(f.targetPort) || 0);
  const via = conn?.name || t("tunnel.editor.preview.conn");
  const preview = {
    local: [t("tunnel.route.local", { addr: listen }), via, target],
    remote: [t("tunnel.route.server", { addr: listen }), via, t("tunnel.editor.preview.localTarget", { addr: target })],
    dynamic: [`${f.enableHttp ? "SOCKS5/HTTP" : "SOCKS5"} ${listen}`, via, t("tunnel.editor.preview.any")],
  }[f.type];

  return (
    <Dialog
      open={open}
      onClose={saving ? undefined : onClose}
      title={t(tunnel ? "tunnel.editor.titleEdit" : "tunnel.editor.titleNew")}
      width="max-w-xl"
      divided
      footer={
        <>
          <Button onClick={onClose} disabled={saving}>
            {t("common.cancel")}
          </Button>
          {!tunnel && (
            <Button onClick={() => submit(true)} disabled={saving}>
              {t("tunnel.editor.saveAndStart")}
            </Button>
          )}
          <Button variant="primary" onClick={() => submit(false)} disabled={saving}>
            {t("common.save")}
          </Button>
        </>
      }
    >
      <div className="flex gap-2.5">
        {(["local", "remote", "dynamic"] as TunnelType[]).map((x) => (
          <TypeOption key={x} type={x} selected={f.type === x} onClick={() => setType(x)} />
        ))}
      </div>

      <div className="mt-3 flex items-center gap-2 overflow-hidden rounded-lg bg-subtle px-3 py-2 font-mono text-xs whitespace-nowrap text-muted [&>span]:truncate">
        <span>{preview[0]}</span>
        <ArrowRight size={13} className="shrink-0" />
        <span className="font-sans">{preview[1]}</span>
        <ArrowRight size={13} className="shrink-0" />
        <span>{preview[2]}</span>
      </div>

      <Section title={t("tunnel.editor.section.conn")}>
        <Field
          label={t("tunnel.editor.conn")}
          error={errors.connId}
          hint={sshConns.length ? t("tunnel.editor.connHint") : t("tunnel.editor.connEmpty")}
        >
          <Select
            value={f.connId}
            options={connOptions}
            invalid={!!errors.connId}
            onChange={(v) => set("connId", v)}
            searchPlaceholder={t("tunnel.editor.connSearch")}
            emptyText={t("conn.noMatch")}
          />
        </Field>
        <Field label={t("tunnel.editor.name")}>
          <Input
            placeholder={defaultTunnelName({ listenPort: Number(f.listenPort) || 0 }, conn) || t("tunnel.editor.namePlaceholder")}
            value={f.name}
            onChange={(e) => set("name", e.target.value)}
          />
        </Field>
      </Section>

      <Section title={t("tunnel.editor.section.forward")}>
        <Row>
          <Field
            label={t(f.type === "remote" ? "tunnel.editor.listenHost.remote" : "tunnel.editor.listenHost.local")}
            hint={t(f.type === "remote" ? "tunnel.editor.listenHint.remote" : "tunnel.editor.listenHint.local")}
          >
            <Input value={f.listenHost} onChange={(e) => set("listenHost", e.target.value)} />
          </Field>
          <Field label={t("tunnel.editor.listenPort")} error={errors.listenPort} className={portCls}>
            <Input value={f.listenPort} invalid={!!errors.listenPort} onChange={(e) => set("listenPort", e.target.value)} />
          </Field>
        </Row>
        {f.type !== "dynamic" && (
          <Row>
            <Field
              label={t(f.type === "local" ? "tunnel.editor.targetHost.local" : "tunnel.editor.targetHost.remote")}
              error={errors.targetHost}
            >
              <Input
                placeholder={f.type === "local" ? t("tunnel.editor.targetPlaceholder.local") : "127.0.0.1"}
                value={f.targetHost}
                invalid={!!errors.targetHost}
                onChange={(e) => set("targetHost", e.target.value)}
              />
            </Field>
            <Field label={t("tunnel.editor.targetPort")} error={errors.targetPort} className={portCls}>
              <Input value={f.targetPort} invalid={!!errors.targetPort} onChange={(e) => set("targetPort", e.target.value)} />
            </Field>
          </Row>
        )}
        {f.type === "dynamic" && (
          <>
            <SwitchRow
              title={t("tunnel.editor.enableHttp")}
              desc={t("tunnel.editor.enableHttpDesc")}
              checked={f.enableHttp}
              onChange={(v) => set("enableHttp", v)}
            />
            <Row>
              <Field label={t("tunnel.editor.proxyUser")} error={errors.proxyUser}>
                <Input value={f.proxyUser} invalid={!!errors.proxyUser} onChange={(e) => set("proxyUser", e.target.value)} />
              </Field>
              <Field
                label={t("tunnel.editor.proxyPass")}
                error={errors.proxyPass}
                hint={tunnel?.hasProxyPass && f.proxyUser ? t("editor.secretSaved") : undefined}
              >
                <PasswordInput
                  value={f.proxyPass}
                  invalid={!!errors.proxyPass}
                  placeholder={tunnel?.hasProxyPass ? "••••••••" : undefined}
                  onChange={(e) => set("proxyPass", e.target.value)}
                />
              </Field>
            </Row>
          </>
        )}
      </Section>

      <Section
        title={t("tunnel.editor.section.options")}
        extra={
          <button type="button" className="flex items-center gap-0.5 text-xs text-muted hover:text-ink" onClick={() => setAdvanced((v) => !v)}>
            {t("tunnel.editor.advanced")}
            <ChevronDown size={14} className={cx("transition-transform", advanced && "rotate-180")} />
          </button>
        }
      >
        <SwitchRow
          title={t("tunnel.autoStart")}
          desc={t("tunnel.editor.autoStartDesc")}
          checked={f.autoStart}
          onChange={(v) => set("autoStart", v)}
        />
        <SwitchRow
          title={t("tunnel.editor.autoReconnect")}
          desc={t("tunnel.editor.autoReconnectDesc")}
          checked={f.autoReconnect}
          onChange={(v) => set("autoReconnect", v)}
        />
        {advanced && (
          <Row>
            <Field label={t("tunnel.editor.keepalive")} error={errors.keepaliveSeconds} hint={t("tunnel.editor.keepaliveHint")}>
              <Input value={f.keepaliveSeconds} invalid={!!errors.keepaliveSeconds} onChange={(e) => set("keepaliveSeconds", e.target.value)} />
            </Field>
            <Field label={t("tunnel.editor.idleTimeout")} error={errors.idleTimeoutSeconds} hint={t("tunnel.editor.unlimitedHint")}>
              <Input
                value={f.idleTimeoutSeconds}
                invalid={!!errors.idleTimeoutSeconds}
                onChange={(e) => set("idleTimeoutSeconds", e.target.value)}
              />
            </Field>
            <Field label={t("tunnel.editor.maxConns")} error={errors.maxConns} hint={t("tunnel.editor.unlimitedHint")}>
              <Input value={f.maxConns} invalid={!!errors.maxConns} onChange={(e) => set("maxConns", e.target.value)} />
            </Field>
          </Row>
        )}
      </Section>
      <div className="h-1" />
    </Dialog>
  );
}
