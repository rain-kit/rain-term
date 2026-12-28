import { ArrowLeft, ArrowUpCircle, Cable, FolderTree, Globe, Monitor, Moon, RefreshCw, Settings2, SquareTerminal, Sun } from "lucide-react";
import { useEffect, useRef, useState, type ReactNode } from "react";
import FontSelect from "../components/FontSelect";
import PageHeader from "../components/PageHeader";
import UpdateRouteMenu from "../components/UpdateRouteMenu";
import { Button, Card, Confirm, cx, Field, Input, PasswordInput, Segmented, Select, SwitchRow } from "../components/ui";
import { errorMessage, settingsApi } from "../lib/api";
import { PROXY_KIND_LABEL, SHELL_LABEL, shellOptions } from "../lib/format";
import { useI18n, type Language } from "../lib/i18n";
import { normalizeSuffixes } from "../lib/logfile";
import { isEnter } from "../lib/reconnectKey";
import type { SettingsEdit } from "../lib/settingsQueue";
import { useConns, useSettings, useToast, useUpdate } from "../lib/store";
import type {
  ColorScheme,
  CursorStyle,
  MinimizeAction,
  ProxyInput,
  ProxyKind,
  ProxySettings,
  SettingsInput,
  ShellType,
  TerminalSettings,
  ThemeMode,
  ToolsSettings,
} from "../lib/types";

const FONT_SIZES = Array.from({ length: 25 }, (_, i) => i + 8);
const SCROLLBACKS = [1000, 5000, 10000, 20000, 50000, 100000];
const SCHEMES: { value: Exclude<ColorScheme, "auto">; label: string }[] = [
  { value: "oneDark", label: "One Dark" },
  { value: "dracula", label: "Dracula" },
  { value: "nord", label: "Nord" },
  { value: "solarizedDark", label: "Solarized Dark" },
  { value: "solarizedLight", label: "Solarized Light" },
];

type Section = "system" | "proxy" | "terminal" | "sftp" | "tunnel";

/** 离开设置页再回来时停在上次看的分类。 */
let lastSection: Section = "system";

function Group({ title, children, disabled }: { title: string; children: ReactNode; disabled?: boolean }) {
  return (
    <fieldset disabled={disabled} className="min-w-0">
      <legend className="mb-2 px-1 text-xs font-semibold tracking-wide text-muted">{title}</legend>
      <Card className="divide-y divide-line [&>*]:px-4 [&>*]:py-3.5">{children}</Card>
    </fieldset>
  );
}

/** 逗号分隔的日志文件后缀，失焦或回车时保存；有无效的项时提示并保留输入。 */
function SuffixInput({ value, onChange }: { value: string[]; onChange: (v: string[]) => void }) {
  const { t } = useI18n();
  const toast = useToast();
  const text = value.join(", ");
  const [draft, setDraft] = useState(text);
  useEffect(() => setDraft(text), [text]);
  const commit = () => {
    const { list, invalid } = normalizeSuffixes(draft);
    if (invalid !== undefined) {
      toast.error(t("tools.sftpLogSuffixesInvalid", { value: invalid }));
      return;
    }
    setDraft(list.join(", "));
    if (list.join(",") !== value.join(",")) onChange(list);
  };
  return (
    <Input
      mono
      className="mt-2.5 h-8 w-full"
      value={draft}
      placeholder=".log, .out"
      aria-label={t("tools.sftpLogSuffixes")}
      onChange={(e) => setDraft(e.target.value)}
      onBlur={commit}
      onKeyDown={(e) => {
        if (isEnter(e)) commit();
        else if (e.key === "Escape") setDraft(text);
      }}
    />
  );
}

function Row({ title, desc, children }: { title: string; desc?: ReactNode; children: ReactNode }) {
  return (
    <div className="flex items-center gap-4">
      <div className="min-w-0 flex-1">
        <div className="text-sm">{title}</div>
        {desc && <div className="mt-0.5 truncate text-xs text-muted">{desc}</div>}
      </div>
      {children}
    </div>
  );
}

const proxyForm = (p: ProxySettings) => ({ kind: p.kind, host: p.host, port: String(p.port), user: p.user });

