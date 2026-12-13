import { Check, Download, LoaderCircle, TriangleAlert, Upload, X } from "lucide-react";
import { useEffect, useState, type ReactNode } from "react";
import { errorMessage } from "../lib/api";
import {
  authFailed,
  cancelTransfer,
  failed,
  removeTransfer,
  startPull,
  startPush,
  transferPercent,
  useTransfers,
  type TransferTask,
} from "../lib/dockerTransfer";
import { joinImage, splitImage, validImageRef } from "../lib/dockerRecreate";
import { shellQuote } from "../lib/dockerfile";
import { t, tm, useI18n } from "../lib/i18n";
import { useToast } from "../lib/store";
import { Preview, tagSuggestions, useImageTags } from "./DockerRecreate";
import { Button, cx, Dialog, Field, IconButton, Input, SuggestInput } from "./ui";

/** 输入镜像路径时停顿这么久再查询版本列表。 */
const REPO_DEBOUNCE = 500;

function useDebounced(value: string, ms: number) {
  const [v, setV] = useState(value);
  useEffect(() => {
    const timer = setTimeout(() => setV(value), ms);
    return () => clearTimeout(timer);
  }, [value, ms]);
  return v;
}

/** 失败原因：docker 报错的最后一行，或连接断开的原因。 */
function failReason(task: TransferTask) {
  const end = task.end;
  if (end?.type === "disconnected") return tm(end.error);
  if (end?.type === "failed") return end.reason.at(-1) ?? t(task.kind === "pull" ? "pull.failed" : "push.failed");
  return "";
}

/** 结束时的通知；取消的不通知。 */
function useNotify() {
  const toast = useToast();
  return (task: TransferTask) => {
    const image = task.image;
    if (task.end?.type === "done") {
      if (task.kind === "push") toast.success(t("push.toastDone", { image }));
      else toast.success(t(task.upToDate ? "pull.toastUpToDate" : "pull.toastDone", { image }));
    } else if (failed(task)) {
      toast.error(t(task.kind === "push" ? "push.toastFailed" : "pull.toastFailed", { image, reason: failReason(task) }));
    }
  };
}

/** 镜像名里的仓库地址；没有写时是 Docker Hub。 */
function registryOf(image: string) {
  const first = image.split("/")[0];
  return image.includes("/") && (first.includes(".") || first.includes(":") || first === "localhost") ? first : "Docker Hub";
}

function FormDialog({
  title,
  confirm,
  ok,
  submitting,
  error,
  onSubmit,
  onClose,
  children,
}: {
  title: string;
  confirm: string;
  ok: boolean;
  submitting: boolean;
  error?: string;
  onSubmit: () => void;
  onClose: () => void;
  children: ReactNode;
}) {
  const { t } = useI18n();
  return (
    <Dialog
      open
      divided
      width="max-w-xl"
      title={title}
      onClose={onClose}
      footer={
        <>
          <Button onClick={onClose}>{t("common.cancel")}</Button>
          <Button
            variant="primary"
            disabled={!ok || submitting}
            icon={submitting ? <LoaderCircle size={14} className="animate-spin" /> : undefined}
            onClick={onSubmit}
          >
            {confirm}
          </Button>
        </>
      }
    >
      <form
        className="flex flex-col gap-4"
        onSubmit={(e) => {
          e.preventDefault();
          onSubmit();
        }}
      >
        {children}
        {error && <div className="rounded-lg border border-red-500/30 bg-red-500/8 px-3 py-2 text-xs text-red-700 dark:text-red-400">{error}</div>}
      </form>
    </Dialog>
  );
}

/** 开始任务：后端接受后关闭弹窗，拒绝时把原因显示在弹窗里。 */
function useSubmit(onClose: () => void) {
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string>();
  const submit = (start: () => Promise<void>) => {
    if (submitting) return;
    setSubmitting(true);
    setError(undefined);
    start().then(onClose, (e) => {
      setError(errorMessage(e));
      setSubmitting(false);
    });
  };
  return { submitting, error, submit };
}

interface Props {
  tabKey: string;
  connId: string;
  sudo: boolean;
  onClose: () => void;
}

/** 镜像页的“拉取镜像”：输入镜像路径和版本号，确认后在后台拉取，进度显示在镜像列表上方。 */
export function PullDialog({ open, ...props }: Props & { open: boolean }) {
  if (!open) return null;
  return <PullForm {...props} />;
}

