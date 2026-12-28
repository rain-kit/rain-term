import { writeText } from "@tauri-apps/plugin-clipboard-manager";
import { Check, Circle, CircleArrowUp, Copy, LoaderCircle, Plus, RotateCcw, Trash2, TriangleAlert, X } from "lucide-react";
import { useEffect, useRef, useState, type ReactNode } from "react";
import { dockerApi, errorMessage } from "../lib/api";
import {
  cancelable,
  CHECK_MS,
  checkNetwork,
  checkRow,
  currentStep,
  fromNetworkRow,
  joinWords,
  overallPercent,
  plannedComposeSteps,
  plannedSteps,
  previewCommand,
  removeTask,
  shellSplit,
  startComposeRecreate,
  startRecreate,
  toNetworkRow,
  useRecreateTasks,
  validImageRef,
  splitImage,
  joinImage,
  type NetworkRow,
  type RecreateTarget,
  type RecreateTask,
  type RowError,
  type StepStatus,
} from "../lib/dockerRecreate";
import { shellQuote } from "../lib/dockerfile";
import { t, useI18n } from "../lib/i18n";
import { recommend, searchTags } from "../lib/imageTags";
import { useToast } from "../lib/store";
import type { ComposePlan, ComposeService, RecreateCheckState, RecreatePlan, RecreateState, RecreateStep } from "../lib/types";
import type { MessageKey } from "../locales/zh-CN";
import { Button, cx, Dialog, Field, IconButton, Input, SuggestInput, type Suggestion } from "./ui";

const ROW_ERROR: Record<RowError, MessageKey> = {
  quote: "recreate.errQuote",
  dash: "recreate.errDash",
  name: "recreate.errName",
  rm: "recreate.errRm",
  dashdash: "recreate.errDashDash",
};

const STEP_LABEL: Record<RecreateStep, MessageKey> = {
  pull: "recreate.step.pull",
  stop: "recreate.step.stop",
  create: "recreate.step.create",
  network: "recreate.step.network",
  start: "recreate.step.start",
  check: "recreate.step.check",
  cleanup: "recreate.step.cleanup",
  rollback: "recreate.step.rollback",
  edit: "recreate.step.edit",
  up: "recreate.step.up",
};

/** 原来没在运行时只备份，不停止；compose 服务删除的是配置文件的备份，回滚是恢复配置文件再重建。 */
function stepLabel(step: RecreateStep, state: RecreateState, compose?: boolean) {
  if (compose && step === "cleanup") return t("recreate.step.cleanupBackup");
  if (compose && step === "check") return t("composeRecreate.check");
  if (compose && step === "rollback") return t("recreate.step.rollbackCompose");
  return t(step === "stop" && state === "stopped" ? "recreate.step.backup" : STEP_LABEL[step]);
}

function composeResult(task: RecreateTask, end: NonNullable<RecreateTask["end"]>): { text: string; tone: "ok" | "warn" | "error" } {
  switch (end.type) {
    case "done": {
      const count = task.changes?.length ?? 1;
      const done = count > 1 ? t("composeRecreate.doneMany", { count }) : t("recreate.done", { image: task.to });
      return end.leftover ? { text: `${done}${t("composeRecreate.leftover", { backup: end.leftover })}`, tone: "warn" } : { text: done, tone: "ok" };
    }
    case "failed": {
      const backups = end.backup ? `\n${t("composeRecreate.backups")}\n${end.backup}` : "";
      switch (end.rollback) {
        case "none":
          return { text: t("composeRecreate.unchanged"), tone: "warn" };
        case "restored":
          return { text: t(end.step === "edit" ? "composeRecreate.editFailed" : "composeRecreate.restored") + backups, tone: "warn" };
        case "filesRestored":
          return { text: t("composeRecreate.filesRestored") + backups, tone: "error" };
        case "unrestored":
          return { text: t("composeRecreate.unrestored") + backups, tone: "error" };
        case "unknown":
          return { text: t("composeRecreate.unknown"), tone: "error" };
      }
      break;
    }
    case "cancelled":
      return { text: t("composeRecreate.cancelled"), tone: "warn" };
    case "disconnected":
      return end.changed ? { text: t("recreate.disconnected"), tone: "error" } : { text: t("composeRecreate.unchanged"), tone: "warn" };
  }
  return { text: "", tone: "error" };
}

/** 结束时显示的结果；tone 决定颜色和通知的类型。 */
export function resultOf(task: RecreateTask): { text: string; tone: "ok" | "warn" | "error" } | null {
  const end = task.end;
  if (!end) return null;
  if (task.compose) return composeResult(task, end);
  switch (end.type) {
    case "done":
      return end.leftover
        ? { text: `${t("recreate.done", { image: task.to })}${t("recreate.leftover", { backup: end.leftover })}`, tone: "warn" }
        : { text: t("recreate.done", { image: task.to }), tone: "ok" };
    case "failed":
      switch (end.rollback) {
        case "none":
          return { text: t("recreate.unchanged"), tone: "warn" };
        case "restored":
          return { text: t("recreate.restored"), tone: "warn" };
        case "unrestored":
          return { text: t("recreate.unrestored", { backup: end.backup, name: task.name }), tone: "error" };
        case "unknown":
          return { text: t("recreate.unknown", { backup: end.backup }), tone: "error" };
      }
      break;
    case "cancelled":
      return { text: t("recreate.cancelled"), tone: "warn" };
    case "disconnected":
      return end.changed ? { text: t("recreate.disconnected"), tone: "error" } : { text: t("recreate.disconnectedUnchanged"), tone: "warn" };
  }
  return null;
}

