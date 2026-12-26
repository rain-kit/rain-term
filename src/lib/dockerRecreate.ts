import { useSyncExternalStore } from "react";
import { dockerApi } from "./api";
import { shellQuote } from "./dockerfile";
import type {
  ComposeInput,
  ComposePlan,
  ContainerInfo,
  RecreateEvent,
  RecreateInput,
  RecreateNetwork,
  RecreatePlan,
  RecreateState,
  RecreateStep,
} from "./types";

// ---------- 编辑项的拆词和检查，规则和后端 core/docker_run.rs 一致 ----------

/** 按 POSIX shell 的规则把一行拆成词：支持单引号、双引号和反斜杠，不展开变量和命令；引号没有闭合时返回 null。 */
export function shellSplit(s: string): string[] | null {
  const out: string[] = [];
  let cur = "";
  let has = false;
  for (let i = 0; i < s.length; i++) {
    const c = s[i];
    if (c === "'") {
      const end = s.indexOf("'", i + 1);
      if (end < 0) return null;
      cur += s.slice(i + 1, end);
      i = end;
      has = true;
    } else if (c === '"') {
      has = true;
      for (i++; i < s.length && s[i] !== '"'; i++) {
        if (s[i] === "\\" && i + 1 < s.length && '$`"\\\n'.includes(s[i + 1])) cur += s[++i];
        else cur += s[i];
      }
      if (i >= s.length) return null;
    } else if (c === "\\") {
      cur += i + 1 < s.length ? s[++i] : c;
      has = true;
    } else if (/\s/.test(c)) {
      if (has) out.push(cur);
      cur = "";
      has = false;
    } else {
      cur += c;
      has = true;
    }
  }
  if (has) out.push(cur);
  return out;
}

/** 把拆好的词拼回一行，需要时加引号。 */
export const joinWords = (words: string[]) => words.map(shellQuote).join(" ");

export type RowError = "quote" | "dash" | "name" | "rm" | "dashdash";

/** 检查一行启动参数；空行不算错，提交时忽略。 */
export function checkRow(line: string): RowError | undefined {
  const words = shellSplit(line);
  if (!words) return "quote";
  if (!words.length) return undefined;
  if (!words[0].startsWith("-")) return "dash";
  for (const w of words) {
    if (w === "--name" || w.startsWith("--name=")) return "name";
    if (w === "--rm" || w.startsWith("--rm=")) return "rm";
    if (w === "--") return "dashdash";
  }
  return undefined;
}

const COMPONENT = "[a-z0-9]+(?:(?:[._]|__|-+)[a-z0-9]+)*";
const LABEL = "[A-Za-z0-9](?:[A-Za-z0-9-]*[A-Za-z0-9])?";
/** 仓库地址要带点或端口，或者是 localhost，否则当成路径的第一段。 */
const DOMAIN = `(?:${LABEL}(?:\\.${LABEL})+(?::\\d{1,5})?|${LABEL}:\\d{1,5}|localhost)`;
const IMAGE_REF = new RegExp(
  `^(?:${DOMAIN}/)?${COMPONENT}(?:/${COMPONENT})*(?::\\w[\\w.-]{0,127})?(?:@[a-z0-9]+:[0-9a-fA-F]{32,})?$`,
);

/** 完整的镜像名：[仓库地址/]路径[:版本][@摘要]，如 nginx:1.27。 */
export const validImageRef = (s: string) => s.length <= 512 && IMAGE_REF.test(s);

/** 把镜像名拆成路径和版本；带摘要的整个留在路径里，版本为空。 */
export function splitImage(ref: string) {
  if (ref.includes("@")) return { repo: ref, tag: "" };
  const colon = ref.lastIndexOf(":");
  if (colon < 0 || colon < ref.lastIndexOf("/")) return { repo: ref, tag: "" };
  return { repo: ref.slice(0, colon), tag: ref.slice(colon + 1) };
}

/** 版本为空时不加，docker 按 latest 处理。 */
export const joinImage = (repo: string, tag: string) => (tag ? `${repo}:${tag}` : repo);

export const validNetName = (s: string) => s.length <= 255 && /^[A-Za-z0-9][A-Za-z0-9_.-]*$/.test(s);

const IPV4 = /^(?:(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)\.){3}(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)$/;