function PullForm({ tabKey, connId, sudo, onClose }: Props) {
  const { t } = useI18n();
  const notify = useNotify();
  const { submitting, error, submit } = useSubmit(onClose);
  const [repo, setRepo] = useState("");
  const [tag, setTag] = useState("");
  // 改过版本号后按输入搜索全部版本，没改过或清空时列出推荐的版本。
  const [edited, setEdited] = useState(false);
  const queryRepo = useDebounced(repo, REPO_DEBOUNCE);
  const tags = useImageTags(connId, sudo, queryRepo, queryRepo === repo && !splitImage(repo).tag);

  const image = joinImage(repo, tag);
  const ok = !!repo && validImageRef(image);
  const menu = tagSuggestions(tags, tag, edited, { repo: "", tag: "" }, repo);

  // 粘贴或输入了完整的镜像名时拆成路径和版本号；输入中不拆，仓库地址里的端口号也有冒号。
  const splitRepo = (v: string) => {
    const s = splitImage(v.trim());
    if (tag || !s.tag) return false;
    setRepo(s.repo);
    setTag(s.tag);
    setEdited(false);
    return true;
  };

  return (
    <FormDialog
      title={t("pull.title")}
      confirm={t("pull.confirm")}
      ok={ok}
      submitting={submitting}
      error={error}
      onSubmit={() => ok && submit(() => startPull({ tabKey, connId, sudo, image, onEnd: notify }))}
      onClose={onClose}
    >
      <p className="text-xs leading-relaxed text-muted">{t("pull.notice")}</p>
      <Field label={t("pull.image")} error={repo && !ok ? t("recreate.imageInvalid") : undefined} hint={t("pull.hint")}>
        <div className="grid grid-cols-[minmax(0,1fr)_auto_minmax(0,12rem)] items-center gap-2">
          <Input
            mono
            autoFocus
            invalid={!!repo && !ok}
            aria-label={t("recreate.imageRepo")}
            placeholder="nginx"
            value={repo}
            onChange={(e) => setRepo(e.target.value.trim())}
            onBlur={() => splitRepo(repo)}
            onPaste={(e) => {
              const text = e.clipboardData.getData("text");
              if (!repo && splitRepo(text)) e.preventDefault();
            }}
          />
          <span className="font-mono text-muted">:</span>
          <SuggestInput
            mono
            invalid={!!repo && !ok}
            aria-label={t("recreate.imageTag")}
            menuLabel={t("recreate.tagsOpen")}
            placeholder="latest"
            value={tag}
            items={menu.items}
            status={menu.status}
            onChange={(v, picked) => {
              setTag(v.trim());
              setEdited(!picked);
            }}
          />
        </div>
      </Field>
      {ok && <Preview text={`${sudo ? "sudo " : ""}docker pull ${shellQuote(image)}`} />}
    </FormDialog>
  );
}

/** 镜像页的“推送镜像”：source 是要推送的镜像（名称:版本），目标名称默认相同，可以改成别的仓库地址和版本。 */
export function PushDialog({ source, ...props }: Props & { source: string | null }) {
  if (!source) return null;
  return <PushForm key={source} source={source} {...props} />;
}

function PushForm({ source, tabKey, connId, sudo, onClose }: Props & { source: string }) {
  const { t } = useI18n();
  const notify = useNotify();
  const { submitting, error, submit } = useSubmit(onClose);
  const [repo, setRepo] = useState(() => splitImage(source).repo);
  const [tag, setTag] = useState(() => splitImage(source).tag);

  const target = joinImage(repo, tag);
  const ok = !!repo && validImageRef(target);
  const docker = sudo ? "sudo docker" : "docker";
  const preview = [...(target !== source ? [`${docker} tag ${shellQuote(source)} ${shellQuote(target)}`] : []), `${docker} push ${shellQuote(target)}`].join("\n");

  return (
    <FormDialog
      title={t("push.title")}
      confirm={t("push.confirm")}
      ok={ok}
      submitting={submitting}
      error={error}
      onSubmit={() => ok && submit(() => startPush({ tabKey, connId, sudo, source, target, onEnd: notify }))}
      onClose={onClose}
    >
      <p className="text-xs leading-relaxed text-muted">{t("push.notice")}</p>
      <p className="min-w-0 text-sm break-all">
        <span className="text-muted">{t("push.source")}</span> <span className="font-mono text-[13px] select-text">{source}</span>
      </p>
      <Field label={t("push.target")} error={!ok ? t("recreate.imageInvalid") : undefined} hint={t("push.hint")}>
        <div className="grid grid-cols-[minmax(0,1fr)_auto_minmax(0,12rem)] items-center gap-2">
          <Input mono autoFocus invalid={!ok} aria-label={t("recreate.imageRepo")} value={repo} onChange={(e) => setRepo(e.target.value.trim())} />
          <span className="font-mono text-muted">:</span>
          <Input mono invalid={!ok} aria-label={t("recreate.imageTag")} placeholder="latest" value={tag} onChange={(e) => setTag(e.target.value.trim())} />
        </div>
      </Field>
      {ok && (
        <>
          <div className="text-xs text-muted">
            {t("push.registry", { registry: registryOf(target) })}
            {target !== source && ` · ${t("push.retag")}`}
          </div>
          <Preview text={preview} />
        </>
      )}
    </FormDialog>
  );
}

