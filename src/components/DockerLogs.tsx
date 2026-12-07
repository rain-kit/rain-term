import { Clock } from "lucide-react";
import { useCallback, useState } from "react";
import { dockerApi } from "../lib/api";
import { formatLogTime } from "../lib/format";
import { useI18n } from "../lib/i18n";
import LogDock, { type OpenLogs, type ParseTime } from "./LogDock";
import { cx, IconButton } from "./ui";

const TIME_KEY = "docker.timestamps";
const TAIL_KEY = "docker.tail";

/** docker logs -t 加在每行开头的时间戳。 */
const STAMP = /^(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d+)?(?:Z|[+-]\d\d:\d\d)) ?/;

const parseTime: ParseTime = (text) => {
  const m = STAMP.exec(text);
  return m ? { time: formatLogTime(m[1]), rest: text.slice(m[0].length) } : null;
};

/** 终端下方的容器日志，可以显示 docker 给出的时间。 */
export default function DockerLogs({
  connId,
  sudo,
  container,
  name,
  active,
  height,
  onResize,
  onCommit,
  onClose,
}: {
  connId: string;
  sudo: boolean;
  container: string;
  name: string;
  /** 所在标签是当前标签；不是时隐藏，日志照常接收。 */
  active: boolean;
  height: number;
  onResize: (v: number) => void;
  onCommit: (v: number) => void;
  onClose: () => void;
}) {
  const { t } = useI18n();
  const [time, setTime] = useState(() => localStorage.getItem(TIME_KEY) === "1");

  const open = useCallback<OpenLogs>(
    (tail, emit) =>
      dockerApi
        .logsOpen(connId, container, tail, sudo, (e) => {
          if (e.type === "end")
            emit({ type: "end", text: e.code ? t("docker.logsEndedCode", { code: e.code }) : t("docker.logsEnded") });
          else emit(e);
        })
        .then((id) => () => {
          dockerApi.logsClose(id).catch(() => {});
        }),
    [connId, container, sudo, t],
  );

  const toggleTime = () => {
    setTime(!time);
    localStorage.setItem(TIME_KEY, !time ? "1" : "0");
  };

  return (
    <LogDock
      title={`${t("logs.title")} · ${name}`}
      openKey={`${connId}:${container}:${sudo}`}
      open={open}
      tailKey={TAIL_KEY}
      parseTime={parseTime}
      showTime={time}
      tools={
        <IconButton label={t("docker.timestamps")} size="xs" className={cx(time && "bg-accent/12 text-accent")} onClick={toggleTime}>
          <Clock size={14} />
        </IconButton>
      }
      active={active}
      height={height}
      onResize={onResize}
      onCommit={onCommit}
      onClose={onClose}
    />
  );
}
