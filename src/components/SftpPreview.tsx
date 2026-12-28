import { writeText } from "@tauri-apps/plugin-clipboard-manager";
import { Copy, Download, LoaderCircle, RotateCw, Save } from "lucide-react";
import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { ErrorCode, errorCode, errorMessage } from "../lib/api";
import { formatBytes } from "../lib/format";
import { useI18n } from "../lib/i18n";
import { useToast } from "../lib/store";
import { registerDraft } from "../lib/workspace";
import type { FileEntry, FilePreview, FileSaved, SaveRetry } from "../lib/types";
import { Button, Confirm, cx, Dialog, Switch } from "./ui";

const WRAP_KEY = "sftp.previewWrap";
/** 与后端 service/sftp.rs 的 PREVIEW_LIMIT 一致。 */
const PREVIEW_LIMIT = 1024 * 1024;

const TEXT_EXTS = new Set(
  (
    "txt text log out md markdown rst adoc yaml yml json json5 jsonc toml ini cfg conf config cnf properties prop env " +
    "xml xsd xsl html htm css scss sass less csv tsv sql sh bash zsh fish ksh csh ps1 psm1 bat cmd " +
    "py rb pl pm php lua go rs java kt kts scala groovy gradle c h cc cpp cxx hpp hh cs swift dart " +
    "js mjs cjs jsx ts mts cts tsx vue svelte r tf tfvars hcl proto graphql gql " +
    "service socket timer mount target path slice repo list sources diff patch " +
    "pem crt cer csr pub asc gitignore dockerignore editorconfig gitattributes lock vim srt"
  ).split(" "),
);
const TEXT_NAMES = new Set(
  (
    "dockerfile containerfile makefile gnumakefile cmakelists.txt readme license copying changelog authors " +
    "vagrantfile jenkinsfile procfile gemfile rakefile caddyfile hosts hostname fstab crontab passwd group " +
    "sudoers authorized_keys known_hosts config environment profile"
  ).split(" "),
);

/** 按文件名判断是不是常见的文本文件，双击时直接预览；其他文件仍可以从右键菜单预览。 */
export function previewable(name: string) {
  const n = name.toLowerCase();
  if (TEXT_NAMES.has(n) || /\.(log|txt|out)\.\d+$/.test(n)) return true;
  const dot = n.lastIndexOf(".");
  // .bashrc、.env 这类只有前导点的文件
  if (dot === 0) return true;
  return dot > 0 && TEXT_EXTS.has(n.slice(dot + 1));
}

/** 换行符统一成 \n 后的行数，末尾的换行不算一行。 */
function countLines(text: string) {
  if (!text) return 0;
  const n = text.split("\n").length;
  return text.endsWith("\n") ? n - 1 : n;
}

/**
 * 预览 SFTP 上的文本文件，大文件只显示开头部分。editable 时完整读入的 UTF-8 文件可以修改并保存回服务器；
 * 编辑框会把 \r\n 收成 \n，保存时按打开时的换行还原。换行符不统一的文件还原不了，只能看。
 */