function stateText(s: RecreateCheckState) {
  const code = s.exitCode ?? "?";
  if (s.restarts > 0 || s.restarting) return t("recreate.stateRestarting", { count: s.restarts, code });
  if (!s.running) return t("recreate.stateExited", { code });
  return t("recreate.stateUnknown");
}

interface Props {
  /** 要更换的容器（或 compose 服务）所在的标签和容器；为 null 时不显示。 */
  target: RecreateTarget | null;
  connId: string;
  /** 连接名，生产环境的提示里用。 */
  connName: string;
  production: boolean;
  /** 服务器上要通过 sudo 使用 Docker；终端断开后为 undefined，只能查看已有任务。 */
  sudo?: boolean;
  /** 更换结束时调用，用来弹出通知。 */
  onEnd: (t: RecreateTask) => void;
  onClose: () => void;
}

/** 容器面板右键的“更换镜像”：确认阶段编辑参数，确认后显示后台执行的进度和结果。 */
export default function DockerRecreate(props: Props) {
  const tasks = useRecreateTasks();
  const target = props.target;
  if (!target) return null;
  const task = tasks.find((x) => x.tabKey === target.tabKey && x.container === target.id);
  // 结束的任务看过就丢掉；进行中的关闭弹窗后在后台继续。
  const close = () => {
    if (task?.end) removeTask(target.tabKey, target.id);
    props.onClose();
  };
  if (task) return <RunView task={task} onClose={close} />;
  const key = `${target.tabKey}:${target.id}`;
  if (target.compose) return <ComposeForm key={key} {...props} target={target} container={target.compose.container} onClose={close} />;
  return <ConfirmForm key={key} {...props} target={target} onClose={close} />;
}

/** 配置文件在工作目录下时只显示文件名。 */
const relativeTo = (file: string, dir: string) => (dir && file.startsWith(`${dir}/`) ? file.slice(dir.length + 1) : file);

/** compose 项目里的一个服务：镜像可以修改，改了之后显示配置文件那一行改动前后的内容。 */
function ServiceCard({
  svc,
  dir,
  value,
  ready,
  autoFocus,
  connId,
  sudo,
  onChange,
}: {
  svc: ComposeService;
  dir: string;
  value: { repo: string; tag: string };
  /** 项目能更换时才查询版本。 */
  ready: boolean;
  autoFocus: boolean;
  connId: string;
  sudo?: boolean;
  onChange: (v: { repo: string; tag: string }) => void;
}) {
  const { t, tm } = useI18n();
  const editable = !!svc.image && !svc.blocked;
  const tags = useImageTags(connId, sudo, value.repo, ready && editable);
  const from = svc.image ?? "";
  const image = joinImage(value.repo, value.tag);
  const changed = editable && image !== from;
  const running = svc.state !== "stopped";
  return (
    <div className="flex flex-col gap-2 rounded-lg border border-line px-3 py-2.5">
      <div className="flex min-w-0 items-center gap-2 text-sm">
        <span className={cx("size-2 shrink-0 rounded-full", running ? "bg-emerald-500" : "bg-zinc-400")} />
        <span className="shrink-0 font-medium">{svc.service}</span>
        <span className="shrink-0 text-xs text-muted">
          {t(running ? "composeRecreate.stateRunning" : "composeRecreate.stateStopped")}
          {svc.containers.length > 1 && ` · ${t("composeRecreate.replicas", { count: svc.containers.length })}`}
        </span>
        <span className="min-w-0 flex-1" />
        {svc.file && (
          <span className="min-w-0 truncate font-mono text-[11px] text-muted" title={`${svc.file}:${svc.line}`}>
            {relativeTo(svc.file, dir)}:{svc.line}
          </span>
        )}
      </div>
      {svc.blocked ? (
        <div className="text-xs text-red-600 dark:text-red-400">{tm(svc.blocked)}</div>
      ) : (
        editable && (
          <>
            <ImageField
              repo={value.repo}
              tag={value.tag}
              original={from}
              tags={tags}
              autoFocus={autoFocus}
              compact
              onRepo={(repo) => onChange({ ...value, repo })}
              onTag={(tag) => onChange({ ...value, tag })}
            />
            {changed && (
              <div className="overflow-auto rounded-lg bg-subtle px-2.5 py-2 font-mono text-xs whitespace-pre select-text">
                <div className="text-red-600 dark:text-red-400">- {svc.prefix + from + svc.suffix}</div>
                <div className="text-emerald-600 dark:text-emerald-400">+ {svc.prefix + image + svc.suffix}</div>
              </div>
            )}
          </>
        )
      )}
    </div>
  );
}