export function validIp(s: string) {
  if (IPV4.test(s)) return true;
  if (!s.includes(":") || !/^[0-9A-Fa-f:.]+$/.test(s)) return false;
  try {
    new URL(`http://[${s}]/`);
    return true;
  } catch {
    return false;
  }
}

/** 弹窗里编辑的网络：别名用空格或逗号分隔。 */
export interface NetworkRow {
  name: string;
  aliases: string;
  ip: string;
}

export const toNetworkRow = (n: RecreateNetwork): NetworkRow => ({ name: n.name, aliases: n.aliases.join(" "), ip: n.ip ?? "" });

export function fromNetworkRow(r: NetworkRow): RecreateNetwork {
  const ip = r.ip.trim();
  return { name: r.name.trim(), aliases: r.aliases.split(/[\s,]+/).filter(Boolean), ip: ip || null };
}

export function checkNetwork(r: NetworkRow) {
  const n = fromNetworkRow(r);
  return validNetName(n.name) && n.aliases.every(validNetName) && (!n.ip || validIp(n.ip));
}

/** 自定义的 seccomp 配置是 JSON 内容，docker 只接受文件路径，执行时改成从标准输入读，和后端 split_seccomp 一致。 */
function splitSeccomp(options: string[][]) {
  let json: string | undefined;
  const rows = options.map((row) =>
    row.map((w, i) => {
      const prefix = row[i - 1] === "--security-opt" ? "seccomp=" : "--security-opt=seccomp=";
      if (!w.startsWith(prefix) || !w.slice(prefix.length).trimStart().startsWith("{")) return w;
      json = w.slice(prefix.length);
      return `${prefix}/dev/stdin`;
    }),
  );
  return { rows, json };
}

/** 只读的命令预览，和后端实际执行的 docker create、docker network connect 参数相同。 */
export function previewCommand(o: { sudo: boolean; name: string; image: string; options: string[][]; command: string[]; networks: RecreateNetwork[] }) {
  const docker = o.sudo ? "sudo docker" : "docker";
  const { rows, json } = splitSeccomp(o.options);
  const input = json === undefined ? "" : `printf '%s' ${shellQuote(json)} | `;
  const create = [`${input}${docker} create --name ${shellQuote(o.name)}`, ...rows.map(joinWords), [o.image, ...o.command].map(shellQuote).join(" ")];
  const lines = [create.join(" \\\n  ")];
  for (const n of o.networks) {
    const parts = [`${docker} network connect`, ...n.aliases.map((a) => `--alias ${shellQuote(a)}`)];
    if (n.ip) parts.push(`${n.ip.includes(":") ? "--ip6" : "--ip"} ${shellQuote(n.ip)}`);
    parts.push(shellQuote(n.name), shellQuote(o.name));
    lines.push(parts.join(" "));
  }
  return lines.join("\n");
}

// ---------- 更换任务 ----------

export type StepStatus = "wait" | "run" | "done" | "failed" | "skipped";

export type RecreateEnd = Extract<RecreateEvent, { type: "done" | "failed" | "cancelled" | "disconnected" }>;

export interface RecreateTask {
  /** 所在的终端标签。 */
  tabKey: string;
  /** 后端的任务 ID，开始执行后才有。 */
  id?: string;
  /** 原容器的 ID；更换 compose 服务的镜像时是 composeKey。 */
  container: string;
  /** 更换的是 compose 项目里服务的镜像：改配置文件后用 docker compose up 重建。 */
  compose?: boolean;
  /** compose 项目里要换的各服务；from 和 to 只在只换一个时有值。 */
  changes?: { service: string; from: string; to: string }[];
  name: string;
  from: string;
  to: string;
  state: RecreateState;
  steps: { step: RecreateStep; status: StepStatus }[];
  /** 当前步骤的进度：拉取的层数或接入网络的个数。 */
  progress?: { done: number; total: number };
  upToDate: boolean;
  /** 开始检查运行状态的时间，用来显示倒计时。 */
  checkAt?: number;
  end?: RecreateEnd;
}

/** 启动后等这么久再检查运行状态，和后端脚本一致。 */
export const CHECK_MS = 5000;

/** 按原容器的情况列出要执行的步骤，不适用的不列出。 */
export function plannedSteps(state: RecreateState, networks: number): RecreateStep[] {
  const active = state !== "stopped";
  return [
    "pull",
    "stop",
    "create",
    ...(networks > 0 ? (["network"] as const) : []),
    ...(active ? (["start", "check"] as const) : []),
    "cleanup",
  ];
}