function ProxySection({ proxy }: { proxy: ProxySettings }) {
  const { t } = useI18n();
  const toast = useToast();
  const { saveProxy } = useSettings();
  const { conns } = useConns();
  const [form, setForm] = useState(() => proxyForm(proxy));
  const [password, setPassword] = useState("");
  const [clearPassword, setClearPassword] = useState(false);
  const [busy, setBusy] = useState<"test" | "save" | null>(null);
  const [result, setResult] = useState<{ ok: boolean; text: string } | null>(null);
  const [confirmOff, setConfirmOff] = useState(false);
  const revision = useRef(0);
  const invalidate = () => {
    revision.current++;
    setResult(null);
  };

  // 保存后或导入配置后，表单换成新的设置。
  const reset = (p: ProxySettings) => {
    invalidate();
    setForm(proxyForm(p));
    setPassword("");
    setClearPassword(false);
  };
  const saved = JSON.stringify(proxy);
  useEffect(() => reset(proxy), [saved]);

  const set = (patch: Partial<typeof form>) => {
    setForm((f) => ({ ...f, ...patch }));
    invalidate();
  };
  const port = Number(form.port);
  const portOk = Number.isInteger(port) && port >= 1 && port <= 65535;
  const enabled = form.kind !== "none";
  const dirty = JSON.stringify(form) !== JSON.stringify(proxyForm(proxy)) || !!password || clearPassword;
  // 不使用代理时端口输入框不显示，里面填错了就沿用已保存的端口，不影响关闭代理。
  const input = (): ProxyInput => ({ ...form, host: form.host.trim(), port: portOk ? port : proxy.port, password, clearPassword });
  const using = conns.filter((c) => c.proxy).length;

  const test = async () => {
    const id = revision.current;
    setBusy("test");
    setResult(null);
    try {
      const ms = await settingsApi.testProxy(input());
      if (id === revision.current) setResult({ ok: true, text: t("settings.proxy.testOk", { ms }) });
    } catch (e) {
      if (id === revision.current) setResult({ ok: false, text: errorMessage(e) });
    } finally {
      setBusy(null);
    }
  };
  const save = async () => {
    setBusy("save");
    try {
      // 只换了密码时 saved 不变，上面的 effect 不会执行，在这里重置。
      reset((await saveProxy(input())).proxy);
      toast.success(t("settings.proxy.saved"));
    } catch (e) {
      toast.error(e);
    } finally {
      setBusy(null);
    }
  };

  return (
    <>
      <Group title={t("settings.proxy")} disabled={busy === "save"}>
        <Row title={t("settings.proxy.kind")}>
          <Segmented<ProxyKind>
            value={form.kind}
            onChange={(kind) => set({ kind })}
            options={[
              { value: "none", label: t("settings.proxy.kind.none") },
              { value: "socks5", label: PROXY_KIND_LABEL.socks5 },
              { value: "http", label: PROXY_KIND_LABEL.http },
            ]}
          />
        </Row>
        {enabled && (
          <div className="flex flex-col gap-3">
            <div className="grid grid-cols-[1fr_7rem] gap-3">
              <Field label={t("settings.proxy.host")}>
                <Input value={form.host} placeholder="127.0.0.1" onChange={(e) => set({ host: e.target.value })} />
              </Field>
              <Field label={t("settings.proxy.port")}>
                <Input value={form.port} invalid={!portOk} inputMode="numeric" onChange={(e) => set({ port: e.target.value })} />
              </Field>
            </div>
            <div className="grid grid-cols-2 gap-3">
              <Field label={t("settings.proxy.user")}>
                <Input value={form.user} placeholder={t("settings.proxy.userPlaceholder")} onChange={(e) => set({ user: e.target.value })} />
              </Field>
              <Field
                label={t("settings.proxy.password")}
                extra={
                  proxy.hasPassword && (
                    <button
                      type="button"
                      className="text-xs text-accent hover:underline"
                      onClick={() => {
                        setClearPassword((v) => !v);
                        setPassword("");
                        invalidate();
                      }}
                    >
                      {t(clearPassword ? "settings.proxy.keepPassword" : "settings.proxy.clearPassword")}
                    </button>
                  )
                }
              >
                <PasswordInput
                  value={password}
                  disabled={clearPassword}
                  placeholder={
                    clearPassword ? t("settings.proxy.passwordCleared") : proxy.hasPassword ? t("editor.secretSaved") : undefined
                  }
                  onChange={(e) => {
                    setPassword(e.target.value);
                    invalidate();
                  }}
                />
              </Field>
            </div>
          </div>
        )}
        <div className="flex items-center gap-2">
          <div
            className={cx(
              "min-w-0 flex-1 text-xs break-words",
              result ? (result.ok ? "text-emerald-600 dark:text-emerald-400" : "text-red-600 dark:text-red-400") : "text-muted",
            )}
          >
            {result?.text ?? (busy === "test" ? t("settings.proxy.testing") : null)}
          </div>
          <Button size="sm" disabled={!enabled || !portOk || !!busy} onClick={test}>
            {t("settings.proxy.test")}
          </Button>
          <Button
            size="sm"
            variant="primary"
            disabled={!dirty || (enabled && !portOk) || !!busy}
            onClick={() => (!enabled && proxy.kind !== "none" && using > 0 ? setConfirmOff(true) : save())}
          >
            {t("common.save")}
          </Button>
        </div>
      </Group>
      <p className="-mt-3 px-1 text-xs leading-relaxed text-muted">{t("settings.proxyDesc")}</p>
      <Confirm
        open={confirmOff}
        title={t("settings.proxy.disableTitle")}
        message={t("settings.proxy.disableMessage", { count: using })}
        confirmText={t("settings.proxy.disable")}
        danger
        onConfirm={save}
        onClose={() => setConfirmOff(false)}
      />
    </>
  );
}