/** 更换 compose 项目里服务的镜像：只改配置文件里这些服务的 image 那一行，再用 docker compose up 重建这些服务。 */
function ComposeForm({ target, container, connId, connName, production, sudo, onEnd, onClose }: Props & { target: RecreateTarget; container: string }) {
  const { t, tm } = useI18n();
  const [plan, setPlan] = useState<ComposePlan | null>(null);
  const [loadError, setLoadError] = useState<string>();
  const [values, setValues] = useState<Record<string, { repo: string; tag: string }>>({});
  const [submitting, setSubmitting] = useState(false);
  const [submitError, setSubmitError] = useState<string>();

  useEffect(() => {
    if (sudo === undefined) return;
    let stale = false;
    dockerApi.composePlan(connId, container, sudo).then(
      (p) => {
        if (stale) return;
        setPlan(p);
        setValues(Object.fromEntries(p.services.map((s) => [s.service, splitImage(s.image ?? "")])));
      },
      (e) => !stale && setLoadError(errorMessage(e)),
    );
    return () => {
      stale = true;
    };
  }, []);

  const title = t("recreate.title", { name: target.name });
  if (!plan) {
    const error = loadError && t("composeRecreate.loadFailed", { error: loadError });
    return <Loading title={title} sudo={sudo} error={error} text={t("composeRecreate.loading")} onClose={onClose} />;
  }

  const editable = plan.services.filter((s) => s.file && s.image && !s.blocked);
  const changes = editable
    .map((s) => ({ svc: s, image: joinImage(values[s.service]?.repo ?? "", values[s.service]?.tag ?? "") }))
    .filter((c) => c.image !== c.svc.image);
  const ok = !plan.blocked && changes.length > 0 && changes.every((c) => validImageRef(c.image)) && sudo !== undefined;
  const running = changes.filter((c) => c.svc.state !== "stopped").map((c) => c.svc.service);
  const stopped = changes.filter((c) => c.svc.state === "stopped").map((c) => c.svc.service);
  const anyRunning = changes.length ? running.length > 0 : plan.services.some((s) => s.state !== "stopped");
  const sudoPrefix = sudo ? "sudo " : "";
  const compose = `${sudoPrefix}${plan.command.map(shellQuote).join(" ")}`;
  const upWords = (services: string[]) => [
    "--no-build", "--pull", "never",
    ...plan.services.flatMap((s) => (s.scale && services.includes(s.service) ? ["--scale", `${s.service}=${s.scale}`] : [])),
    ...services,
  ];
  const preview = [
    ...[...new Set(changes.map((c) => c.image))].map((i) => `${sudoPrefix}docker pull ${shellQuote(i)}`),
    ...(running.length ? [`${compose} up -d --no-deps ${joinWords(upWords(running))}`] : []),
    ...(stopped.length ? [`${compose} up --no-start --no-deps ${joinWords(upWords(stopped))}`] : []),
  ].join("\n");
  const firstEditable = editable[0]?.service;

  const submit = () => {
    if (!ok || submitting || sudo === undefined) return;
    setSubmitting(true);
    setSubmitError(undefined);
    const input = { container, revision: plan.revision, changes: changes.map((c) => ({ service: c.svc.service, file: c.svc.file ?? "", from: c.svc.image ?? "", image: c.image })) };
    startComposeRecreate({ target, connId, sudo, plan, input, onEnd }).catch((e) => {
      setSubmitError(errorMessage(e));
      setSubmitting(false);
    });
  };

  return (
    <Dialog
      open
      divided
      width="max-w-2xl"
      title={title}
      onClose={onClose}
      footer={
        <>
          <Button onClick={onClose}>{t("common.cancel")}</Button>
          <Button
            variant={production ? "danger" : "primary"}
            disabled={!ok || submitting}
            icon={submitting ? <LoaderCircle size={14} className="animate-spin" /> : undefined}
            onClick={submit}
          >
            {t("recreate.confirm")}
          </Button>
        </>
      }
    >
      <div className="flex flex-col gap-4">
        <p className="text-xs leading-relaxed text-muted">{t("composeRecreate.notice")}</p>
        {plan.blocked && <Banner tone="error">{tm(plan.blocked)}</Banner>}
        {plan.warning && !plan.blocked && <Banner tone="warn">{tm(plan.warning)}</Banner>}
        <dl className="grid grid-cols-[auto_minmax(0,1fr)] gap-x-4 gap-y-1 text-sm">
          <dt className="text-muted">{t("composeRecreate.dir")}</dt>
          <dd className="min-w-0 font-mono text-[13px] break-all select-text">{plan.dir}</dd>
          <dt className="text-muted">{t("composeRecreate.file")}</dt>
          <dd className="min-w-0 font-mono text-[13px] break-all select-text">{plan.files.map((f) => relativeTo(f, plan.dir)).join(", ")}</dd>
        </dl>

        <Field label={t("composeRecreate.services")} hint={t("recreate.imageHint")}>
          <div className="flex flex-col gap-2">
            {plan.services.map((s) => (
              <ServiceCard
                key={s.service}
                svc={s}
                dir={plan.dir}
                value={values[s.service] ?? { repo: "", tag: "" }}
                ready={!plan.blocked}
                autoFocus={s.service === firstEditable}
                connId={connId}
                sudo={sudo}
                onChange={(v) => setValues((m) => ({ ...m, [s.service]: v }))}
              />
            ))}
            {!plan.services.length && <div className="text-xs text-muted">{t("composeRecreate.noServices")}</div>}
          </div>
        </Field>

        {!plan.blocked && editable.length > 0 && (
          <>
            {changes.length > 0 && plan.command.length > 0 && <Preview text={preview} />}
            <StepList steps={plannedComposeSteps()} state={anyRunning ? "running" : "stopped"} compose />
            {stopped.length > 0 && <div className="text-xs text-muted">{t("composeRecreate.stopped", { services: stopped.join(", ") })}</div>}
          </>
        )}
        {production && <div className="text-xs text-red-600 dark:text-red-400">{t("composeRecreate.prod", { name: connName })}</div>}
        {submitError && <Banner tone="error">{submitError}</Banner>}
      </div>
    </Dialog>
  );
}

