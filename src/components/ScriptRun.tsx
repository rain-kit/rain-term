import { writeText } from "@tauri-apps/plugin-clipboard-manager";
import { Copy, LoaderCircle } from "lucide-react";
import { useEffect, useState, type KeyboardEvent } from "react";
import { errorMessage } from "../lib/api";
import { useI18n } from "../lib/i18n";
import { isEnter } from "../lib/reconnectKey";
import { defaultInterpreter, parseScript, scriptArgs, scriptCommand, type ScriptInfo } from "../lib/script";
import { useToast } from "../lib/store";
import type { FileEntry, FilePreview } from "../lib/types";
import { Button, Dialog, Field, IconButton, Input, SuggestInput, SwitchRow } from "./ui";

const parentOf = (p: string) => {
  const i = p.replace(/\/+$/, "").lastIndexOf("/");
  return i <= 0 ? "/" : p.slice(0, i);
};

interface Props {
  /** 要执行的脚本；为 null 时不显示。 */
  entry: FileEntry | null;
  /** 连接名，生产环境的提示里用。 */
  name: string;
  production: boolean;
  /** SFTP 以 root 身份打开，默认也用 sudo 执行。 */
  sudo: boolean;
  read: (path: string) => Promise<FilePreview>;
  /** 在终端里执行命令；终端没有连接时返回 false。 */
  onRun: (command: string) => boolean;
  onClose: () => void;
}

/** SFTP 右键脚本的“执行脚本”：列出脚本用到的参数让用户填写，确认后在终端执行。 */
export default function ScriptRun(props: Props) {
  if (!props.entry) return null;
  return <RunForm key={props.entry.path} {...props} entry={props.entry} />;
}

