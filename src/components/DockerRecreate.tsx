import { writeText } from "@tauri-apps/plugin-clipboard-manager";
import { Check, Circle, Copy, LoaderCircle, Plus, RotateCcw, Trash2, TriangleAlert, X } from "lucide-react";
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
  plannedSteps,
  previewCommand,
  removeTask,
  shellSplit,
  startRecreate,
  toNetworkRow,
  useRecreateTasks,
  validImageRef,
  splitImage,
  joinImage,
  type NetworkRow,
  type RecreateTask,
  type RowError,
  type StepStatus,
} from "../lib/dockerRecreate";
import { t, useI18n } from "../lib/i18n";
import { recommend, searchTags } from "../lib/imageTags";
import { useToast } from "../lib/store";
import type { RecreateCheckState, RecreatePlan, RecreateState, RecreateStep } from "../lib/types";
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
};

/** 原来没在运行时只备份，不停止。 */
const stepLabel = (step: RecreateStep, state: RecreateState) => t(step === "stop" && state === "stopped" ? "recreate.step.backup" : STEP_LABEL[step]);

/** 结束时显示的结果；tone 决定颜色和通知的类型。 */
export function resultOf(task: RecreateTask): { text: string; tone: "ok" | "warn" | "error" } | null {
  const end = task.end;
  if (!end) return null;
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
  /** 要更换的容器所在的标签和容器；为 null 时不显示。 */
  target: { tabKey: string; id: string; name: string } | null;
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
  return <ConfirmForm key={`${target.tabKey}:${target.id}`} {...props} target={target} onClose={close} />;
}

let rowSeq = 0;
const toRows = (options: string[][]) => options.map((o) => ({ key: ++rowSeq, text: joinWords(o) }));

/** 镜像的可用版本；error 是查询镜像仓库失败的原因，服务器已有的版本照常列出。 */
type TagList = { local: string[]; remote: string[]; error?: unknown };

/** 查到的版本按连接和镜像路径缓存一段时间，重新打开弹窗时不用再等。 */
const TAGS_TTL = 5 * 60 * 1000;
const tagsCache = new Map<string, { at: number; data: TagList }>();
/** 修改镜像路径后停顿这么久再查询。 */
const TAGS_DEBOUNCE = 500;