let rowSeq = 0;
/** multiline 在还原参数时定下来，编辑中不变：单行输入框会去掉换行符，值里有换行时要用多行的。 */
const hasBreak = (s: string) => /[\r\n]/.test(s);
const toRow = (text: string) => ({ key: ++rowSeq, text, multiline: hasBreak(text) });
const toRows = (options: string[][]) => options.map((o) => toRow(joinWords(o)));

/** 一项参数的输入框，外观和 Input 一样。 */
function WordsInput({ multiline, invalid, value, placeholder, onChange }: { multiline: boolean; invalid: boolean; value: string; placeholder?: string; onChange: (v: string) => void }) {
  if (!multiline) return <Input mono invalid={invalid} value={value} placeholder={placeholder} onChange={(e) => onChange(e.target.value)} />;
  return (
    <textarea
      spellCheck={false}
      autoComplete="off"
      rows={Math.min(8, Math.max(2, value.split("\n").length))}
      value={value}
      placeholder={placeholder}
      onChange={(e) => onChange(e.target.value)}
      className={cx(
        "w-full resize-y rounded-lg border bg-surface px-2.5 py-1.5 font-mono text-[13px] text-ink outline-none transition-colors placeholder:text-muted/60 focus:border-accent focus:ring-3 focus:ring-accent/15",
        invalid ? "border-red-500 focus:border-red-500 focus:ring-red-500/15" : "border-line",
      )}
    />
  );
}

/** 镜像的可用版本；error 是查询镜像仓库失败的原因，服务器已有的版本照常列出。 */
export type TagList = { local: string[]; remote: string[]; error?: unknown };

/** 查到的版本按连接和镜像路径缓存一段时间，重新打开弹窗时不用再等。 */
const TAGS_TTL = 5 * 60 * 1000;
const tagsCache = new Map<string, { at: number; data: TagList }>();
/** 修改镜像路径后停顿这么久再查询。 */
const TAGS_DEBOUNCE = 500;

/** 镜像路径的可用版本；ready 之前不查询。 */
export function useImageTags(connId: string, sudo: boolean | undefined, repo: string, ready: boolean) {
  const [tags, setTags] = useState<TagList | "loading" | null>(null);
  const queried = useRef(false);
  useEffect(() => {
    if (!ready || sudo === undefined || repo.includes("@") || !validImageRef(repo)) {
      setTags(null);
      return;
    }
    const key = `${connId}\n${repo}`;
    const hit = tagsCache.get(key);
    if (hit && Date.now() - hit.at < TAGS_TTL) {
      setTags(hit.data);
      queried.current = true;
      return;
    }
    setTags("loading");
    let stale = false;
    const timer = setTimeout(
      () => {
        dockerApi.imageTags(connId, repo, sudo).then(
          (data) => {
            if (!data.error) tagsCache.set(key, { at: Date.now(), data });
            if (!stale) setTags(data);
          },
          (e) => !stale && setTags({ local: [], remote: [], error: e }),
        );
      },
      queried.current ? TAGS_DEBOUNCE : 0,
    );
    queried.current = true;
    return () => {
      stale = true;
      clearTimeout(timer);
    };
  }, [ready, repo]);
  return tags;
}