export default function SftpPreview({
  entry,
  editable,
  connected,
  connecting,
  connectionError,
  onReconnect,
  read,
  save,
  saveConfirm,
  onSaved,
  onDownload,
  onClose,
}: {
  entry: FileEntry | null;
  /** 打开时设置里的“编辑文本文件”是否开着；窗口打开后不再跟着设置变化。 */
  editable: boolean;
  connected: boolean;
  connecting: boolean;
  connectionError?: string;
  onReconnect: () => void;
  read: (path: string) => Promise<FilePreview>;
  save: (path: string, text: string, size: number, mtime: number | undefined, retry: SaveRetry) => Promise<FileSaved>;
  /** 保存前要用户确认时的说明（生产环境、root 身份），不用确认时为空。 */
  saveConfirm?: string;
  onSaved: () => void;
  onDownload: (e: FileEntry) => void;
  onClose: () => void;
}) {
  const { t } = useI18n();
  const toast = useToast();
  const [data, setData] = useState<FilePreview | null>(null);
  /** 编辑框里的内容，换行已统一成 \n。 */
  const [draft, setDraft] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const [saving, setSaving] = useState(false);
  const savingRef = useRef(false);
  /** 有未保存的修改时，关闭或刷新前先问要不要放弃。 */
  const [discarding, setDiscarding] = useState<"close" | "reload" | null>(null);
  const [confirmSave, setConfirmSave] = useState(false);
  const [closingWindow, setClosingWindow] = useState(false);
  const closeAnswer = useRef<((ok: boolean) => void) | null>(null);
  const answer = (ok: boolean) => {
    closeAnswer.current?.(ok);
    closeAnswer.current = null;
    setClosingWindow(false);
  };
  const [wrap, setWrap] = useState(() => localStorage.getItem(WRAP_KEY) === "1");
  const seq = useRef(0);
  /** 打开或上次保存成功之后，保存中断过的内容。 */
  const tried = useRef<string[]>([]);
  const textEl = useRef<HTMLPreElement>(null);
  const gutterEl = useRef<HTMLPreElement>(null);

  const load = (path: string) => {
    const my = ++seq.current;
    setLoading(true);
    setError(null);
    read(path)
      .then((d) => {
        if (my !== seq.current) return;
        tried.current = [];
        setData(d);
        setDraft(d.text.replace(/\r\n/g, "\n"));
      })
      .catch((e) => {
        if (my !== seq.current) return;
        setData(null);
        setError(errorMessage(e));
      })
      .finally(() => my === seq.current && setLoading(false));
  };

  useEffect(() => {
    setData(null);
    setDiscarding(null);
    setConfirmSave(false);
    if (entry) load(entry.path);
    else seq.current++;
  }, [entry?.path]);

  const crlf = useMemo(() => !!data?.text.includes("\r\n"), [data]);
  const base = useMemo(() => data?.text.replace(/\r\n/g, "\n") ?? "", [data]);
  const mixedEol = useMemo(() => base.includes("\r") || (crlf && base.replace(/\n/g, "\r\n") !== data?.text), [base, crlf, data]);
  const canEdit = editable && !!data && !data.truncated && !data.lossy && !mixedEol;
  const dirty = canEdit && draft !== base;
  const shown = canEdit ? draft : (data?.text ?? "");

  useLayoutEffect(() => {
    if (!entry || !dirty) return;
    return registerDraft(async () => {
      if (savingRef.current) return false;
      setDiscarding(null);
      setConfirmSave(false);
      return new Promise<boolean>((resolve) => {
        closeAnswer.current = resolve;
        setClosingWindow(true);
      });
    });
  }, [entry?.path, dirty, draft]);
  useLayoutEffect(() => () => { closeAnswer.current?.(false); }, []);

  const lines = useMemo(() => countLines(shown), [shown]);
  const gutter = useMemo(() => Array.from({ length: lines }, (_, i) => i + 1).join("\n"), [lines]);

  const toggleWrap = (v: boolean) => {
    setWrap(v);
    localStorage.setItem(WRAP_KEY, v ? "1" : "0");
  };

  const copy = () => data && writeText(shown).then(() => toast.success(t("sftp.contentCopied")), toast.error);

  const requestClose = () => (dirty ? setDiscarding("close") : onClose());
  const requestReload = () => entry && (dirty ? setDiscarding("reload") : load(entry.path));

  const doSave = async () => {
    if (!entry || !data || savingRef.current || !connected) return false;
    const my = seq.current;
    const text = crlf ? draft.replace(/\n/g, "\r\n") : draft;
    const bom = data.bom ? "\uFEFF" : "";
    const retry = { base: bom + data.text, tried: tried.current };
    savingRef.current = true;
    setSaving(true);
    try {
      const r = await save(entry.path, bom + text, data.size, data.mtime, retry);
      // 等结果时可能已经关闭窗口或打开了别的文件。
      if (my === seq.current) {
        tried.current = [];
        setData({ ...data, text, size: r.size, mtime: r.mtime });
      }
      toast.success(t("sftp.saved"));
      onSaved();
      return my === seq.current;
    } catch (e) {
      if (my === seq.current && errorCode(e) === ErrorCode.sftpSaveInterrupted) tried.current = [...tried.current, bom + text];
      toast.error(e);
      return false;
    } finally {
      savingRef.current = false;
      setSaving(false);
    }
  };
  const requestSave = () => {
    if (!dirty || saving || !connected) return;
    if (saveConfirm) setConfirmSave(true);
    else doSave();
  };

  return (
    <Dialog
      open={!!entry}
      onClose={requestClose}
      width="max-w-5xl"
      title={
        <span className="break-all" title={entry?.path}>
          {entry?.name}
          {dirty && <span className="ml-2 text-xs font-normal text-amber-600 dark:text-amber-400">{t("sftp.modified")}</span>}
        </span>
      }
      footer={
        <>
          <div className="mr-auto flex min-w-0 items-center gap-3 text-xs text-muted">
            <label className="flex shrink-0 items-center gap-2">
              <Switch checked={wrap} onChange={toggleWrap} label={t("sftp.previewWrap")} />
              {t("sftp.previewWrap")}
            </label>
            {data && (
              <span className="truncate tabular-nums">
                {formatBytes(data.size)} · {t("sftp.previewLines", { count: lines })}
                {data.truncated && (
                  <span className="text-amber-600 dark:text-amber-400">
                    {" · "}
                    {t(editable ? "sftp.previewTruncatedReadOnly" : "sftp.previewTruncated", { size: formatBytes(PREVIEW_LIMIT) })}
                  </span>
                )}
                {editable && !data.truncated && (data.lossy || mixedEol) && (
                  <span className="text-amber-600 dark:text-amber-400">
                    {" · "}
                    {t(data.lossy ? "sftp.previewNotUtf8ReadOnly" : "sftp.previewMixedEolReadOnly")}
                  </span>
                )}
              </span>
            )}
          </div>
          {connected ? (
            <Button icon={<RotateCw size={14} className={cx(loading && "animate-spin")} />} disabled={loading || saving} onClick={requestReload}>
              {t("sftp.refresh")}
            </Button>
          ) : (
            <Button variant="primary" icon={<RotateCw size={14} className={cx(connecting && "animate-spin")} />} disabled={connecting || saving} onClick={onReconnect}>
              {t("terminal.reconnect")}
            </Button>
          )}
          <Button icon={<Copy size={14} />} disabled={!data} onClick={copy}>
            {t("sftp.copyContent")}
          </Button>
          <Button icon={<Download size={14} />} disabled={!connected} onClick={() => entry && onDownload(entry)}>
            {t("sftp.download")}
          </Button>
          {canEdit && (
            <Button
              variant="primary"
              icon={saving ? <LoaderCircle size={14} className="animate-spin" /> : <Save size={14} />}
              disabled={!connected || !dirty || saving}
              onClick={requestSave}
            >
              {t("sftp.save")}
            </Button>
          )}
        </>
      }
    >
      {!connected && connectionError && (
        <div role="alert" className="mb-2 break-words text-xs text-red-600 dark:text-red-400">{connectionError}</div>
      )}
      {canEdit ? (
        <div className="flex h-[65vh] overflow-hidden rounded-lg border border-line bg-subtle/40 font-mono text-xs leading-5">
          {!wrap && lines > 0 && (
            <pre ref={gutterEl} className="shrink-0 overflow-hidden border-r border-line bg-subtle px-2 pt-2 pb-8 text-right text-muted select-none">
              {gutter}
            </pre>
          )}
          <textarea
            autoFocus
            readOnly={saving}
            spellCheck={false}
            autoCorrect="off"
            autoCapitalize="off"
            wrap={wrap ? "soft" : "off"}
            value={draft}
            onChange={(e) => setDraft(e.target.value)}
            onScroll={(e) => {
              if (gutterEl.current) gutterEl.current.scrollTop = e.currentTarget.scrollTop;
            }}
            onKeyDown={(e) => {
              if ((e.ctrlKey || e.metaKey) && !e.shiftKey && !e.altKey && e.key.toLowerCase() === "s") {
                e.preventDefault();
                requestSave();
              }
            }}
            className={cx(
              "min-w-0 flex-1 resize-none bg-transparent px-3 py-2 text-ink outline-none",
              wrap ? "break-all whitespace-pre-wrap" : "whitespace-pre",
            )}
          />
        </div>
      ) : (
      <div
        tabIndex={0}
        onKeyDown={(e) => {
          if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "a" && textEl.current) {
            e.preventDefault();
            getSelection()?.selectAllChildren(textEl.current);
          }
        }}
        className="h-[65vh] overflow-auto rounded-lg border border-line bg-subtle/40 font-mono text-xs leading-5 outline-none"
      >
        {data ? (
          <div className={cx("flex min-h-full", wrap ? "w-full" : "w-max min-w-full")}>
            {!wrap && lines > 0 && (
              <pre className="sticky left-0 shrink-0 border-r border-line bg-subtle px-2 py-2 text-right text-muted select-none">{gutter}</pre>
            )}
            <pre ref={textEl} className={cx("min-w-0 flex-1 px-3 py-2", wrap ? "break-all whitespace-pre-wrap" : "whitespace-pre")}>
              {data.text || <span className="font-sans text-muted">{t("sftp.previewEmpty")}</span>}
            </pre>
          </div>
        ) : (
          <div className="flex h-full items-center justify-center gap-2 px-6 text-center font-sans text-sm">
            {error ? (
              <span className="text-red-600 dark:text-red-400">{error}</span>
            ) : (
              <>
                <LoaderCircle size={15} className="animate-spin text-muted" />
                <span className="text-muted">{t("sftp.previewLoading")}</span>
              </>
            )}
          </div>
        )}
      </div>
      )}

      <Confirm
        open={discarding !== null}
        title={t("sftp.discardTitle")}
        message={t("sftp.discardMessage")}
        confirmText={t("sftp.discard")}
        danger
        onConfirm={() => {
          if (discarding === "close") onClose();
          else if (entry) load(entry.path);
        }}
        onClose={() => setDiscarding(null)}
      />

      <Confirm
        open={confirmSave}
        title={t("sftp.saveConfirmTitle")}
        message={saveConfirm ?? ""}
        confirmText={t("sftp.save")}
        danger
        onConfirm={doSave}
        onClose={() => setConfirmSave(false)}
      />
      <Dialog
        open={closingWindow}
        title={t("sftp.closeWindowTitle")}
        onClose={saving ? undefined : () => answer(false)}
        footer={
          <>
            <Button autoFocus disabled={saving} onClick={() => answer(false)}>{t("common.cancel")}</Button>
            <Button variant="danger" disabled={saving} onClick={() => answer(true)}>{t("sftp.discard")}</Button>
            <Button variant="primary" disabled={saving || !connected} onClick={async () => answer(await doSave())}>
              {t("sftp.save")}
            </Button>
          </>
        }
      >
        <p className="break-all">{entry?.path}</p>
        {saveConfirm && <p className="mt-2 text-amber-600 dark:text-amber-400">{saveConfirm}</p>}
        {!connected && <p className="mt-2">{t("sftp.closeWindowOffline")}</p>}
      </Dialog>
    </Dialog>
  );
}
