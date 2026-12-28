import { useSyncExternalStore } from "react";
import { dockerApi } from "./api";
import type { I18nMsg, TransferEvent } from "./types";

export type TransferKind = "pull" | "push";

export type TransferEnd = Extract<TransferEvent, { type: "done" | "failed" | "cancelled" | "disconnected" }>;

export interface TransferTask {
  /** 所在的终端标签。 */
  tabKey: string;
  kind: TransferKind;
  /** 拉取的镜像，或推送的目标名称。 */
  image: string;
  /** 推送时的原镜像，和 image 不同时会先打上新名称。 */
  source?: string;
  /** 后端的任务 ID。 */
  id: string;
  /** 已完成的层数和总层数。 */
  progress?: { done: number; total: number };
  upToDate: boolean;
  cancelling?: boolean;
  /** 服务器拒绝取消时的说明，传输还在继续，不能再取消。 */
  cancelRefused?: I18nMsg;
  end?: TransferEnd;
}

interface State {
  tasks: TransferTask[];
  /** 结束的任务次数，用来刷新镜像列表。 */
  finished: number;
}

let state: State = { tasks: [], finished: 0 };
const listeners = new Set<() => void>();

function setState(next: State) {
  state = next;
  listeners.forEach((f) => f());
}

function subscribe(fn: () => void) {
  listeners.add(fn);
  return () => {
    listeners.delete(fn);
  };
}

type Key = Pick<TransferTask, "tabKey" | "kind" | "image">;

const same = (t: TransferTask, k: Key) => t.tabKey === k.tabKey && t.kind === k.kind && t.image === k.image;

/** 全部拉取和推送任务以及结束次数；关闭管理窗口后仍在后台继续。 */
export const useTransfers = () => useSyncExternalStore(subscribe, () => state);

export function removeTransfer(k: Key) {
  setState({ ...state, tasks: state.tasks.filter((t) => !same(t, k)) });
}

/** 标签关闭时丢掉它的任务，还在进行的一起取消。 */
export function removeTabTransfers(tabKey: string) {
  for (const t of state.tasks) if (t.tabKey === tabKey && !t.end && t.id) dockerApi.transferCancel(t.id).catch(() => {});
  setState({ ...state, tasks: state.tasks.filter((t) => t.tabKey !== tabKey) });
}

function update(k: Key, fn: (t: TransferTask) => TransferTask) {
  const i = state.tasks.findIndex((t) => same(t, k));
  if (i < 0) return undefined;
  const tasks = [...state.tasks];
  tasks[i] = fn(tasks[i]);
  setState({ ...state, tasks });
  return tasks[i];
}

function apply(t: TransferTask, ev: TransferEvent): TransferTask {
  switch (ev.type) {
    case "progress":
      return { ...t, progress: { done: ev.done, total: ev.total } };
    case "upToDate":
      return { ...t, upToDate: true };
    case "cancelRefused":
      return { ...t, cancelling: false, cancelRefused: ev.hint };
    default:
      return { ...t, end: ev, cancelling: false };
  }
}

export const failed = (t: TransferTask) => t.end?.type === "failed" || t.end?.type === "disconnected";

/** 成功和取消的任务结束后不再显示，失败的留着显示原因，直到关掉。 */
function finish(t: TransferTask) {
  setState({ tasks: failed(t) ? state.tasks : state.tasks.filter((x) => !same(x, t)), finished: state.finished + 1 });
}

/**
 * 后端接受后才放进任务列表，拒绝（镜像名不对、正在进行等）时抛出错误。
 * 后端返回之前就推来的事件先攒着。onEnd 在结束时调用一次，用来弹出通知。
 */
async function begin(task: TransferTask, run: (onEvent: (ev: TransferEvent) => void) => Promise<string>, onEnd: (t: TransferTask) => void) {
  let pending: TransferEvent[] | null = [];
  let last = task;
  const onEvent = (ev: TransferEvent) => {
    if (pending) {
      pending.push(ev);
      return;
    }
    last = update(task, (t) => apply(t, ev)) ?? apply(last, ev);
    if (last.end) {
      finish(last);
      onEnd(last);
    }
  };
  const id = await run(onEvent);
  last = pending.reduce(apply, { ...last, id });
  pending = null;
  setState({ ...state, tasks: [...state.tasks.filter((t) => !same(t, task)), last] });
  if (last.end) {
    finish(last);
    onEnd(last);
  }
}

export function startPull(o: { tabKey: string; connId: string; sudo: boolean; image: string; onEnd: (t: TransferTask) => void }) {
  const task: TransferTask = { tabKey: o.tabKey, kind: "pull", image: o.image, id: "", upToDate: false };
  return begin(task, (onEvent) => dockerApi.pull(o.connId, o.image, o.sudo, onEvent), o.onEnd);
}

export function startPush(o: { tabKey: string; connId: string; sudo: boolean; source: string; sourceId: string; target: string; onEnd: (t: TransferTask) => void }) {
  const task: TransferTask = { tabKey: o.tabKey, kind: "push", image: o.target, source: o.source, id: "", upToDate: false };
  return begin(task, (onEvent) => dockerApi.push(o.connId, o.source, o.sourceId, o.target, o.sudo, onEvent), o.onEnd);
}

export function cancelTransfer(t: TransferTask) {
  if (t.end || t.cancelling || t.cancelRefused) return;
  update(t, (x) => ({ ...x, cancelling: true }));
  dockerApi
    .transferCancel(t.id)
    .catch(() => false)
    .then((ok) => !ok && update(t, (x) => ({ ...x, cancelling: false })));
}

/** 进度百分比；层数解析不出来时为 null，显示来回滚动的“进行中”。 */
export function transferPercent(t: TransferTask): number | null {
  if (t.upToDate || t.end?.type === "done") return 100;
  const p = t.progress;
  if (!p || p.total === 0) return null;
  return Math.round((p.done / p.total) * 100);
}

/** 推送被拒绝多半是没有登录或没有权限。 */
export const authFailed = (t: TransferTask) =>
  t.kind === "push" &&
  t.end?.type === "failed" &&
  t.end.reason.some((l) => /denied|unauthorized|authentication required|no basic auth credentials/i.test(l));
