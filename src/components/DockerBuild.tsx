import { writeText } from "@tauri-apps/plugin-clipboard-manager";
import { Copy, LoaderCircle } from "lucide-react";
import { useEffect, useState, type KeyboardEvent } from "react";
import { errorMessage } from "../lib/api";
import { buildCommand, defaultImageName, parseBuildArgs, validImage, validTag, type BuildArg } from "../lib/dockerfile";
import { useI18n } from "../lib/i18n";
import { isEnter } from "../lib/reconnectKey";
import { useToast } from "../lib/store";
import type { FileEntry, FilePreview } from "../lib/types";
import { Button, Dialog, Field, IconButton, Input } from "./ui";

const parentOf = (p: string) => {
  const i = p.replace(/\/+$/, "").lastIndexOf("/");
  return i <= 0 ? "/" : p.slice(0, i);
};

interface Props {
  /** 要构建的 Dockerfile；为 null 时不显示。 */
  entry: FileEntry | null;
  /** 连接名，生产环境的提示里用。 */
  name: string;
  production: boolean;
  /** 服务器上要通过 sudo 使用 Docker。 */
  sudo: boolean;
  read: (path: string) => Promise<FilePreview>;
  /** 在终端里执行命令；终端没有连接时返回 false。 */
  onRun: (command: string) => boolean;
  onClose: () => void;
}

/** SFTP 右键 Dockerfile 的“Docker 构建”：填好镜像名、版本和构建参数，确认后在终端执行 docker build。 */
export default function DockerBuild(props: Props) {
  if (!props.entry) return null;
  return <BuildForm key={props.entry.path} {...props} entry={props.entry} />;
}

function BuildForm({ entry, name, production, sudo, read, onRun, onClose }: Props & { entry: FileEntry }) {
  const { t } = useI18n();
  const toast = useToast();
  const dir = parentOf(entry.path);
  const [image, setImage] = useState(() => defaultImageName(dir));
  const [tag, setTag] = useState("latest");
  const [context, setContext] = useState(dir);
  const [extra, setExtra] = useState("");
  /** 读取 Dockerfile 前为 null。 */
  const [args, setArgs] = useState<BuildArg[] | null>(null);
  const [values, setValues] = useState<Record<string, string>>({});
  const [readError, setReadError] = useState<string>();
  const [runError, setRunError] = useState(false);

  useEffect(() => {
    let stale = false;
    read(entry.path).then(
      (p) => {
        if (stale) return;
        const list = parseBuildArgs(p.text);
        setArgs(list);
        setValues(Object.fromEntries(list.map((a) => [a.name, a.value ?? ""])));
      },
      (e) => {
        if (stale) return;
        setArgs([]);
        setReadError(errorMessage(e));
      },
    );
    return () => {
      stale = true;
    };
  }, []);

  const imageOk = validImage(image);
  const tagOk = validTag(tag);
  const contextOk = !!context.trim();
  const ok = imageOk && tagOk && contextOk && args !== null;
  const command = buildCommand({
    sudo,
    dockerfile: entry.path,
    context: context.trim(),
    image,
    tag,
    args: (args ?? []).flatMap((a) => {
      const value = values[a.name] ?? "";
      return value === (a.value ?? "") ? [] : [{ name: a.name, value }];
    }),
    extra,
  });

  const submit = () => {
    if (!ok) return;
    if (onRun(command)) onClose();
    else setRunError(true);
  };
  const onKey = (e: KeyboardEvent) => {
    if (isEnter(e) && e.target instanceof HTMLInputElement) {
      e.preventDefault();
      submit();
    }
  };

  return (
    <Dialog
      open
      divided
      width="max-w-xl"
      title={t("sftp.dockerBuildTitle")}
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
        <div className="grid grid-cols-[minmax(0,1fr)_10rem] items-start gap-3">
          <Field label={t("sftp.dockerBuildImage")} error={imageOk ? undefined : t("sftp.dockerBuildImageInvalid")}>
            <Input mono autoFocus invalid={!imageOk} value={image} onChange={(e) => setImage(e.target.value.trim())} />
          </Field>
          <Field label={t("sftp.dockerBuildTag")} error={tagOk ? undefined : t("sftp.dockerBuildTagInvalid")}>
            <Input mono invalid={!tagOk} value={tag} onChange={(e) => setTag(e.target.value.trim())} />
          </Field>
        </div>
        <Field label="Dockerfile">
          <Input mono readOnly value={entry.path} title={entry.path} />
        </Field>
        <Field label={t("sftp.dockerBuildContext")} hint={t("sftp.dockerBuildContextHint")}>
          <Input mono invalid={!contextOk} value={context} onChange={(e) => setContext(e.target.value)} />
        </Field>
        <Field
          label={t("sftp.dockerBuildArgs")}
          error={readError && t("sftp.dockerBuildReadFailed", { error: readError })}
          hint={args?.length ? t("sftp.dockerBuildArgsHint") : undefined}
        >
          {args === null ? (
            <div className="flex items-center gap-2 py-1 text-xs text-muted">
              <LoaderCircle size={13} className="animate-spin" />
              {t("sftp.dockerBuildReading")}
            </div>
          ) : args.length ? (
            <div className="grid grid-cols-[minmax(0,11rem)_minmax(0,1fr)] items-center gap-x-3 gap-y-2">
              {args.map((a) => (
                <div key={a.name} className="contents">
                  <span className="truncate font-mono text-[13px]" title={a.name}>
                    {a.name}
                  </span>
                  <Input
                    mono
                    value={values[a.name] ?? ""}
                    placeholder={a.value === undefined ? t("sftp.dockerBuildArgEmpty") : undefined}
                    onChange={(e) => setValues((v) => ({ ...v, [a.name]: e.target.value }))}
                  />
                </div>
              ))}
            </div>
          ) : (
            !readError && <div className="py-1 text-xs text-muted">{t("sftp.dockerBuildNoArgs")}</div>
          )}
        </Field>
        <Field label={t("sftp.dockerBuildExtra")} hint={t("sftp.dockerBuildExtraHint")}>
          <Input mono value={extra} placeholder="--no-cache --platform linux/amd64" onChange={(e) => setExtra(e.target.value)} />
        </Field>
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