/** 新镜像：左边镜像路径，右边版本号，版本号可以从下拉列表选择；original 是原来的镜像。 */
function ImageField(o: {
  repo: string;
  tag: string;
  original: string;
  tags: TagList | "loading" | null;
  /** 默认自动聚焦版本号。 */
  autoFocus?: boolean;
  /** 不显示标题和说明，用在 compose 服务的卡片里。 */
  compact?: boolean;
  /** 仓库里原来的版本有更新时传入：版本号没改时在输入框里显示“新版本”，点击后用这个版本更换。 */
  onUpdate?: () => void;
  onRepo: (v: string) => void;
  onTag: (v: string) => void;
}) {
  const { t } = useI18n();
  // 改过版本号后按输入搜索全部版本，没改过或清空时列出推荐的版本。
  const [edited, setEdited] = useState(false);
  const ok = validImageRef(joinImage(o.repo, o.tag));
  const original = splitImage(o.original);
  const menu = tagSuggestions(o.tags, o.tag, edited, original, o.repo);
  const showUpdate = !!o.onUpdate && ok && o.repo === original.repo && (o.tag || "latest") === (original.tag || "latest");
  const update = showUpdate && (
    <button
      type="button"
      title={t("recreate.updateHint", { tag: o.tag || "latest" })}
      onMouseDown={(e) => e.preventDefault()}
      onClick={o.onUpdate}
      className="mr-0.5 flex h-6 shrink-0 items-center gap-1 rounded-md bg-accent/12 px-1.5 text-[11px] font-medium whitespace-nowrap text-accent transition-colors hover:bg-accent/20"
    >
      <CircleArrowUp size={12} />
      {t("recreate.update")}
    </button>
  );
  const inputs = (
    <div className={cx("grid items-center gap-2", showUpdate ? "grid-cols-[minmax(0,1fr)_auto_minmax(0,16rem)]" : "grid-cols-[minmax(0,1fr)_auto_minmax(0,12rem)]")}>
      <Input mono invalid={!ok} aria-label={t("recreate.imageRepo")} value={o.repo} onChange={(e) => o.onRepo(e.target.value.trim())} />
      <span className="font-mono text-muted">:</span>
      <SuggestInput
        mono
        autoFocus={o.autoFocus ?? true}
        invalid={!ok}
        aria-label={t("recreate.imageTag")}
        menuLabel={t("recreate.tagsOpen")}
        placeholder="latest"
        value={o.tag}
        items={menu.items}
        status={menu.status}
        extra={update ? { node: update, width: "6.5rem" } : undefined}
        onChange={(v, picked) => {
          o.onTag(v.trim());
          setEdited(!picked);
        }}
      />
    </div>
  );
  if (o.compact) {
    return (
      <div>
        {inputs}
        {!ok && <div className="mt-1 text-xs text-red-600 dark:text-red-400">{t("recreate.imageInvalid")}</div>}
      </div>
    );
  }
  return (
    <Field label={t("recreate.image")} error={ok ? undefined : t("recreate.imageInvalid")} hint={t("recreate.imageHint")}>
      {inputs}
    </Field>
  );
}

/** 只读的命令预览，带复制按钮。 */
export function Preview({ text }: { text: string }) {
  const { t } = useI18n();
  const toast = useToast();
  return (
    <Field
      label={t("recreate.preview")}
      extra={
        <IconButton label={t("recreate.copy")} size="sm" className="size-6" onClick={() => writeText(text).then(() => toast.success(t("recreate.copied")), toast.error)}>
          <Copy size={13} />
        </IconButton>
      }
    >
      <pre className="max-h-48 overflow-auto rounded-lg bg-subtle px-2.5 py-2 font-mono text-xs break-all whitespace-pre-wrap text-ink select-text">{text}</pre>
    </Field>
  );
}

function StepList({ steps, state, compose }: { steps: RecreateStep[]; state: RecreateState; compose?: boolean }) {
  const { t } = useI18n();
  return (
    <Field label={t("recreate.steps")}>
      <ol className="flex flex-wrap items-center gap-x-1.5 gap-y-1 text-xs text-muted">
        {steps.map((s, i) => (
          <li key={s} className="flex items-center gap-1.5">
            {i > 0 && <span className="text-muted/50">→</span>}
            <span className="text-ink">{stepLabel(s, state, compose)}</span>
          </li>
        ))}
      </ol>
    </Field>
  );
}

function Loading({ title, sudo, error, text, onClose }: { title: string; sudo?: boolean; error?: string; text: string; onClose: () => void }) {
  const { t } = useI18n();
  return (
    <Dialog open divided width="max-w-2xl" title={title} onClose={onClose} footer={<Button onClick={onClose}>{t("common.close")}</Button>}>
      {sudo === undefined ? (
        <div className="py-6 text-center text-sm text-muted">{t("recreate.notConnected")}</div>
      ) : error ? (
        <div className="py-6 text-center text-sm text-red-600 dark:text-red-400">{error}</div>
      ) : (
        <div className="flex items-center justify-center gap-2 py-6 text-sm text-muted">
          <LoaderCircle size={15} className="animate-spin" />
          {text}
        </div>
      )}
    </Dialog>
  );
}

