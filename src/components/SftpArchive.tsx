import { LoaderCircle } from "lucide-react";
import { useEffect, useState, type KeyboardEvent } from "react";
import { COMPRESS_FORMATS, detectArchive, FORMAT_EXT, installCommand, isSingleFile, isWithin, resolvePath } from "../lib/archive";
import { errorMessage } from "../lib/api";
import { useI18n } from "../lib/i18n";
import { isEnter } from "../lib/reconnectKey";
import { useToast } from "../lib/store";
import type { ArchiveFormat, ArchiveTools, FileEntry } from "../lib/types";
import type { MessageKey } from "../locales/zh-CN";
import { Button, Dialog, Field, Input, Select } from "./ui";

const FORMAT_KEY = "sftp.archiveFormat";
const FORMAT_HINT: Partial<Record<ArchiveFormat, MessageKey>> = {
  tarGz: "sftp.format.tarGz",
  zip: "sftp.format.zip",
  tarXz: "sftp.format.tarXz",
  tarZst: "sftp.format.tarZst",
  tarBz2: "sftp.format.tarBz2",
  tar: "sftp.format.tar",
};

const isDir = (e: FileEntry) => e.kind === "dir" || !!e.linkDir;
const baseName = (p: string) => p.replace(/\/+$/, "").split("/").pop() ?? "";
const join = (dir: string, name: string) => (dir.endsWith("/") ? dir + name : `${dir}/${name}`);
const validName = (s: string) => !!s && s !== "." && s !== ".." && !s.includes("/");

const NO_TOOLS: ArchiveTools = { compress: [], extract: [], compressMissing: {}, extractMissing: {}, installer: null, root: false };

/** 检查服务器上能用的格式；检查前为 null。 */
function useTools(load: () => Promise<ArchiveTools>) {
  const [tools, setTools] = useState<ArchiveTools | null>(null);
  useEffect(() => {
    let stale = false;
    load().then(
      (t) => !stale && setTools(t),
      () => !stale && setTools(NO_TOOLS),
    );
    return () => {
      stale = true;
    };
  }, []);
  return tools;
}

/** 回车提交；只响应输入框里的回车，下拉框里的回车留给它自己。 */
const enterSubmit = (submit: () => void) => (e: KeyboardEvent) => {
  if (isEnter(e) && e.target instanceof HTMLInputElement) {
    e.preventDefault();
    submit();
  }
};

function Checking() {
  const { t } = useI18n();
  return (
    <div className="flex items-center gap-2 py-1 text-xs text-muted">
      <LoaderCircle size={13} className="animate-spin" />
      {t("sftp.archiveChecking")}
    </div>
  );
}

interface InstallProps {
  /** 连接名，生产环境的提示里用。 */
  name: string;
  production: boolean;
  /** 在终端里执行命令；终端没有连接时返回 false。 */
  onRunCommand: (command: string) => boolean;
}

/** 服务器上缺少命令时的提示：有包管理器时给出安装命令，可以在终端里执行。 */
function InstallHint({ commands, tools, name, production, onRunCommand, onStarted }: InstallProps & { commands: string[]; tools: ArchiveTools; onStarted: () => void }) {
  const { t } = useI18n();
  const toast = useToast();
  const [failed, setFailed] = useState(false);
  const list = commands.join(" ");
  const command = tools.installer ? installCommand(tools.installer, tools.root, commands) : null;
  const install = () => {
    if (!command) return;
    if (!onRunCommand(command)) return setFailed(true);
    toast.success(t("sftp.archiveInstalling", { commands: list }));
    onStarted();
  };
  return (
    <div className="rounded-lg border border-amber-500/30 bg-amber-500/8 px-3 py-2.5 text-xs">
      <div className="text-amber-700 dark:text-amber-400">{t("sftp.archiveMissing", { commands: list })}</div>
      {command ? (
        <>
          <pre className="mt-2 overflow-auto rounded-md bg-surface px-2 py-1.5 font-mono break-all whitespace-pre-wrap text-ink select-text">{command}</pre>
          <div className="mt-2 flex items-center gap-2">
            <Button size="sm" variant={production ? "danger" : "primary"} onClick={install}>
              {t("sftp.archiveInstall")}
            </Button>
            <span className="text-muted">{t("sftp.archiveInstallHint")}</span>
          </div>
          {production && <div className="mt-1.5 text-red-600 dark:text-red-400">{t("sftp.archiveInstallProd", { name })}</div>}
          {failed && <div className="mt-1.5 text-red-600 dark:text-red-400">{t("sftp.dockerBuildNotConnected")}</div>}
        </>
      ) : (
        <div className="mt-1 text-muted">{t("sftp.archiveNoInstaller", { commands: list })}</div>
      )}
    </div>
  );
}

