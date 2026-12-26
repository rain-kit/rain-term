import type { RdpInput } from "./types";

/** RDP 一次滚动的取值范围是 9 位有符号数。 */
const MAX_WHEEL = 255;
/** 一次滚轮事件最多拆成几个，滚得再快也不会积压。 */
const MAX_WHEEL_EVENTS = 8;
/** 等剪贴板同步的上限，比后端等远程回复的时间长；超时后照常发送，不能一直卡住。 */
const GATE_TIMEOUT = 2000;

const MODIFIERS = new Set(["Shift", "Control", "Alt", "Meta"].flatMap((k) => [`${k}Left`, `${k}Right`]));
const LOCKS = new Set(["CapsLock", "NumLock", "ScrollLock"]);

type KeyLike = Pick<KeyboardEvent, "code" | "key" | "repeat" | "metaKey">;

const tap = (code: string): RdpInput[] => [
  { t: "key", code, down: true },
  { t: "key", code, down: false },
];

/** 等 p 完成，失败也算完成，最多等 GATE_TIMEOUT。 */
export const settled = (p: Promise<unknown>, ms = GATE_TIMEOUT) => {
  let timer: ReturnType<typeof setTimeout>;
  const timeout = new Promise<void>((r) => (timer = setTimeout(r, ms)));
  const done = p.then(
    () => {},
    () => {},
  );
  return Promise.race([done, timeout]).finally(() => clearTimeout(timer));
};

/** 把键盘事件变成发给远程的按键。 */
export class Keyboard {
  private held = new Set<string>();
  private mac: boolean;

  constructor(mac: boolean) {
    this.mac = mac;
  }

  /** 远程已经松开所有按键。 */
  reset() {
    this.held.clear();
  }

  events(e: KeyLike, down: boolean): RdpInput[] {
    const { code } = e;
    if (!code) return down && e.key.length === 1 ? [{ t: "text", text: e.key }] : [];
    const held = this.held.has(code);
    if (down) this.held.add(code);
    else this.held.delete(code);
    // 重复的按下在远程是先松开再按下：按住 Shift 会变成连按，CapsLock 会来回切换。
    if (down && e.repeat && (LOCKS.has(code) || (held && MODIFIERS.has(code)))) return [];
    // Windows 上 PrintScreen 只触发 keyup。
    if (!down && !held && code === "PrintScreen") return tap(code);
    // macOS 上 ⌘ 当作 Ctrl。
    if (this.mac && code === "MetaLeft") return [{ t: "key", code: "ControlLeft", down }];
    if (this.mac && code === "MetaRight") return [{ t: "key", code: "ControlRight", down }];
    // macOS 按住 ⌘ 时普通键不触发 keyup，按下时直接补上松开，否则远程会卡键；修饰键照常触发。
    if (this.mac && e.metaKey && !MODIFIERS.has(code) && !LOCKS.has(code)) return down ? tap(code) : [];
    return [{ t: "key", code, down }];
  }
}

/** 把累计的滚动量拆成多次滚动，超出上限的丢弃，不足一个单位的留到下次。 */
export function splitWheel(total: number) {
  const whole = Math.trunc(total);
  const units: number[] = [];
  let left = Math.min(Math.abs(whole), MAX_WHEEL * MAX_WHEEL_EVENTS);
  while (left > 0) {
    const n = Math.min(left, MAX_WHEEL);
    units.push(whole < 0 ? -n : n);
    left -= n;
  }
  return { units, rest: total - whole };
}

/**
 * 输入按顺序逐批发送：并发的 invoke 不保证到达顺序。排队时连续的鼠标移动只保留最后一个。
 * 松开所有按键也在这里排队，一定在之前的按键后面到达。
 */
export class InputQueue {
  private items: (RdpInput | Promise<void> | "release")[] = [];
  private busy = false;
  private input: (batch: RdpInput[]) => Promise<unknown>;
  private release: () => Promise<unknown>;

  constructor(input: (batch: RdpInput[]) => Promise<unknown>, release: () => Promise<unknown>) {
    this.input = input;
    this.release = release;
  }

  push(...events: RdpInput[]) {
    for (const e of events) {
      const last = this.items[this.items.length - 1];
      if (e.t === "move" && typeof last === "object" && "t" in last && last.t === "move") this.items.pop();
      this.items.push(e);
    }
    this.run();
  }

  /** 之后排队的输入等 p 完成再发。 */
  hold(p: Promise<unknown>) {
    this.items.push(settled(p));
    this.run();
  }

  releaseAll() {
    this.items.push("release");
    this.run();
  }

  clear() {
    this.items = [];
  }

  private async run() {
    if (this.busy) return;
    this.busy = true;
    // 同一个事件里接连排队的合成一批。
    await null;
    while (this.items.length) {
      const head = this.items[0];
      if (head instanceof Promise) {
        this.items.shift();
        await head;
      } else if (head === "release") {
        this.items.shift();
        await this.release().catch(() => {});
      } else {
        const batch: RdpInput[] = [];
        for (const x of this.items) {
          if (x === "release" || x instanceof Promise) break;
          batch.push(x);
        }
        this.items.splice(0, batch.length);
        await this.input(batch).catch(() => {});
      }
    }
    this.busy = false;
  }
}