export default function Settings({ onBack }: { onBack: () => void }) {
  const { t } = useI18n();
  const { settings: s, save, setAutoLaunch } = useSettings();
  const toast = useToast();
  const { info: updateInfo, checking, check, setDialogOpen } = useUpdate();
  const [section, setSection] = useState<Section>(lastSection);
  const scrollRef = useRef<HTMLDivElement>(null);
  const newVersion = updateInfo?.hasUpdate ? updateInfo.latest : undefined;
  useEffect(() => {
    scrollRef.current?.scrollTo({ top: 0 });
  }, [section]);
  const header = (
    <PageHeader
      title={t("nav.settings")}
      actions={
        <Button variant="ghost" icon={<ArrowLeft size={15} />} onClick={onBack}>
          {t("nav.terminal")}
        </Button>
      }
    />
  );
  if (!s) return header;

  const update = (patch: Partial<SettingsInput> | SettingsEdit) => save(patch).catch(toast.error);
  const term = s.terminal;
  const updateTerm = (patch: Partial<TerminalSettings>) => update(({ terminal }) => ({ terminal: { ...terminal, ...patch } }));
  const tools = s.tools;
  const updateTools = <K extends keyof ToolsSettings>(group: K, patch: Partial<ToolsSettings[K]>) =>
    update(({ tools }) => ({ tools: { ...tools, [group]: { ...tools[group], ...patch } } }));
  // 配置文件里手动改成的值不在预设里时也显示出来。
  const scrollbacks = SCROLLBACKS.includes(term.scrollback) ? SCROLLBACKS : [...SCROLLBACKS, term.scrollback].sort((a, b) => a - b);

  const system = (
    <>
      <Group title={t("settings.appearance")}>
        <Row title={t("settings.theme")}>
          <Segmented<ThemeMode>
            value={s.theme}
            onChange={(theme) => update({ theme })}
            options={[
              { value: "system", label: <><Monitor size={14} />{t("settings.theme.system")}</> },
              { value: "light", label: <><Sun size={14} />{t("settings.theme.light")}</> },
              { value: "dark", label: <><Moon size={14} />{t("settings.theme.dark")}</> },
            ]}
          />
        </Row>
        <Row title={t("settings.language")}>
          <Select<Language>
            className="w-36"
            value={s.language}
            onChange={(language) => update({ language })}
            options={[
              { value: "system", label: t("settings.language.system") },
              { value: "zh-CN", label: "简体中文" },
              { value: "zh-TW", label: "繁體中文" },
              { value: "en", label: "English" },
            ]}
          />
        </Row>
      </Group>

      <Group title={t("settings.startup")}>
        <SwitchRow
          title={t("settings.autoLaunch")}
          desc={t("settings.autoLaunchDesc")}
          checked={s.autoLaunch}
          onChange={(v) => setAutoLaunch(v).catch(toast.error)}
        />
        <SwitchRow
          title={t("settings.silentStart")}
          desc={t("settings.silentStartDesc")}
          checked={s.silentStart}
          onChange={(silentStart) => update({ silentStart })}
        />
        <SwitchRow
          title={t("settings.closeToTray")}
          desc={t("settings.closeToTrayDesc")}
          checked={s.closeToTray}
          onChange={(closeToTray) => update({ closeToTray })}
        />
        <Row title={t("settings.minimizeAction")} desc={t("settings.minimizeActionDesc")}>
          <Select<MinimizeAction>
            className="w-32"
            value={s.minimizeAction}
            onChange={(minimizeAction) => update({ minimizeAction })}
            options={[
              { value: "minimize", label: t("settings.minimizeAction.minimize") },
              { value: "close", label: t("settings.minimizeAction.close") },
            ]}
          />
        </Row>
      </Group>

      <Group title={t("settings.about")}>
        <Row title="Rain Term" desc={newVersion ? t("update.found", { version: newVersion }) : t("settings.aboutDesc")}>
          <div className="flex items-center gap-3">
            <span className="relative font-mono text-xs text-muted">
              v{s.version}
              {newVersion && <span className="absolute -top-1 -right-2 size-2 rounded-full bg-red-500" />}
            </span>
            <UpdateRouteMenu onPick={check}>
              {(open) => (
                <Button
                  size="sm"
                  icon={<RefreshCw size={13} className={checking ? "animate-spin" : undefined} />}
                  disabled={checking}
                  onClick={open}
                  title={updateInfo?.checkedAt && t("update.lastChecked", { time: new Date(updateInfo.checkedAt).toLocaleString() })}
                >
                  {t(checking ? "update.checking" : "update.check")}
                </Button>
              )}
            </UpdateRouteMenu>
            {newVersion && (
              <Button size="sm" variant="primary" icon={<ArrowUpCircle size={13} />} onClick={() => setDialogOpen(true)}>
                {t("update.update")}
              </Button>
            )}
          </div>
        </Row>
      </Group>
    </>
  );

  const terminal = (
    <>
      <Group title={t("settings.appearance")}>
        <Row title={t("settings.fontFamily")} desc={t("settings.fontFamilyDesc")}>
          <FontSelect value={term.fontFamily} onChange={(fontFamily) => updateTerm({ fontFamily })} />
        </Row>
        <Row title={t("settings.fontSize")}>
          <Select
            className="w-24"
            value={String(term.fontSize)}
            onChange={(v) => updateTerm({ fontSize: Number(v) })}
            options={FONT_SIZES.map((n) => ({ value: String(n), label: String(n) }))}
          />
        </Row>
        <Row title={t("settings.colorScheme")}>
          <Select<ColorScheme>
            className="w-44"
            value={term.colorScheme}
            onChange={(colorScheme) => updateTerm({ colorScheme })}
            options={[{ value: "auto", label: t("settings.colorScheme.auto") }, ...SCHEMES]}
          />
        </Row>
        <Row title={t("settings.cursorStyle")}>
          <Segmented<CursorStyle>
            value={term.cursorStyle}
            onChange={(cursorStyle) => updateTerm({ cursorStyle })}
            options={[
              { value: "block", label: t("settings.cursorStyle.block") },
              { value: "bar", label: t("settings.cursorStyle.bar") },
              { value: "underline", label: t("settings.cursorStyle.underline") },
            ]}
          />
        </Row>
        <Row title={t("settings.scrollback")} desc={t("settings.scrollbackDesc")}>
          <Select
            className="w-32"
            value={String(term.scrollback)}
            onChange={(v) => updateTerm({ scrollback: Number(v) })}
            options={scrollbacks.map((n) => ({ value: String(n), label: n.toLocaleString() }))}
          />
        </Row>
      </Group>

      <Group title={t("settings.behavior")}>
        <SwitchRow
          title={t("tools.clickMovesCursor")}
          desc={t("tools.clickMovesCursorDesc")}
          checked={tools.enhance.clickMovesCursor}
          onChange={(clickMovesCursor) => updateTools("enhance", { clickMovesCursor })}
        />
      </Group>
    </>
  );

  const sftp = (
    <Group title={t("settings.sftp")}>
      <SwitchRow
        title={t("tools.sftpSudo")}
        desc={t("tools.sftpSudoDesc")}
        checked={tools.sftp.sudo}
        onChange={(sudo) => updateTools("sftp", { sudo })}
      />
      <SwitchRow
        title={t("tools.sftpFollow")}
        desc={t("tools.sftpFollowDesc")}
        checked={tools.sftp.followTerminal}
        onChange={(followTerminal) => updateTools("sftp", { followTerminal })}
      />
      <SwitchRow
        title={t("tools.sftpAutoSize")}
        desc={t("tools.sftpAutoSizeDesc")}
        checked={tools.sftp.autoDirSize}
        onChange={(autoDirSize) => updateTools("sftp", { autoDirSize })}
      />
      <SwitchRow
        title={t("tools.sftpEdit")}
        desc={t("tools.sftpEditDesc")}
        checked={tools.sftp.editFiles}
        onChange={(editFiles) => updateTools("sftp", { editFiles })}
      />
      <div>
        <div className="text-sm">{t("tools.sftpLogSuffixes")}</div>
        <div className="mt-0.5 text-xs text-muted">{t("tools.sftpLogSuffixesDesc")}</div>
        <SuffixInput value={tools.sftp.logSuffixes} onChange={(logSuffixes) => updateTools("sftp", { logSuffixes })} />
      </div>
    </Group>
  );

  const tunnel = (
    <Group title={t("settings.tunnel")}>
      <Row title={t("settings.shell")} desc={t("settings.shellDesc")}>
        <Select<ShellType>
          className="w-36"
          value={s.tunnel.shell}
          onChange={(shell) => update(({ tunnel }) => ({ tunnel: { ...tunnel, shell } }))}
          options={shellOptions().map((v) => ({ value: v, label: SHELL_LABEL[v] }))}
        />
      </Row>
    </Group>
  );

  const sections: { id: Section; icon: ReactNode; label: string; badge?: boolean; content: ReactNode }[] = [
    { id: "system", icon: <Settings2 size={15} />, label: t("settings.system"), badge: !!newVersion, content: system },
    { id: "proxy", icon: <Globe size={15} />, label: t("settings.proxy"), content: <ProxySection proxy={s.proxy} /> },
    { id: "terminal", icon: <SquareTerminal size={15} />, label: t("settings.terminal"), content: terminal },
    { id: "sftp", icon: <FolderTree size={15} />, label: t("settings.sftp"), content: sftp },
    { id: "tunnel", icon: <Cable size={15} />, label: t("settings.tunnel"), content: tunnel },
  ];
  const current = sections.find((x) => x.id === section) ?? sections[0];

  return (
    <>
      {header}
      <div ref={scrollRef} className="min-h-0 flex-1 overflow-y-auto px-6 pb-8 [scrollbar-gutter:stable_both-edges]">
        <div className="mx-auto flex max-w-4xl gap-6">
          <nav className="sticky top-0 flex w-40 shrink-0 flex-col gap-0.5 self-start">
            {sections.map((x) => (
              <button
                key={x.id}
                onClick={() => {
                  lastSection = x.id;
                  setSection(x.id);
                }}
                className={cx(
                  "flex h-8 items-center gap-2 rounded-lg px-2.5 text-left text-sm transition-colors",
                  x.id === current.id ? "bg-subtle font-medium text-ink" : "text-muted hover:bg-subtle hover:text-ink",
                )}
              >
                {x.icon}
                <span className="min-w-0 flex-1 truncate">{x.label}</span>
                {x.badge && <span className="size-2 shrink-0 rounded-full bg-red-500" />}
              </button>
            ))}
          </nav>
          <div className="flex min-w-0 flex-1 flex-col gap-6">{current.content}</div>
        </div>
      </div>
    </>
  );
}
