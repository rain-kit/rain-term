import { useSyncExternalStore } from "react";
import { dockerApi } from "./api";
import type { PullEvent } from "./types";

export type PullEnd = Extract<PullEvent, { type: "done" | "failed" | "cancelled" | "disconnected" }>;

export interface PullTask {
  /** 所在的终端标签。 */
  tabKey: string;
  image: string;
  /** 后端的任务 ID。 */
  id: string;
  /** 已完成的层数和总层数。 */
  progress?: { done: number; total: number };
  upToDate: boolean;
  cancelling?: boolean;
  end?: PullEnd;
}

interface State {
  tasks: PullTask[];
  /** 结束的拉取次数，用来刷新镜像列表。 */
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

const same = (t: PullTask, tabKey: string, image: string) => t.tabKey === tabKey && t.image === image;

/** 全部拉取任务和结束次数；关闭管理窗口后仍在后台继续。 */
export const usePulls = () => useSyncExternalStore(subscribe, () => state);

export function removePull(tabKey: string, image: string) {
  setState({ ...state, tasks: state.tasks.filter((t) => !same(t, tabKey, image)) });
}

/** 标签关闭时丢掉它的任务，还在进行的拉取一起取消。 */
export function removeTabPulls(tabKey: string) {
  for (const t of state.tasks) if (t.tabKey === tabKey && !t.end && t.id) dockerApi.pullCancel(t.id).catch(() => {});
  setState({ ...state, tasks: state.tasks.filter((t) => t.tabKey !== tabKey) });
}

function update(tabKey: string, image: string, fn: (t: PullTask) => PullTask) {
  const i = state.tasks.findIndex((t) => same(t, tabKey, image));
  if (i < 0) return undefined;
  const tasks = [...state.tasks];
  tasks[i] = fn(tasks[i]);
  setState({ ...state, tasks });
  return tasks[i];
}

function apply(t: PullTask, ev: PullEvent): PullTask {
  switch (ev.type) {
    case "progress":
      return { ...t, progress: { done: ev.done, total: ev.total } };
    case "upToDate":
      return { ...t, upToDate: true };
    default:
      return { ...t, end: ev, cancelling: false };
  }
}

/** 成功和取消的任务结束后不再显示，失败的留着显示原因，直到关掉。 */
function finish(t: PullTask) {
  const keep = t.end?.type === "failed" || t.end?.type === "disconnected";
  setState({ tasks: keep ? state.tasks : state.tasks.filter((x) => !same(x, t.tabKey, t.image)), finished: state.finished + 1 });
}

/**
 * 开始拉取：后端接受后才放进任务列表，拒绝（镜像名不对、正在拉取等）时抛出错误。
 * 后端返回之前就推来的事件先攒着。onEnd 在结束时调用一次，用来弹出通知。
 */
export async function startPull(o: { tabKey: string; connId: string; sudo: boolean; image: string; onEnd: (t: PullTask) => void }) {
  const { tabKey, image } = o;
  let pending: PullEvent[] | null = [];
  let last: PullTask = { tabKey, image, id: "", upToDate: false };
  const onEvent = (ev: PullEvent) => {
    if (pending) {
      pending.push(ev);
      return;
    }
    last = update(tabKey, image, (t) => apply(t, ev)) ?? apply(last, ev);
    if (last.end) {
      finish(last);
      o.onEnd(last);
    }
  };
  const id = await dockerApi.pull(o.connId, image, o.sudo, onEvent);
  last = pending.reduce(apply, { ...last, id });
  pending = null;
  setState({ ...state, tasks: [...state.tasks.filter((t) => !same(t, tabKey, image)), last] });
  if (last.end) {
    finish(last);
    o.onEnd(last);
  }
}

export function cancelPull(t: PullTask) {
  if (t.end || t.cancelling) return;
  update(t.tabKey, t.image, (x) => ({ ...x, cancelling: true }));
  dockerApi
    .pullCancel(t.id)
    .catch(() => false)
    .then((ok) => !ok && update(t.tabKey, t.image, (x) => ({ ...x, cancelling: false })));
}

/** 进度百分比；层数解析不出来时为 null，显示来回滚动的“进行中”。 */
export function pullPercent(t: PullTask): number | null {
  if (t.upToDate || t.end?.type === "done") return 100;
  const p = t.progress;
  if (!p || p.total === 0) return null;
  return Math.round((p.done / p.total) * 100);
}