interface CompressProps extends InstallProps {
  /** 要压缩的文件和文件夹，都在 cwd 下；为 null 时不显示。 */
  entries: FileEntry[] | null;
  cwd: string;
  /** 当前目录里已有的名字，保存到当前目录时用来提前发现重名。 */
  existing: Set<string>;
  tools: () => Promise<ArchiveTools>;
  /** 开始压缩；失败时抛出错误，弹窗显示原因。 */
  onSubmit: (dest: string, name: string, format: ArchiveFormat) => Promise<void>;
  onClose: () => void;
}

/** 右键“压缩”：选格式、文件名和保存到的目录，确认后在服务器上压缩。 */
export function CompressDialog(props: CompressProps) {
  if (!props.entries?.length) return null;
  return <CompressForm {...props} entries={props.entries} />;
}

function CompressForm({ entries, cwd, existing, tools: load, onSubmit, onClose, ...install }: CompressProps & { entries: FileEntry[] }) {
  const { t } = useI18n();
  const tools = useTools(load);
  const [format, setFormat] = useState<ArchiveFormat>(() => {
    const saved = localStorage.getItem(FORMAT_KEY) as ArchiveFormat | null;
    return saved && COMPRESS_FORMATS.includes(saved) ? saved : "tarGz";
  });
  const [name, setName] = useState(() => (entries.length === 1 ? entries[0].name : baseName(cwd) || "archive"));
  const [destInput, setDestInput] = useState(cwd);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string>();

  const available = tools?.compress ?? [];
  const missing = tools?.compressMissing[format];
  // 上次用的格式这台服务器上没有时，默认换成第一个能用的；没装的格式仍然可以选，选了提示安装。
  useEffect(() => {
    if (available.length && !available.includes(format)) setFormat(available[0]);
  }, [tools]);

  const trimmed = name.trim();
  const nameOk = validName(trimmed);
  const file = `${trimmed}.${FORMAT_EXT[format]}`;
  const dest = resolvePath(cwd, destInput);
  const inside = !!dest && entries.some((e) => isDir(e) && isWithin(dest, e.path));
  const exists = nameOk && dest === cwd && existing.has(file);
  const destError = !dest ? t("sftp.archiveDestInvalid") : inside ? t("sftp.archiveDestInside") : undefined;
  const ok = !!tools && available.includes(format) && nameOk && !!dest && !inside && !exists && !busy;

  const submit = () => {
    if (!ok || !dest) return;
    setBusy(true);
    setError(undefined);
    localStorage.setItem(FORMAT_KEY, format);
    onSubmit(dest, trimmed, format).then(onClose, (e) => {
      setBusy(false);
      setError(errorMessage(e));
    });
  };

  return (
    <Dialog
      open
      divided
      width="max-w-lg"
      title={t("sftp.compressTitle")}
      onClose={onClose}
      footer={
        <>
          <Button onClick={onClose}>{t("common.cancel")}</Button>
          <Button variant="primary" disabled={!ok} onClick={submit}>
            {t("sftp.compressRun")}
          </Button>
        </>
      }
    >
      <div className="flex flex-col gap-3" onKeyDown={enterSubmit(submit)}>
        <Field label={t("sftp.compressItems", { count: entries.length })}>
          <div className="max-h-24 overflow-auto rounded-lg bg-subtle px-2.5 py-1.5 font-mono text-xs text-ink">
            {entries.map((e) => (
              <div key={e.path} className="truncate" title={e.path}>
                {isDir(e) ? `${e.name}/` : e.name}
              </div>
            ))}
          </div>
        </Field>
        <Field label={t("sftp.archiveFormat")}>
          {!tools ? (
            <Checking />
          ) : (
            <Select
              value={format}
              onChange={setFormat}
              options={COMPRESS_FORMATS.map((f) => {
                const lack = tools.compressMissing[f];
                return {
                  value: f,
                  label: FORMAT_EXT[f],
                  sub: lack ? t("sftp.archiveNotInstalled", { commands: lack.join(" ") }) : FORMAT_HINT[f] && t(FORMAT_HINT[f]),
                };
              })}
            />
          )}
        </Field>
        {tools && missing && <InstallHint {...install} commands={missing} tools={tools} onStarted={onClose} />}
        <Field
          label={t("sftp.archiveName")}
          error={!nameOk && trimmed ? t("sftp.archiveNameInvalid") : exists ? t("sftp.archiveExists", { name: file }) : undefined}
        >
          <div className="flex items-center gap-2">
            <Input mono autoFocus invalid={(!nameOk && !!trimmed) || exists} value={name} onChange={(e) => setName(e.target.value)} />
            <span className="shrink-0 font-mono text-[13px] text-muted">.{FORMAT_EXT[format]}</span>
          </div>
        </Field>
        <Field label={t("sftp.archiveDest")} hint={t("sftp.archiveDestHint")} error={destError}>
          <Input mono invalid={!!destError} value={destInput} onChange={(e) => setDestInput(e.target.value)} />
        </Field>
        {dest && nameOk && !destError && (
          <div className="text-xs break-all text-muted">{t("sftp.archiveResult", { path: join(dest, file) })}</div>
        )}
        {error && <div className="text-xs text-red-600 dark:text-red-400">{error}</div>}
      </div>
    </Dialog>
  );
}