function TransferRow({ task }: { task: TransferTask }) {
  const { t } = useI18n();
  const percent = transferPercent(task);
  const bad = failed(task);
  const push = task.kind === "push";
  const p = task.progress;
  const detail = bad
    ? t(push ? "push.failed" : "pull.failed")
    : task.cancelling
      ? t("pull.cancelling")
      : task.upToDate
        ? t("recreate.upToDate")
        : p && p.total > 0
          ? t("recreate.layers", { done: p.done, total: p.total })
          : t(push ? "push.pushing" : "pull.pulling");
  const reason = task.end?.type === "failed" ? task.end.reason.slice(-2).join("\n") : task.end?.type === "disconnected" ? tm(task.end.error) : "";
  const name = push && task.source && task.source !== task.image ? `${task.source} → ${task.image}` : task.image;
  return (
    <div className="flex flex-col gap-1 px-4 py-2">
      <div className="flex items-center gap-3 text-xs">
        <span className="flex w-4 shrink-0 justify-center">
          {bad ? (
            <TriangleAlert size={14} className="text-red-500" />
          ) : task.end ? (
            <Check size={14} className="text-emerald-500" />
          ) : (
            <LoaderCircle size={14} className="animate-spin text-accent" />
          )}
        </span>
        <span className="flex shrink-0 items-center gap-1 text-muted">
          {push ? <Upload size={12} /> : <Download size={12} />}
          {t(push ? "push.label" : "pull.label")}
        </span>
        <span className="min-w-0 flex-1 truncate font-mono text-[12px]" title={name}>
          {name}
        </span>
        <div className="relative h-1.5 w-40 shrink-0 overflow-hidden rounded-full bg-subtle">
          {percent === null && !bad ? (
            <div className="absolute inset-y-0 w-2/5 animate-indeterminate rounded-full bg-accent" />
          ) : (
            <div
              className={cx("h-full rounded-full transition-[width] duration-300", bad ? "bg-red-500" : "bg-accent")}
              style={{ width: `${bad ? 100 : (percent ?? 0)}%` }}
            />
          )}
        </div>
        <span className={cx("w-24 shrink-0 truncate tabular-nums", bad ? "text-red-600 dark:text-red-400" : "text-muted")}>{detail}</span>
        {task.end ? (
          <IconButton label={t("common.close")} size="xs" onClick={() => removeTransfer(task)}>
            <X size={14} />
          </IconButton>
        ) : (
          <IconButton label={t(push ? "push.cancel" : "pull.cancel")} size="xs" tone="danger" disabled={task.cancelling || !task.id} onClick={() => cancelTransfer(task)}>
            <X size={14} />
          </IconButton>
        )}
      </div>
      {reason && <div className="ml-7 font-mono text-[11px] break-all whitespace-pre-wrap text-red-600 select-text dark:text-red-400">{reason}</div>}
      {authFailed(task) && <div className="ml-7 text-[11px] text-amber-700 dark:text-amber-400">{t("push.loginHint", { registry: registryOf(task.image) })}</div>}
    </div>
  );
}

/** 这个标签正在进行和失败的拉取、推送，显示在镜像列表上方。 */
export function TransferList({ tabKey }: { tabKey: string }) {
  const tasks = useTransfers().tasks.filter((x) => x.tabKey === tabKey);
  if (!tasks.length) return null;
  return (
    <div className="max-h-48 shrink-0 divide-y divide-line/60 overflow-y-auto border-b border-line bg-subtle/30">
      {tasks.map((x) => (
        <TransferRow key={`${x.kind}:${x.image}`} task={x} />
      ))}
    </div>
  );
}