/** 更换 compose 服务的镜像：要换的服务都没在运行时只重建，不启动也不检查。 */
export function plannedComposeSteps(anyRunning: boolean): RecreateStep[] {
  return ["pull", "edit", "up", ...(anyRunning ? (["check"] as const) : []), "cleanup"];
}

/** compose 项目的任务按项目区分：更换时容器会重建，ID 会变。 */
export const composeKey = (project: string) => `compose:${project}`;

/** 弹窗要更换的对象：普通容器，或 compose 项目（compose.container 是项目的任意一个容器，用来读取配置）。 */
export interface RecreateTarget {
  tabKey: string;
  /** 任务的 key：容器 ID 或 composeKey。 */
  id: string;
  name: string;
  compose?: { container: string };
}

/** compose 为 true 时（Compose 页的项目）更换整个 compose 项目里服务的镜像。 */
export function recreateTarget(tabKey: string, c: ContainerInfo, compose = false): RecreateTarget {
  if (compose && c.compose) return { tabKey, id: composeKey(c.compose), name: c.compose, compose: { container: c.id } };
  return { tabKey, id: c.id, name: c.name };
}

export const currentStep = (t: RecreateTask) => t.steps.find((s) => s.status === "run")?.step;

export function apply(t: RecreateTask, ev: RecreateEvent): RecreateTask {
  const mark = (fn: (s: RecreateTask["steps"][number]) => StepStatus) => t.steps.map((s) => ({ ...s, status: fn(s) }));
  switch (ev.type) {
    case "step": {
      if (ev.step === "rollback") {
        const steps = mark((s) => (s.status === "run" ? "failed" : s.status === "wait" ? "skipped" : s.status));
        return { ...t, steps: [...steps, { step: "rollback", status: "run" }], progress: undefined };
      }
      const steps = mark((s) => (s.step === ev.step ? "run" : s.status === "run" ? "done" : s.status));
      return { ...t, steps, progress: undefined, checkAt: ev.step === "check" ? Date.now() : t.checkAt };
    }
    case "progress":
      return { ...t, progress: { done: ev.done, total: ev.total } };
    case "upToDate":
      // 拉取多个镜像时一个已是最新不代表全部拉完。
      return (t.changes?.length ?? 1) > 1 ? t : { ...t, upToDate: true };
    case "done":
      return { ...t, end: ev, steps: mark((s) => (s.status === "run" || s.status === "wait" ? "done" : s.status)) };
    case "failed": {
      let steps = mark((s) =>
        s.step === "rollback"
          ? ev.rollback === "restored"
            ? "done"
            : "failed"
          : s.step === ev.step
            ? "failed"
            : s.status === "run" || s.status === "wait"
              ? "skipped"
              : s.status,
      );
      if (ev.rollback === "unrestored" && !steps.some((s) => s.step === "rollback")) steps = [...steps, { step: "rollback", status: "failed" }];
      return { ...t, end: ev, steps };
    }
    case "cancelled":
    case "disconnected":
      return { ...t, end: ev, steps: mark((s) => (s.status === "run" || s.status === "wait" ? "skipped" : s.status)) };
  }
}

/** 总进度，0 到 100；拉取的层数解析不出来时为 null，显示来回滚动的“进行中”。拉取占 60%，其余步骤平分剩下的 40%。 */
export function overallPercent(t: RecreateTask, now: number): number | null {
  if (t.end?.type === "done") return 100;
  const steps = t.steps.filter((s) => s.step !== "rollback");
  const share = 40 / Math.max(1, steps.length - 1);
  let sum = 0;
  for (const s of steps) {
    const weight = s.step === "pull" ? 60 : share;
    if (s.status === "done") sum += weight;
    else if (s.status === "run") {
      const p = t.progress;
      if (s.step === "pull") {
        if (t.upToDate) sum += weight;
        else if (!p || p.total === 0) return t.end ? sum : null;
        else sum += (weight * p.done) / p.total;
      } else if (s.step === "network" && p && p.total > 0) sum += (weight * p.done) / p.total;
      else if (s.step === "check" && t.checkAt) sum += weight * Math.min(1, (now - t.checkAt) / CHECK_MS);
    }
  }
  return Math.min(100, Math.round(sum));
}

let tasks: RecreateTask[] = [];
const listeners = new Set<() => void>();