function ConfirmForm({ target, connId, connName, production, sudo, onEnd, onClose }: Props & { target: RecreateTarget }) {
  const { t, tm } = useI18n();
  const [plan, setPlan] = useState<RecreatePlan | null>(null);
  const [loadError, setLoadError] = useState<string>();
  const [repo, setRepo] = useState("");
  const [tag, setTag] = useState("");
  const [rows, setRows] = useState<ReturnType<typeof toRow>[]>([]);
  const [command, setCommand] = useState("");
  const [networks, setNetworks] = useState<NetworkRow[]>([]);
  const [submitting, setSubmitting] = useState(false);
  const [submitError, setSubmitError] = useState<string>();
  const tags = useImageTags(connId, sudo, repo, !!plan);
  const [hasUpdate, setHasUpdate] = useState(false);

  useEffect(() => {
    if (!plan || sudo === undefined || plan.compose || plan.autoRemove) return;
    let stale = false;
    dockerApi.imageUpdate(connId, plan.image, plan.imageId, sudo).then(
      (v) => !stale && setHasUpdate(v),
      () => {},
    );
    return () => {
      stale = true;
    };
  }, [plan]);

  const reset = (p: RecreatePlan) => {
    setRows(toRows(p.options));
    setCommand(joinWords(p.command));
    setNetworks(p.networks.map(toNetworkRow));
  };

  useEffect(() => {
    if (sudo === undefined) return;
    let stale = false;
    dockerApi.recreatePlan(connId, target.id, sudo).then(
      (p) => {
        if (stale) return;
        setPlan(p);
        const s = splitImage(p.image);
        setRepo(s.repo);
        setTag(s.tag);
        reset(p);
      },
      (e) => !stale && setLoadError(errorMessage(e)),
    );
    return () => {
      stale = true;
    };
  }, []);

  const title = t("recreate.title", { name: target.name });
  if (!plan) {
    const error = loadError && t("recreate.loadFailed", { error: loadError });
    return <Loading title={title} sudo={sudo} error={error} text={t("recreate.loading")} onClose={onClose} />;
  }

  const blocked = plan.compose ? t("docker.recreateCompose", { project: plan.compose }) : plan.autoRemove ? t("docker.recreateAutoRemove") : undefined;
  const image = joinImage(repo, tag);
  const imageOk = validImageRef(image);
  const rowErrors = rows.map((r) => checkRow(r.text));
  const commandWords = shellSplit(command);
  const netOk = networks.map(checkNetwork);
  const options = rows.map((r) => shellSplit(r.text) ?? []).filter((w) => w.length > 0);
  const nets = networks.map(fromNetworkRow);
  const ok = !blocked && imageOk && rowErrors.every((e) => !e) && !!commandWords && netOk.every(Boolean) && sudo !== undefined;
  const preview = previewCommand({ sudo: !!sudo, name: plan.name, image, options, command: commandWords ?? [], networks: nets });

  const submit = () => {
    if (!ok || submitting || sudo === undefined) return;
    setSubmitting(true);
    setSubmitError(undefined);
    startRecreate({
      tabKey: target.tabKey,
      connId,
      sudo,
      plan,
      input: { container: plan.id, id: plan.id, imageId: plan.imageId, revision: plan.revision, state: plan.state, image, options, command: commandWords ?? [], networks: nets },
      onEnd,
    }).catch((e) => {
      setSubmitError(errorMessage(e));
      setSubmitting(false);
    });
  };

  const setRow = (key: number, text: string) => setRows((l) => l.map((r) => (r.key === key ? { ...r, text } : r)));
  const setNet = (i: number, patch: Partial<NetworkRow>) => setNetworks((l) => l.map((n, j) => (j === i ? { ...n, ...patch } : n)));

  return (
    <Dialog
      open
      divided
      width="max-w-2xl"
      title={title}
      onClose={onClose}
      footer={
        <>
          <Button variant="ghost" className="mr-auto" icon={<RotateCcw size={14} />} disabled={!!blocked} onClick={() => reset(plan)}>
            {t("recreate.reset")}
          </Button>
          <Button onClick={onClose}>{t("common.cancel")}</Button>
          <Button
            variant={production ? "danger" : "primary"}
            disabled={!ok || submitting}
            icon={submitting ? <LoaderCircle size={14} className="animate-spin" /> : undefined}
            onClick={submit}
          >
            {t("recreate.confirm")}
          </Button>
        </>
      }
    >
      <div className="flex flex-col gap-4">
        <p className="text-xs leading-relaxed text-muted">{t("recreate.notice")}</p>
        {blocked && <Banner tone="error">{blocked}</Banner>}
        <p className="min-w-0 break-all text-sm">
          {t("recreate.name", { name: plan.name })}
          <span className="ml-2 text-xs text-muted">{t("recreate.nameHint")}</span>
        </p>
        <ImageField repo={repo} tag={tag} original={plan.image} tags={tags} onUpdate={hasUpdate ? submit : undefined} onRepo={setRepo} onTag={setTag} />

        <Field label={t("recreate.options")} hint={t("recreate.optionsHint")}>
          <div className="flex flex-col gap-1.5">
            {rows.map((r, i) => (
              <div key={r.key}>
                <div className="flex items-center gap-1.5">
                  <WordsInput multiline={r.multiline} invalid={!!rowErrors[i]} value={r.text} placeholder="-e KEY=value" onChange={(v) => setRow(r.key, v)} />
                  <IconButton label={t("recreate.removeOption")} size="sm" tone="danger" onClick={() => setRows((l) => l.filter((x) => x.key !== r.key))}>
                    <Trash2 size={14} />
                  </IconButton>
                </div>
                {rowErrors[i] && <div className="mt-0.5 text-xs text-red-600 dark:text-red-400">{t(ROW_ERROR[rowErrors[i]])}</div>}
              </div>
            ))}
            <Button size="sm" variant="ghost" className="self-start" icon={<Plus size={13} />} onClick={() => setRows((l) => [...l, toRow("")])}>
              {t("recreate.addOption")}
            </Button>
          </div>
        </Field>

        <Field
          label={t("recreate.command")}
          hint={t("recreate.commandHint")}
          error={commandWords ? undefined : t("recreate.errQuote")}
        >
          <WordsInput multiline={plan.command.some(hasBreak)} invalid={!commandWords} value={command} placeholder={t("recreate.commandPlaceholder")} onChange={setCommand} />
        </Field>

        {networks.length > 0 && (
          <Field label={t("recreate.networks")} hint={t("recreate.networksHint")}>
            <div className="flex flex-col gap-1.5">
              <div className="grid grid-cols-[minmax(0,1fr)_minmax(0,1fr)_minmax(0,9rem)_1.75rem] gap-1.5 text-[11px] text-muted">
                <span>{t("recreate.networkName")}</span>
                <span>{t("recreate.networkAliases")}</span>
                <span>{t("recreate.networkIp")}</span>
              </div>
              {networks.map((n, i) => (
                <div key={i}>
                  <div className="grid grid-cols-[minmax(0,1fr)_minmax(0,1fr)_minmax(0,9rem)_1.75rem] items-center gap-1.5">
                    <Input mono invalid={!netOk[i]} value={n.name} onChange={(e) => setNet(i, { name: e.target.value })} />
                    <Input mono value={n.aliases} onChange={(e) => setNet(i, { aliases: e.target.value })} />
                    <Input mono value={n.ip} placeholder="—" onChange={(e) => setNet(i, { ip: e.target.value })} />
                    <IconButton label={t("recreate.removeNetwork")} size="sm" tone="danger" onClick={() => setNetworks((l) => l.filter((_, j) => j !== i))}>
                      <Trash2 size={14} />
                    </IconButton>
                  </div>
                  {!netOk[i] && <div className="mt-0.5 text-xs text-red-600 dark:text-red-400">{t("recreate.networkInvalid")}</div>}
                </div>
              ))}
            </div>
          </Field>
        )}

        <Preview text={preview} />
        <StepList steps={plannedSteps(plan.state, nets.length)} state={plan.state} />

        {plan.unsupported.length > 0 && (
          <Banner tone="warn" title={t("recreate.lost")}>
            <div className="mb-1">{t("recreate.lostHint")}</div>
            <ul className="list-disc pl-4">
              {plan.unsupported.map((m, i) => (
                <li key={i}>{tm(m)}</li>
              ))}
            </ul>
          </Banner>
        )}
        {production && <div className="text-xs text-red-600 dark:text-red-400">{t("recreate.prod", { name: connName })}</div>}
        {submitError && <Banner tone="error">{submitError}</Banner>}
      </div>
    </Dialog>
  );
}

