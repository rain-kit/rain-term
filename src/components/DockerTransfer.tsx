import { Check, Download, LoaderCircle, TriangleAlert, Upload, X } from "lucide-react";
import { useEffect, useRef, useState, type ReactNode } from "react";
import { dockerApi, errorMessage } from "../lib/api";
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
import { Button, cx, Dialog, Field, IconButton, Input, Segmented, SuggestInput } from "./ui";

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
  if (end?.type === "failed") return end.error ? tm(end.error) : end.reason.at(-1) ?? t(task.kind === "pull" ? "pull.failed" : "push.failed");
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

const DOCKER_HUB = "docker.io";
const HUB_ALIASES = new Set([DOCKER_HUB, "index.docker.io", "registry-1.docker.io"]);

/** 镜像名里的仓库地址，没有写时是 Docker Hub（docker.io）；和后端列出的已登录地址写法一致。 */
function registryHost(image: string) {
  const first = image.split("/")[0];
  const host = image.includes("/") && (first.includes(".") || first.includes(":") || first === "localhost") ? first.toLowerCase() : DOCKER_HUB;
  return HUB_ALIASES.has(host) ? DOCKER_HUB : host;
}

/** 常用的镜像仓库：地址和显示的名称。 */
const KNOWN_REGISTRIES: { host: string; name: string }[] = [
  { host: "ghcr.io", name: "GitHub" },
  { host: DOCKER_HUB, name: "Docker Hub" },
  { host: "quay.io", name: "Quay" },
];

/** 这些仓库的镜像必须放在用户名或组织名下面。 */
const NEEDS_NAMESPACE = new Set(["ghcr.io", DOCKER_HUB, "quay.io"]);