function setTasks(next: RecreateTask[]) {
  tasks = next;
  listeners.forEach((f) => f());
}

const same = (t: RecreateTask, tabKey: string, container: string) => t.tabKey === tabKey && t.container === container;

function subscribe(fn: () => void) {
  listeners.add(fn);
  return () => {
    listeners.delete(fn);
  };
}

/** 全部更换任务；关闭弹窗、切换侧栏后仍能看到进度和结果。 */
export const useRecreateTasks = () => useSyncExternalStore(subscribe, () => tasks);

export const findTask = (tabKey: string, container: string) => tasks.find((t) => same(t, tabKey, container));

export function removeTask(tabKey: string, container: string) {
  setTasks(tasks.filter((t) => !same(t, tabKey, container)));
}

/** 标签关闭时丢掉它的任务；服务器上正在执行的更换会继续，结束时仍会通知。 */
export function removeTabTasks(tabKey: string) {
  setTasks(tasks.filter((t) => t.tabKey !== tabKey));
}

function update(tabKey: string, container: string, fn: (t: RecreateTask) => RecreateTask) {
  const i = tasks.findIndex((t) => same(t, tabKey, container));
  if (i < 0) return undefined;
  const next = [...tasks];
  next[i] = fn(tasks[i]);
  setTasks(next);
  return next[i];
}

/**
 * 开始更换：后端接受后才放进任务列表，拒绝（参数不对、容器被改过等）时抛出错误，弹窗留在确认阶段。
 * 后端返回之前就推来的事件先攒着。onEnd 在结束时调用一次，用来弹出通知。
 */
export function startRecreate(o: {
  tabKey: string;
  connId: string;
  sudo: boolean;
  plan: RecreatePlan;
  input: RecreateInput;
  onEnd: (t: RecreateTask) => void;
}) {
  const { plan, input } = o;
  const task: RecreateTask = {
    tabKey: o.tabKey,
    container: plan.id,
    name: plan.name,
    from: plan.image,
    to: input.image,
    state: plan.state,
    steps: plannedSteps(plan.state, input.networks.length).map((step) => ({ step, status: "wait" })),
    upToDate: false,
  };
  return begin(task, (onEvent) => dockerApi.recreateRun(o.connId, o.sudo, input, onEvent), o.onEnd);
}

/** 更换 compose 项目里服务的镜像，用法同 startRecreate。 */
export function startComposeRecreate(o: {
  target: RecreateTarget;
  connId: string;
  sudo: boolean;
  plan: ComposePlan;
  input: ComposeInput;
  onEnd: (t: RecreateTask) => void;
}) {
  const { plan, input } = o;
  const changes = input.changes.map((c) => ({ service: c.service, from: c.from, to: c.image }));
  const anyRunning = input.changes.some((c) => plan.services.find((s) => s.service === c.service)?.state !== "stopped");
  const one = changes.length === 1 ? changes[0] : undefined;
  const task: RecreateTask = {
    tabKey: o.target.tabKey,
    container: o.target.id,
    compose: true,
    changes,
    name: o.target.name,
    from: one?.from ?? "",
    to: one?.to ?? "",
    state: anyRunning ? "running" : "stopped",
    steps: plannedComposeSteps(anyRunning).map((step) => ({ step, status: "wait" })),
    upToDate: false,
  };
  return begin(task, (onEvent) => dockerApi.composeRun(o.connId, o.sudo, input, onEvent), o.onEnd);
}

async function begin(task: RecreateTask, run: (onEvent: (ev: RecreateEvent) => void) => Promise<string>, onEnd: (t: RecreateTask) => void) {
  const { tabKey, container } = task;
  let pending: RecreateEvent[] | null = [];
  let last = task;
  const onEvent = (ev: RecreateEvent) => {
    if (pending) {
      pending.push(ev);
      return;
    }
    last = update(tabKey, container, (t) => apply(t, ev)) ?? apply(last, ev);
    if (last.end) onEnd(last);
  };
  const id = await run(onEvent);
  last = pending.reduce(apply, { ...task, id });
  pending = null;
  setTasks([...tasks.filter((t) => !same(t, tabKey, container)), last]);
  if (last.end) onEnd(last);
}

/** 只在拉取新镜像时可以取消。 */
export const cancelable = (t: RecreateTask) => !!t.id && !t.end && currentStep(t) === "pull";