/**
 * 版本号的下拉内容。没改过版本号时列出和输入框里的版本同一类的最新版本，改过之后在全部版本里搜索；
 * 服务器上已有的版本标出来。original 是原容器的镜像，镜像路径没变时标出正在用的版本。
 */
export function tagSuggestions(
  tags: TagList | "loading" | null,
  tag: string,
  edited: boolean,
  original: { repo: string; tag: string },
  repo: string,
): { items: Suggestion[]; status?: ReactNode } {
  if (!tags) return { items: [] };
  const loading = tags === "loading";
  const list = loading ? null : tags;
  const current = repo === original.repo ? original.tag || "latest" : undefined;
  const local = new Set(list?.local);
  const sub = (v: string) => (v === current ? t("recreate.tagCurrent") : local.has(v) ? t("recreate.tagsLocal") : undefined);
  const loadingRow = (
    <span className="flex items-center gap-1.5">
      <LoaderCircle size={12} className="animate-spin" />
      {t("recreate.tagsLoading")}
    </span>
  );
  const errorRow = list?.error ? <span className="text-red-600 dark:text-red-400">{errorMessage(list.error)}</span> : undefined;

  if (edited && tag) {
    const all = list ? [...new Set([...list.remote, ...list.local])] : [];
    const found = searchTags(all, tag);
    const items = found.items.map((v) => ({ value: v, sub: sub(v) }));
    const status = loading
      ? loadingRow
      : found.more > 0
        ? t("recreate.tagsMore", { count: found.more })
        : items.length
          ? undefined
          : (errorRow ?? t("recreate.tagsNoMatch"));
    return { items, status };
  }

  if (!list) return { items: [], status: loadingRow };
  const group = t("recreate.tagsLatest");
  const items: Suggestion[] = recommend(list.remote, tag).map((v) => ({ value: v, group, sub: sub(v) }));
  const status = errorRow ?? (list.remote.length && !items.length ? t("recreate.tagsNone") : undefined);
  return { items, status };
}

function Banner({ tone, title, children }: { tone: "ok" | "warn" | "error"; title?: string; children: ReactNode }) {
  return (
    <div
      className={cx(
        "rounded-lg border px-3 py-2 text-xs leading-relaxed",
        tone === "ok" && "border-emerald-500/30 bg-emerald-500/8 text-emerald-700 dark:text-emerald-400",
        tone === "warn" && "border-amber-500/30 bg-amber-500/8 text-amber-700 dark:text-amber-400",
        tone === "error" && "border-red-500/30 bg-red-500/8 text-red-700 dark:text-red-400",
      )}
    >
      {title && <div className="mb-1 font-medium">{title}</div>}
      {children}
    </div>
  );
}

function StepIcon({ status }: { status: StepStatus }) {
  switch (status) {
    case "run":
      return <LoaderCircle size={15} className="animate-spin text-accent" />;
    case "done":
      return <Check size={15} className="text-emerald-500" />;
    case "failed":
      return <X size={15} className="text-red-500" />;
    default:
      return <Circle size={13} className={cx("mx-px", status === "skipped" ? "text-muted/40" : "text-muted")} />;
  }
}