function ConfirmForm({ target, connId, connName, production, sudo, onEnd, onClose }: Props & { target: NonNullable<Props["target"]> }) {
  const { t, tm } = useI18n();
  const toast = useToast();
  const [plan, setPlan] = useState<RecreatePlan | null>(null);
  const [loadError, setLoadError] = useState<string>();
  const [repo, setRepo] = useState("");
  const [tag, setTag] = useState("");
  const [rows, setRows] = useState<{ key: number; text: string }[]>([]);
  const [command, setCommand] = useState("");
  const [networks, setNetworks] = useState<NetworkRow[]>([]);
  const [submitting, setSubmitting] = useState(false);
  const [submitError, setSubmitError] = useState<string>();
  const [tags, setTags] = useState<TagList | "loading" | null>(null);
  // 改过版本号后按输入搜索全部版本，没改过或清空时列出推荐的版本。
  const [tagEdited, setTagEdited] = useState(false);
  const tagsQueried = useRef(false);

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

  useEffect(() => {
    if (!plan || sudo === undefined || repo.includes("@") || !validImageRef(repo)) {
      setTags(null);
      return;
    }
    const key = `${connId}\n${repo}`;
    const hit = tagsCache.get(key);
    if (hit && Date.now() - hit.at < TAGS_TTL) {
      setTags(hit.data);
      tagsQueried.current = true;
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
      tagsQueried.current ? TAGS_DEBOUNCE : 0,
    );
    tagsQueried.current = true;
    return () => {
      stale = true;
      clearTimeout(timer);
    };
  }, [plan, repo]);

  const title = t("recreate.title", { name: target.name });
  if (!plan) {
    return (
      <Dialog open divided width="max-w-2xl" title={title} onClose={onClose} footer={<Button onClick={onClose}>{t("common.close")}</Button>}>
        {sudo === undefined ? (
          <div className="py-6 text-center text-sm text-muted">{t("recreate.notConnected")}</div>
        ) : loadError ? (
          <div className="py-6 text-center text-sm text-red-600 dark:text-red-400">{t("recreate.loadFailed", { error: loadError })}</div>
        ) : (
          <div className="flex items-center justify-center gap-2 py-6 text-sm text-muted">
            <LoaderCircle size={15} className="animate-spin" />
            {t("recreate.loading")}
          </div>
        )}
      </Dialog>
    );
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
  const tagMenu = tagSuggestions(tags, tag, tagEdited, splitImage(plan.image), repo);

  const submit = () => {
    if (!ok || submitting || sudo === undefined) return;
    setSubmitting(true);
    setSubmitError(undefined);
    startRecreate({
      tabKey: target.tabKey,
      connId,
      sudo,
      plan,
      input: { container: plan.id, id: plan.id, imageId: plan.imageId, state: plan.state, image, options, command: commandWords ?? [], networks: nets },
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
        <Field label={t("recreate.image")} error={imageOk ? undefined : t("recreate.imageInvalid")} hint={t("recreate.imageHint")}>
          <div className="grid grid-cols-[minmax(0,1fr)_auto_minmax(0,12rem)] items-center gap-2">
            <Input mono invalid={!imageOk} aria-label={t("recreate.imageRepo")} value={repo} onChange={(e) => setRepo(e.target.value.trim())} />
            <span className="font-mono text-muted">:</span>
            <SuggestInput
              mono
              autoFocus
              invalid={!imageOk}
              aria-label={t("recreate.imageTag")}
              menuLabel={t("recreate.tagsOpen")}
              placeholder="latest"
              value={tag}
              items={tagMenu.items}
              status={tagMenu.status}
              onChange={(v, picked) => {
                setTag(v.trim());
                setTagEdited(!picked);
              }}
            />
          </div>
        </Field>

        <Field label={t("recreate.options")} hint={t("recreate.optionsHint")}>
          <div className="flex flex-col gap-1.5">
            {rows.map((r, i) => (
              <div key={r.key}>
                <div className="flex items-center gap-1.5">
                  <Input mono invalid={!!rowErrors[i]} value={r.text} placeholder="-e KEY=value" onChange={(e) => setRow(r.key, e.target.value)} />
                  <IconButton label={t("recreate.removeOption")} size="sm" tone="danger" onClick={() => setRows((l) => l.filter((x) => x.key !== r.key))}>
                    <Trash2 size={14} />
                  </IconButton>
                </div>
                {rowErrors[i] && <div className="mt-0.5 text-xs text-red-600 dark:text-red-400">{t(ROW_ERROR[rowErrors[i]])}</div>}
              </div>
            ))}
            <Button size="sm" variant="ghost" className="self-start" icon={<Plus size={13} />} onClick={() => setRows((l) => [...l, { key: ++rowSeq, text: "" }])}>
              {t("recreate.addOption")}
            </Button>
          </div>
        </Field>

        <Field
          label={t("recreate.command")}
          hint={t("recreate.commandHint")}
          error={commandWords ? undefined : t("recreate.errQuote")}
        >
          <Input mono invalid={!commandWords} value={command} placeholder={t("recreate.commandPlaceholder")} onChange={(e) => setCommand(e.target.value)} />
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

        <Field
          label={t("recreate.preview")}
          extra={
            <IconButton
              label={t("recreate.copy")}
              size="sm"
              className="size-6"
              onClick={() => writeText(preview).then(() => toast.success(t("recreate.copied")), toast.error)}
            >
              <Copy size={13} />
            </IconButton>
          }
        >
          <pre className="max-h-48 overflow-auto rounded-lg bg-subtle px-2.5 py-2 font-mono text-xs break-all whitespace-pre-wrap text-ink select-text">{preview}</pre>
        </Field>

        <Field label={t("recreate.steps")}>
          <ol className="flex flex-wrap items-center gap-x-1.5 gap-y-1 text-xs text-muted">
            {plannedSteps(plan.state, nets.length).map((s, i) => (
              <li key={s} className="flex items-center gap-1.5">
                {i > 0 && <span className="text-muted/50">→</span>}
                <span className="text-ink">{stepLabel(s, plan.state)}</span>
              </li>
            ))}
          </ol>
        </Field>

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
function tagSuggestions(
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
  const { t } = useI18n();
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
    if (s === "check" && task.checkAt) return t("recreate.countdown", { n: Math.max(0, Math.ceil((CHECK_MS - (now - task.checkAt)) / 1000)) });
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
        <div className="text-sm">
          {t("recreate.running", { name: task.name })}
          <span className="font-mono text-[13px]">
            {task.from} → {task.to}
          </span>
        </div>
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
                    {stepLabel(s, task.state)}
                  </span>
                  {d && <span className="text-xs text-muted tabular-nums">{d}</span>}
                </div>
                {isFailed && failed && (
                  <div className="mb-1 ml-6.5 flex flex-col gap-1 text-xs">
                    {failed.state && <div className="text-red-600 dark:text-red-400">{stateText(failed.state)}</div>}
                    {failed.reason.length > 0 && (
                      <div className="font-mono break-all whitespace-pre-wrap text-red-600 select-text dark:text-red-400">{failed.reason.slice(-2).join("\n")}</div>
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
              <span className="select-text">{result.text}</span>
            </div>
          </Banner>
        ) : (
          <div className="text-xs text-muted">{t("recreate.background")}</div>
        )}
      </div>
    </Dialog>
  );
}