function RunForm({ entry, name, production, sudo: rootDefault, read, onRun, onClose }: Props & { entry: FileEntry }) {
  const { t } = useI18n();
  const toast = useToast();
  /** 读取脚本前为 null。 */
  const [info, setInfo] = useState<ScriptInfo | null>(null);
  const [readError, setReadError] = useState<string>();
  const [interpreter, setInterpreter] = useState(() => defaultInterpreter(entry.name));
  const [dir, setDir] = useState(() => parentOf(entry.path));
  const [values, setValues] = useState<string[]>([]);
  const [extra, setExtra] = useState("");
  const [sudo, setSudo] = useState(rootDefault);
  const [runError, setRunError] = useState(false);

  useEffect(() => {
    let stale = false;
    read(entry.path).then(
      (p) => {
        if (stale) return;
        const s = parseScript(p.text, entry.name);
        setInfo(s);
        setInterpreter(defaultInterpreter(entry.name, s.shebang));
        setValues(s.params.map((x) => x.value ?? ""));
      },
      (e) => {
        if (stale) return;
        setInfo({ params: [], options: false, variadic: true });
        setReadError(errorMessage(e));
      },
    );
    return () => {
      stale = true;
    };
  }, []);

  const params = info?.params ?? [];
  const ok = info !== null && !!interpreter.trim();
  const command = scriptCommand({
    path: entry.path,
    dir,
    interpreter,
    sudo,
    args: scriptArgs(params, values),
    extra,
  });

  const setValue = (k: number, v: string) => setValues((list) => list.map((x, i) => (i === k ? v : x)));

  const submit = () => {
    if (!ok) return;
    if (onRun(command)) onClose();
    else setRunError(true);
  };
  const onKey = (e: KeyboardEvent) => {
    if (isEnter(e) && !e.defaultPrevented && e.target instanceof HTMLInputElement) {
      e.preventDefault();
      submit();
    }
  };

  const extraHint = info?.usage ? t("sftp.scriptUsage", { usage: info.usage }) : t("sftp.scriptExtraHint");

  return (
    <Dialog
      open
      divided
      width="max-w-xl"
      title={t("sftp.scriptTitle")}
      onClose={onClose}
      footer={
        <>
          <Button onClick={onClose}>{t("common.cancel")}</Button>
          <Button variant={production ? "danger" : "primary"} disabled={!ok} onClick={submit}>
            {t("sftp.dockerBuildRun")}
          </Button>
        </>
      }
    >
      <div className="flex flex-col gap-3" onKeyDown={onKey}>
        <Field label={t("sftp.script")}>
          <Input mono readOnly value={entry.path} title={entry.path} />
        </Field>
        <div className="grid grid-cols-[10rem_minmax(0,1fr)] items-start gap-3">
          <Field
            label={t("sftp.scriptInterpreter")}
            hint={
              info &&
              (info.shebang ? t("sftp.scriptInterpreterShebang") : t("sftp.scriptInterpreterDefault", { shell: defaultInterpreter(entry.name) }))
            }
          >
            <Input mono invalid={!interpreter.trim()} value={interpreter} onChange={(e) => setInterpreter(e.target.value)} />
          </Field>
          <Field label={t("sftp.scriptDir")} hint={t("sftp.scriptDirHint")}>
            <Input mono value={dir} onChange={(e) => setDir(e.target.value)} />
          </Field>
        </div>
        <Field
          label={t("sftp.scriptArgs")}
          error={readError && t("sftp.scriptReadFailed", { error: readError })}
          hint={params.length ? t("sftp.scriptArgsHint") : undefined}
        >
          {info === null ? (
            <div className="flex items-center gap-2 py-1 text-xs text-muted">
              <LoaderCircle size={13} className="animate-spin" />
              {t("sftp.scriptReading")}
            </div>
          ) : params.length ? (
            <div className="grid grid-cols-[minmax(0,11rem)_minmax(0,1fr)] items-center gap-x-3 gap-y-2">
              {params.map((p, k) => {
                let placeholder = p.value === undefined ? t("sftp.scriptArgEmpty") : undefined;
                if (p.dynamicDefault) placeholder = t(p.dynamicDefault === "empty" ? "sftp.scriptArgDefaultEmpty" : "sftp.scriptArgDefaultUnset");
                return (
                  <div key={p.index} className="contents">
                    <span className="flex min-w-0 items-baseline gap-1.5 text-[13px]" title={p.name}>
                      <span className="shrink-0 font-mono">${p.index}</span>
                      {p.name && <span className="truncate text-muted">{p.name}</span>}
                    </span>
                    {p.choices.length ? (
                      <SuggestInput
                        mono
                        autoFocus={k === 0}
                        value={values[k] ?? ""}
                        placeholder={placeholder}
                        items={p.choices.map((value) => ({ value }))}
                        menuLabel={t("sftp.scriptChoices")}
                        onChange={(v) => setValue(k, v)}
                      />
                    ) : (
                      <Input
                        mono
                        autoFocus={k === 0}
                        value={values[k] ?? ""}
                        placeholder={placeholder}
                        onChange={(e) => setValue(k, e.target.value)}
                      />
                    )}
                  </div>
                );
              })}
            </div>
          ) : (
            !readError && <div className="py-1 text-xs text-muted">{t(info.options ? "sftp.scriptOptions" : "sftp.scriptNoArgs")}</div>
          )}
        </Field>
        <Field label={t(params.length ? "sftp.scriptExtra" : "sftp.scriptExtraOnly")} hint={extraHint}>
          <Input mono value={extra} onChange={(e) => setExtra(e.target.value)} />
        </Field>
        <SwitchRow title={t("sftp.scriptSudo")} desc={t("sftp.scriptSudoDesc")} checked={sudo} onChange={setSudo} />
        <Field
          label={t("sftp.dockerBuildCommand")}
          extra={
            <IconButton
              label={t("sftp.dockerBuildCopy")}
              size="sm"
              className="size-6"
              onClick={() => writeText(command).then(() => toast.success(t("sftp.dockerBuildCopied")), toast.error)}
            >
              <Copy size={13} />
            </IconButton>
          }
        >
          <pre className="max-h-40 overflow-auto rounded-lg bg-subtle px-2.5 py-2 font-mono text-xs break-all whitespace-pre-wrap text-ink select-text">
            {command}
          </pre>
        </Field>
        {production && <div className="text-xs text-red-600 dark:text-red-400">{t("sftp.dockerBuildProd", { name })}</div>}
        {runError && <div className="text-xs text-red-600 dark:text-red-400">{t("sftp.dockerBuildNotConnected")}</div>}
      </div>
    </Dialog>
  );
}