interface ExtractProps extends InstallProps {
  /** 要解压的压缩包；为 null 时不显示。 */
  entry: FileEntry | null;
  cwd: string;
  tools: () => Promise<ArchiveTools>;
  /** 开始解压；失败时抛出错误，弹窗显示原因。 */
  onSubmit: (dest: string) => Promise<void>;
  onClose: () => void;
}

/** 右键压缩包的“解压”：选解压到的目录，确认后在服务器上解压。 */
export function ExtractDialog(props: ExtractProps) {
  if (!props.entry) return null;
  return <ExtractForm key={props.entry.path} {...props} entry={props.entry} />;
}

function ExtractForm({ entry, cwd, tools: load, onSubmit, onClose, ...install }: ExtractProps & { entry: FileEntry }) {
  const { name, production } = install;
  const { t } = useI18n();
  const tools = useTools(load);
  const archive = detectArchive(entry.name);
  const single = !!archive && isSingleFile(archive.format);
  const folder = archive ? join(cwd, archive.stem) : cwd;
  const [destInput, setDestInput] = useState(single ? cwd : folder);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string>();

  const dest = resolvePath(cwd, destInput);
  const supported = !!archive && !!tools?.extract.includes(archive.format);
  const ok = !!tools && supported && !!dest && !busy;

  const submit = () => {
    if (!ok || !dest) return;
    setBusy(true);
    setError(undefined);
    onSubmit(dest).then(onClose, (e) => {
      setBusy(false);
      setError(errorMessage(e));
    });
  };

  return (
    <Dialog
      open
      divided
      width="max-w-lg"
      title={t("sftp.extractTitle")}
      onClose={onClose}
      footer={
        <>
          <Button onClick={onClose}>{t("common.cancel")}</Button>
          <Button variant={production ? "danger" : "primary"} disabled={!ok} onClick={submit}>
            {t("sftp.extractRun")}
          </Button>
        </>
      }
    >
      <div className="flex flex-col gap-3" onKeyDown={enterSubmit(submit)}>
        <Field label={t("sftp.extractArchive")}>
          <Input mono readOnly value={entry.path} title={entry.path} />
        </Field>
        <Field
          label={t("sftp.extractDest")}
          hint={single && archive ? t("sftp.extractSingleHint", { name: archive.stem }) : t("sftp.extractDestHint")}
          error={dest ? undefined : t("sftp.archiveDestInvalid")}
        >
          <Input mono autoFocus invalid={!dest} value={destInput} onChange={(e) => setDestInput(e.target.value)} />
        </Field>
        {!single && archive && (
          <div className="flex flex-wrap gap-2">
            <Button size="sm" variant={dest === cwd ? "primary" : "secondary"} onClick={() => setDestInput(cwd)}>
              {t("sftp.extractHere")}
            </Button>
            <Button size="sm" variant={dest === folder ? "primary" : "secondary"} onClick={() => setDestInput(folder)} title={folder}>
              {t("sftp.extractToFolder", { name: archive.stem })}
            </Button>
          </div>
        )}
        {!tools && <Checking />}
        {tools && archive && !supported && (
          <InstallHint {...install} commands={tools.extractMissing[archive.format] ?? []} tools={tools} onStarted={onClose} />
        )}
        {production && <div className="text-xs text-red-600 dark:text-red-400">{t("sftp.extractProd", { name })}</div>}
        {error && <div className="text-xs text-red-600 dark:text-red-400">{error}</div>}
      </div>
    </Dialog>
  );
}
