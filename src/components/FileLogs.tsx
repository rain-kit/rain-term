import { useCallback } from "react";
import { sftpApi } from "../lib/api";
import { formatBytes } from "../lib/format";
import { useI18n } from "../lib/i18n";
import type { FileLogEvent } from "../lib/types";
import type { MessageKey } from "../locales/zh-CN";
import LogDock, { type OpenLogs } from "./LogDock";

const TAIL_KEY = "sftp.logTail";

const RESET: Record<Extract<FileLogEvent, { type: "reset" }>["reason"], MessageKey> = {
  truncated: "fileLog.truncated",
  replaced: "fileLog.replaced",
  recreated: "fileLog.recreated",
};

/** 终端下方的 SFTP 文件日志：用侧栏 SFTP 面板的会话读取，像 tail -F 一样跟随新增的内容。 */
export default function FileLogs({
  panelId,
  path,
  name,
  active,
  height,
  onResize,
  onCommit,
  onClose,
}: {
  /** 侧栏 SFTP 面板的 ID；断开期间为空。 */
  panelId?: string;
  path: string;
  name: string;
  /** 所在标签是当前标签；不是时隐藏，日志照常接收。 */
  active: boolean;
  height: number;
  onResize: (v: number) => void;
  onCommit: (v: number) => void;
  onClose: () => void;
}) {
  const { t } = useI18n();

  const open = useCallback<OpenLogs>(
    async (tail, emit) => {
      if (!panelId) {
        emit({ type: "failed", error: t("fileLog.disconnected") });
        return () => {};
      }
      const id = await sftpApi.logOpen(panelId, path, tail, (e) => {
        if (e.type === "reset") emit({ type: "note", text: t(RESET[e.reason]) });
        else if (e.type === "skipped") emit({ type: "note", text: t("fileLog.skipped", { size: formatBytes(e.bytes) }) });
        else if (e.type === "missing") emit({ type: "note", text: t("fileLog.missing") });
        else emit(e);
      });
      return () => {
        sftpApi.logClose(id).catch(() => {});
      };
    },
    [panelId, path, t],
  );

  return (
    <LogDock
      title={`${t("logs.title")} · ${name}`}
      tip={path}
      openKey={`${panelId}:${path}`}
      open={open}
      tailKey={TAIL_KEY}
      active={active}
      height={height}
      onResize={onResize}
      onCommit={onCommit}
      onClose={onClose}
    />
  );
}
