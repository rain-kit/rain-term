import { ArrowDownUp, Download, FileUp, FolderOpen, FolderPlus, FolderSync, FolderUp, FolderX, Upload, X } from "lucide-react";
import { formatBytes } from "../lib/format";
import { useI18n } from "../lib/i18n";
import type { I18nMsg, RdpRemoteFiles, RdpTransfer } from "../lib/types";
import { Button, cx, IconButton, Menu, type MenuItem } from "./ui";

export const transferActive = (x: RdpTransfer) => x.state === "waiting" || x.state === "running";

/** 连接时共享文件夹的结果。 */
export interface RdpShare {
  name?: string;
  error?: I18nMsg;
}

/** 远程桌面工具栏上的文件传输按钮：共享文件夹、复制粘贴上传和下载、传输进度。 */
export default function RdpFiles({
  connected,
  clipboard,
  shareDir,
  linkedDir,
  share,
  remote,
  transfers,
  onChooseShare,
  onStopShare,
  onOpenDir,
  onUploadFiles,
  onUploadFolder,
  onDownload,
  onCancel,
  onClear,
}: {
  connected: boolean;
  /** 连接开启了共享剪贴板，复制粘贴传文件要用它。 */
  clipboard: boolean;
  /** 连接设置的共享文件夹。 */
  shareDir: string;
  /** 当前连接建立时用的共享文件夹，和 shareDir 不同时要重新连接才生效。 */
  linkedDir: string;
  share: RdpShare | null;
  remote: RdpRemoteFiles | null;
  transfers: RdpTransfer[];
  onChooseShare: () => void;
  onStopShare: () => void;
  onOpenDir: (dir: string) => void;
  onUploadFiles: () => void;
  onUploadFolder: () => void;
  onDownload: () => void;
  onCancel: (id: number) => void;
  onClear: () => void;
}) {
  const { t, tm } = useI18n();
  const canClip = connected && clipboard;
  const busy = transfers.some(transferActive);

  const items: MenuItem[] = [
    ...(shareDir
      ? [
          { label: t("rdp.files.openShare"), icon: <FolderOpen size={14} />, onClick: () => onOpenDir(shareDir) },
          { label: t("rdp.files.changeShare"), icon: <FolderSync size={14} />, onClick: onChooseShare },
          { label: t("rdp.files.stopShare"), icon: <FolderX size={14} />, onClick: onStopShare },
        ]
      : [{ label: t("rdp.files.share"), icon: <FolderPlus size={14} />, onClick: onChooseShare }]),
    { label: t("rdp.files.uploadFiles"), icon: <FileUp size={14} />, divider: true, disabled: !canClip, onClick: onUploadFiles },
    { label: t("rdp.files.uploadFolder"), icon: <FolderUp size={14} />, disabled: !canClip, onClick: onUploadFolder },
    {
      label: !remote
        ? t("rdp.files.download")
        : remote.items > 1
          ? t("rdp.files.downloadMany", { name: remote.name, count: remote.items, size: formatBytes(remote.bytes) })
          : t("rdp.files.downloadOne", { name: remote.name, size: formatBytes(remote.bytes) }),
      icon: <Download size={14} />,
      disabled: !canClip || !remote,
      onClick: onDownload,
    },
  ];

  let shareInfo: { text: string; error?: boolean } | null = null;
  if (shareDir && shareDir !== linkedDir) shareInfo = { text: t("rdp.files.sharePending") };
  else if (shareDir && share?.error) shareInfo = { text: tm(share.error), error: true };
  else if (shareDir && share?.name) shareInfo = { text: t("rdp.files.shared", { name: share.name }) };

  const footer = (
    <div className="mt-1 w-80 border-t border-line px-2.5 pt-2 pb-1.5 text-xs text-muted">
      {shareDir && (
        <div className="mb-2">
          <div className="truncate font-mono text-[11px] text-ink" title={shareDir}>
            {shareDir}
          </div>
          {shareInfo && <div className={cx("mt-0.5 break-words", shareInfo.error && "text-red-600 dark:text-red-400")}>{shareInfo.text}</div>}
        </div>
      )}
      <div>{clipboard ? t("rdp.files.hint") : t("rdp.files.clipboardOff")}</div>
      {transfers.length > 0 && (
        <>
          <div className="mt-2 flex h-6 items-center">
            <span className="flex-1 font-medium">{t("sftp.transfers")}</span>
            {transfers.some((x) => !transferActive(x)) && (
              <Button size="sm" variant="ghost" className="h-6" onClick={onClear}>
                {t("sftp.clearFinished")}
              </Button>
            )}
          </div>
          <div className="max-h-56 overflow-y-auto">
            {transfers.map((x) => (
              <TransferRow key={x.id} x={x} onCancel={() => onCancel(x.id)} onOpenDir={onOpenDir} />
            ))}
          </div>
        </>
      )}
    </div>
  );

  return (
    <Menu
      items={items}
      footer={footer}
      trigger={(open) => (
        <IconButton label={t("rdp.files.title")} size="sm" className="relative" onClick={open}>
          <ArrowDownUp size={15} />
          {busy && <span className="absolute top-1 right-1 size-1.5 rounded-full bg-accent" />}
        </IconButton>
      )}
    />
  );
}

function TransferRow({ x, onCancel, onOpenDir }: { x: RdpTransfer; onCancel: () => void; onOpenDir: (dir: string) => void }) {
  const { t, tm } = useI18n();
  const pct = x.total > 0 ? Math.min(100, (x.done / x.total) * 100) : x.state === "done" ? 100 : 0;
  const Icon = x.direction === "upload" ? Upload : Download;
  const name = x.items > 1 ? t("rdp.files.items", { name: x.name, count: x.items }) : x.name;
  let info: string;
  switch (x.state) {
    case "waiting":
      info = t("rdp.files.waiting");
      break;
    case "running":
      info = `${pct.toFixed(0)}% · ${formatBytes(x.done)} / ${formatBytes(x.total)}`;
      break;
    case "done":
      info = `${t("sftp.state.done")} · ${formatBytes(x.total)}`;
      break;
    case "failed":
      info = x.error ? tm(x.error) : t("sftp.state.failed");
      break;
    case "cancelled":
      info = t("sftp.state.cancelled");
      break;
  }
  return (
    <div className="flex items-center gap-2 rounded-lg px-1 py-1 hover:bg-subtle" title={x.dir ? `${name} → ${x.dir}` : name}>
      <Icon size={14} className="shrink-0" />
      <div className="min-w-0 flex-1">
        <div className="truncate text-[13px] text-ink">{name}</div>
        <div
          className={cx(
            "truncate tabular-nums",
            x.state === "failed" ? "text-red-600 dark:text-red-400" : x.state === "done" && "text-emerald-600 dark:text-emerald-400",
          )}
          title={info}
        >
          {info}
        </div>
        {x.state === "running" && (
          <div className="mt-1 h-1 overflow-hidden rounded-full bg-subtle">
            <div className="h-full rounded-full bg-accent transition-[width] duration-100" style={{ width: `${pct}%` }} />
          </div>
        )}
      </div>
      {transferActive(x) ? (
        <IconButton label={t("sftp.cancelTask")} size="xs" onClick={onCancel}>
          <X size={13} />
        </IconButton>
      ) : (
        x.state === "done" &&
        x.dir && (
          <IconButton label={t("rdp.files.openDir")} size="xs" onClick={() => onOpenDir(x.dir!)}>
            <FolderOpen size={13} />
          </IconButton>
        )
      )}
    </div>
  );
}
