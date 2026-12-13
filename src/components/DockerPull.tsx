import { Check, LoaderCircle, TriangleAlert, X } from "lucide-react";
import { useEffect, useState } from "react";
import { errorMessage } from "../lib/api";
import { cancelPull, pullPercent, removePull, startPull, usePulls, type PullTask } from "../lib/dockerPull";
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

/** 镜像页的“拉取镜像”：输入镜像路径和版本号，确认后在后台拉取，进度显示在镜像列表上方。 */
export function PullDialog({ open, tabKey, connId, sudo, onClose }: { open: boolean; tabKey: string; connId: string; sudo: boolean; onClose: () => void }) {
  if (!open) return null;
  return <PullForm tabKey={tabKey} connId={connId} sudo={sudo} onClose={onClose} />;
}

function PullForm({ tabKey, connId, sudo, onClose }: { tabKey: string; connId: string; sudo: boolean; onClose: () => void }) {
  const { t } = useI18n();
  const toast = useToast();
  const [repo, setRepo] = useState("");
  const [tag, setTag] = useState("");
  // 改过版本号后按输入搜索全部版本，没改过或清空时列出推荐的版本。
  const [edited, setEdited] = useState(false);
  const [submitting, setSubmitting] = useState(false);
  const [submitError, setSubmitError] = useState<string>();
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

  const onEnd = (task: PullTask) => {
    const end = task.end;
    if (end?.type === "done") toast.success(t(task.upToDate ? "pull.toastUpToDate" : "pull.toastDone", { image: task.image }));
    else if (end?.type === "failed" || end?.type === "disconnected") toast.error(t("pull.toastFailed", { image: task.image, reason: failReason(task) }));
  };

  const submit = () => {
    if (!ok || submitting) return;
    setSubmitting(true);
    setSubmitError(undefined);
    startPull({ tabKey, connId, sudo, image, onEnd }).then(onClose, (e) => {
      setSubmitError(errorMessage(e));
      setSubmitting(false);
    });
  };

  return (
    <Dialog
      open
      divided
      width="max-w-xl"
      title={t("pull.title")}
      onClose={onClose}
      footer={
        <>
          <Button onClick={onClose}>{t("common.cancel")}</Button>
          <Button
            variant="primary"
            disabled={!ok || submitting}
            icon={submitting ? <LoaderCircle size={14} className="animate-spin" /> : undefined}
            onClick={submit}
          >
            {t("pull.confirm")}
          </Button>
        </>
      }
    >
      <form
        className="flex flex-col gap-4"
        onSubmit={(e) => {
          e.preventDefault();
          submit();
        }}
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
        {submitError && (
          <div className="rounded-lg border border-red-500/30 bg-red-500/8 px-3 py-2 text-xs text-red-700 dark:text-red-400">{submitError}</div>
        )}
      </form>
    </Dialog>
  );
}

/** 失败原因：docker 报错的最后一行，或连接断开的原因。 */
function failReason(task: PullTask) {
  const end = task.end;
  if (end?.type === "disconnected") return tm(end.error);
  if (end?.type === "failed") return end.reason.at(-1) ?? t("pull.failed");
  return "";
}

function PullRow({ task }: { task: PullTask }) {
  const { t } = useI18n();
  const percent = pullPercent(task);
  const failed = task.end?.type === "failed" || task.end?.type === "disconnected";
  const p = task.progress;
  const detail = failed
    ? t("pull.failed")
    : task.cancelling
      ? t("pull.cancelling")
      : task.upToDate
        ? t("recreate.upToDate")
        : p && p.total > 0
          ? t("recreate.layers", { done: p.done, total: p.total })
          : t("pull.pulling");
  const reason = task.end?.type === "failed" ? task.end.reason.slice(-2).join("\n") : task.end?.type === "disconnected" ? tm(task.end.error) : "";
  return (
    <div className="flex flex-col gap-1 px-4 py-2">
      <div className="flex items-center gap-3 text-xs">
        <span className="flex w-4 shrink-0 justify-center">
          {failed ? (
            <TriangleAlert size={14} className="text-red-500" />
          ) : task.end ? (
            <Check size={14} className="text-emerald-500" />
          ) : (
            <LoaderCircle size={14} className="animate-spin text-accent" />
          )}
        </span>
        <span className="min-w-0 flex-1 truncate font-mono text-[12px]" title={task.image}>
          {task.image}
        </span>
        <div className="relative h-1.5 w-40 shrink-0 overflow-hidden rounded-full bg-subtle">
          {percent === null && !failed ? (
            <div className="absolute inset-y-0 w-2/5 animate-indeterminate rounded-full bg-accent" />
          ) : (
            <div
              className={cx("h-full rounded-full transition-[width] duration-300", failed ? "bg-red-500" : "bg-accent")}
              style={{ width: `${failed ? 100 : (percent ?? 0)}%` }}
            />
          )}
        </div>
        <span className={cx("w-24 shrink-0 truncate tabular-nums", failed ? "text-red-600 dark:text-red-400" : "text-muted")}>{detail}</span>
        {task.end ? (
          <IconButton label={t("common.close")} size="xs" onClick={() => removePull(task.tabKey, task.image)}>
            <X size={14} />
          </IconButton>
        ) : (
          <IconButton label={t("pull.cancel")} size="xs" tone="danger" disabled={task.cancelling || !task.id} onClick={() => cancelPull(task)}>
            <X size={14} />
          </IconButton>
        )}
      </div>
      {reason && <div className="ml-7 font-mono text-[11px] break-all whitespace-pre-wrap text-red-600 select-text dark:text-red-400">{reason}</div>}
    </div>
  );
}

/** 这个标签正在拉取和拉取失败的镜像，显示在镜像列表上方。 */
export function PullList({ tabKey }: { tabKey: string }) {
  const tasks = usePulls().tasks.filter((x) => x.tabKey === tabKey);
  if (!tasks.length) return null;
  return (
    <div className="max-h-48 shrink-0 divide-y divide-line/60 overflow-y-auto border-b border-line bg-subtle/30">
      {tasks.map((x) => (
        <PullRow key={x.image} task={x} />
      ))}
    </div>
  );
}