function registryLabel(host: string) {
  const known = KNOWN_REGISTRIES.find((r) => r.host === host);
  if (!known) return host;
  return host === DOCKER_HUB ? known.name : `${known.name} (${host})`;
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

type PushMode = "same" | "other";

/** 镜像名里的路径（去掉仓库地址后）只有一段，如 redis、ghcr.io/app，即没有用户名或组织名。 */
function noNamespace(repo: string) {
  const parts = repo.split("/");
  return parts.length - (registryHost(repo) === DOCKER_HUB && !HUB_ALIASES.has(parts[0]) ? 0 : 1) < 2;
}

/** 服务器上登录过的仓库；读取中为 undefined，读取失败为 null。 */
function useLogins(connId: string, sudo: boolean) {
  const [logins, setLogins] = useState<string[] | null>();
  useEffect(() => {
    let stale = false;
    dockerApi.registryLogins(connId, sudo).then(
      (l) => !stale && setLogins(l),
      () => !stale && setLogins(null),
    );
    return () => {
      stale = true;
    };
  }, [connId, sudo]);
  return logins;
}

/** 目标仓库有没有登录：登录过时说明一下，没有时给出要执行的 docker login。 */
function LoginStatus({ host, logins }: { host: string; logins: string[] | null | undefined }) {
  const { t } = useI18n();
  if (!logins) return null;
  if (logins.includes(host)) {
    return (
      <div className="flex items-center gap-1.5 text-xs text-emerald-700 dark:text-emerald-400">
        <Check size={13} className="shrink-0" />
        {t("push.loggedIn", { registry: registryLabel(host) })}
      </div>
    );
  }
  const command = host === DOCKER_HUB ? "docker login" : `docker login ${host}`;
  return (
    <div className="flex flex-col gap-0.5 rounded-lg border border-amber-500/30 bg-amber-500/8 px-3 py-2 text-xs leading-relaxed text-amber-700 dark:text-amber-400">
      <span>{t("push.notLoggedIn", { registry: registryLabel(host), command })}</span>
      {host === "ghcr.io" && <span>{t("push.ghcrHint")}</span>}
    </div>
  );
}

/**
 * 镜像页的“推送镜像”，分两页：推送到原来的仓库，只改版本号；推送到其他仓库（如从 Docker Hub 拉的镜像推到 GitHub），
 * 名称默认是镜像名，由用户补上仓库地址和命名空间。source 是要推送的镜像（名称:版本）。
 */
export function PushDialog({ source, ...props }: Props & { source: { name: string; id: string } | null }) {
  if (!source) return null;
  return <PushForm key={`${source.name}:${source.id}`} source={source.name} sourceId={source.id} {...props} />;
}

function PushForm({ source, sourceId, tabKey, connId, sudo, onClose }: Props & { source: string; sourceId: string }) {
  const { t } = useI18n();
  const notify = useNotify();
  const { submitting, error, submit } = useSubmit(onClose);
  const logins = useLogins(connId, sudo);
  const src = splitImage(source);
  const sourceHost = registryHost(src.repo);
  const [mode, setMode] = useState<PushMode>("same");
  const [tag, setTag] = useState(src.tag);
  const defaultName = src.repo.split("/").at(-1) ?? "";
  const [repo, setRepo] = useState(defaultName);
  const caretPlaced = useRef(false);

  const target = joinImage(mode === "same" ? src.repo : repo, tag);
  const host = registryHost(target);
  const missingNamespace = mode === "other" && NEEDS_NAMESPACE.has(host) && noNamespace(repo);
  const valid = validImageRef(target);
  const ok = valid && !missingNamespace;
  const docker = sudo ? "sudo docker" : "docker";
  const preview = [...(target !== source ? [`${docker} tag ${shellQuote(sourceId)} ${shellQuote(target)}`] : []), `${docker} push ${shellQuote(target)}`].join("\n");

  // 默认的镜像名还没改时只显示说明，改过之后再提示缺少命名空间。
  const fieldError = !valid ? t("recreate.imageInvalid") : missingNamespace && repo !== defaultName ? t("push.needNamespace", { registry: registryLabel(host) }) : undefined;

  return (
    <FormDialog
      title={t("push.title")}
      confirm={t("push.confirm")}
      ok={ok}
      submitting={submitting}
      error={error}
      onSubmit={() => ok && submit(() => startPush({ tabKey, connId, sudo, source, sourceId, target, onEnd: notify }))}
      onClose={onClose}
    >
      <p className="text-xs leading-relaxed text-muted">{t("push.notice")}</p>
      <p className="min-w-0 text-sm break-all">
        <span className="text-muted">{t("push.source")}</span> <span className="font-mono text-[13px] select-text">{source}</span>
        <span className="ml-2 font-mono text-xs text-muted select-text" title={sourceId}>{sourceId.replace(/^sha256:/, "").slice(0, 12)}</span>
      </p>
      <Segmented<PushMode>
        className="self-start"
        value={mode}
        onChange={setMode}
        options={[
          { value: "same", label: t("push.modeSame", { registry: registryLabel(sourceHost) }) },
          { value: "other", label: t("push.modeOther") },
        ]}
      />

      <Field label={t("push.target")} error={fieldError} hint={t(mode === "same" ? "push.sameHint" : "push.otherHint")}>
        <div className="grid grid-cols-[minmax(0,1fr)_auto_minmax(0,12rem)] items-center gap-2">
          {mode === "same" ? (
            <Input mono disabled aria-label={t("recreate.imageRepo")} value={src.repo} />
          ) : (
            <Input
              mono
              autoFocus
              invalid={!!fieldError}
              aria-label={t("recreate.imageRepo")}
              value={repo}
              onChange={(e) => setRepo(e.target.value.trim().toLowerCase())}
              onFocus={(e) => {
                // 第一次进入时光标放在最前面，方便直接补上仓库地址和命名空间。
                if (caretPlaced.current) return;
                caretPlaced.current = true;
                e.currentTarget.setSelectionRange(0, 0);
              }}
            />
          )}
          <span className="font-mono text-muted">:</span>
          <Input mono invalid={!valid} aria-label={t("recreate.imageTag")} placeholder="latest" value={tag} onChange={(e) => setTag(e.target.value.trim())} />
        </div>
      </Field>

      {valid && (
        <>
          <div className="text-xs text-muted">
            {t("push.registry", { registry: registryLabel(host) })}
            {target !== source && ` · ${t("push.retag")}`}
          </div>
          <LoginStatus host={host} logins={logins} />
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
  const reason = task.end?.type === "failed" && !task.end.error ? task.end.reason.slice(-2).join("\n") : failReason(task);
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
          <IconButton label={t(push ? "push.cancel" : "pull.cancel")} size="xs" tone="danger" disabled={task.cancelling || !!task.cancelRefused || !task.id} onClick={() => cancelTransfer(task)}>
            <X size={14} />
          </IconButton>
        )}
      </div>
      {reason && <div className="ml-7 font-mono text-[11px] break-all whitespace-pre-wrap text-red-600 select-text dark:text-red-400">{reason}</div>}
      {task.cancelRefused && !task.end && <div className="ml-7 text-[11px] text-amber-700 dark:text-amber-400">{tm(task.cancelRefused)}</div>}
      {authFailed(task) && <div className="ml-7 text-[11px] text-amber-700 dark:text-amber-400">{t("push.loginHint", { registry: registryLabel(registryHost(task.image)) })}</div>}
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