function RunView({ task, onClose }: { task: RecreateTask; onClose: () => void }) {
  const { t, tm } = useI18n();
  const [now, setNow] = useState(Date.now);
  const [cancelling, setCancelling] = useState(false);
  const step = currentStep(task);
  useEffect(() => {
    if (step !== "check") return;
    const timer = setInterval(() => setNow(Date.now()), 250);
    return () => clearInterval(timer);
  }, [step]);
  const result = resultOf(task);
  const percent = overallPercent(task, now);
  const failed = task.end?.type === "failed" ? task.end : undefined;

  const cancel = () => {
    if (!task.id) return;
    setCancelling(true);
    dockerApi
      .recreateCancel(task.id)
      .catch(() => false)
      .then(() => setCancelling(false));
  };

  const detail = (s: RecreateStep, status: StepStatus) => {
    if (s === "pull" && task.upToDate && status !== "skipped") return t("recreate.upToDate");
    if (status !== "run") return null;
    const p = task.progress;
    if (s === "pull" && p && p.total > 0) return t("recreate.layers", { done: p.done, total: p.total });
    if (s === "network" && p && p.total > 0) return `${p.done}/${p.total}`;
    if (s === "check" && task.checkAt && task.state !== "stopped") return t("recreate.countdown", { n: Math.max(0, Math.ceil((CHECK_MS - (now - task.checkAt)) / 1000)) });
    return null;
  };

  return (
    <Dialog
      open
      divided
      width="max-w-xl"
      title={t("recreate.title", { name: task.name })}
      onClose={onClose}
      footer={
        <>
          {cancelable(task) && (
            <Button disabled={cancelling} onClick={cancel}>
              {t("recreate.cancel")}
            </Button>
          )}
          <Button variant={task.end ? "primary" : "secondary"} onClick={onClose}>
            {t("common.close")}
          </Button>
        </>
      }
    >
      <div className="flex flex-col gap-4">
        {task.changes ? (
          <div className="text-sm">
            {t("composeRecreate.running", { name: task.name })}
            <ul className="mt-1 flex flex-col gap-0.5 font-mono text-[13px]">
              {task.changes.map((c) => (
                <li key={c.service} className="break-all">
                  <span className="text-muted">{c.service}:</span> {c.from} → {c.to}
                </li>
              ))}
            </ul>
          </div>
        ) : (
          <div className="text-sm">
            {t("recreate.running", { name: task.name })}
            <span className="font-mono text-[13px]">
              {task.from} → {task.to}
            </span>
          </div>
        )}
        <div className="flex items-center gap-3">
          <div className="relative h-2 flex-1 overflow-hidden rounded-full bg-subtle">
            {percent === null ? (
              <div className="absolute inset-y-0 w-2/5 animate-indeterminate rounded-full bg-accent" />
            ) : (
              <div
                className={cx("h-full rounded-full transition-[width] duration-300", task.end && task.end.type !== "done" ? "bg-amber-500" : "bg-accent")}
                style={{ width: `${percent}%` }}
              />
            )}
          </div>
          <span className="w-10 text-right text-xs text-muted tabular-nums">{percent === null ? "" : `${percent}%`}</span>
        </div>

        <ol className="flex flex-col gap-1">
          {task.steps.map(({ step: s, status }) => {
            const d = detail(s, status);
            const isFailed = status === "failed" && failed?.step === s;
            return (
              <li key={s} className="flex flex-col">
                <div className="flex items-center gap-2.5 py-1 text-[13px]">
                  <span className="flex w-4 shrink-0 justify-center">
                    <StepIcon status={status} />
                  </span>
                  <span className={cx("flex-1", status === "skipped" && "text-muted/60", status === "wait" && "text-muted", status === "run" && "font-medium")}>
                    {stepLabel(s, task.state, task.compose)}
                  </span>
                  {d && <span className="text-xs text-muted tabular-nums">{d}</span>}
                </div>
                {isFailed && failed && (
                  <div className="mb-1 ml-6.5 flex flex-col gap-1 text-xs">
                    {failed.state && <div className="text-red-600 dark:text-red-400">{stateText(failed.state)}</div>}
                    {failed.issues?.map((issue, i) => <div key={i} className="text-red-600 dark:text-red-400">{tm(issue)}</div>)}
                    {failed.reason.length > 0 && (
                      <div className="font-mono break-all whitespace-pre-wrap text-red-600 select-text dark:text-red-400">{(task.compose ? failed.reason : failed.reason.slice(-2)).join("\n")}</div>
                    )}
                    {failed.logs && (
                      <details className="text-muted">
                        <summary className="cursor-pointer select-none hover:text-ink">{t("recreate.logs")}</summary>
                        <pre className="mt-1 max-h-48 overflow-auto rounded-md bg-subtle px-2 py-1.5 font-mono text-[11px] whitespace-pre-wrap text-ink select-text">
                          {failed.logs.length ? failed.logs.join("\n") : t("recreate.noLogs")}
                        </pre>
                      </details>
                    )}
                  </div>
                )}
              </li>
            );
          })}
        </ol>

        {result ? (
          <Banner tone={result.tone}>
            <div className="flex items-start gap-1.5">
              {result.tone === "error" && <TriangleAlert size={14} className="mt-0.5 shrink-0" />}
              <span className="break-all whitespace-pre-wrap select-text">{result.text}</span>
            </div>
          </Banner>
        ) : (
          <div className="text-xs text-muted">{t("recreate.background")}</div>
        )}
      </div>
    </Dialog>
  );
}
