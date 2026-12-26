import type { ITheme } from "@xterm/xterm";
import type { CSSProperties } from "react";

/** 0 ~ 255 是 256 色调色板的序号，字符串是 #rrggbb。 */
export type AnsiColor = number | string;

export interface AnsiStyle {
  fg?: AnsiColor;
  bg?: AnsiColor;
  bold?: boolean;
  dim?: boolean;
  italic?: boolean;
  underline?: boolean;
  strike?: boolean;
  inverse?: boolean;
}

/** 样式相同的一段文字。 */
export interface AnsiSpan extends AnsiStyle {
  text: string;
}

/** 终端控制序列（包括 ESC ( B 这类切换字符集的）和其他控制字符；第 1、2 组是 CSI 序列的参数和结尾字符。 */
const CONTROL = /\u001b\[([0-?]*)[ -/]*([@-~])|\u001b\][^\u0007\u001b]*(?:\u0007|\u001b\\)|\u001b[ -/]+[0-~]|\u001b[0-~]|[\u0000-\u0008\u000b-\u001f\u007f]/g;

const hex = (n: number) => n.toString(16).padStart(2, "0");

/** 38 / 48 后面的扩展颜色：5;n 或 2;r;g;b。返回颜色和用掉的参数个数。 */
function extColor(p: number[], i: number): [AnsiColor | undefined, number] {
  if (p[i] === 5 && p[i + 1] !== undefined) return [p[i + 1] & 255, 2];
  if (p[i] === 2 && p[i + 3] !== undefined) return [`#${hex(p[i + 1] & 255)}${hex(p[i + 2] & 255)}${hex(p[i + 3] & 255)}`, 4];
  return [undefined, 0];
}

function applySgr(s: AnsiStyle, params: string): AnsiStyle {
  const p = params === "" ? [0] : params.split(/[;:]/).map((x) => (x === "" ? 0 : Number(x)));
  let next = { ...s };
  for (let i = 0; i < p.length; i++) {
    const n = p[i];
    if (n === 0) next = {};
    else if (n === 1) next.bold = true;
    else if (n === 2) next.dim = true;
    else if (n === 3) next.italic = true;
    else if (n === 4) next.underline = true;
    else if (n === 7) next.inverse = true;
    else if (n === 9) next.strike = true;
    else if (n === 22) next.bold = next.dim = false;
    else if (n === 23) next.italic = false;
    else if (n === 24) next.underline = false;
    else if (n === 27) next.inverse = false;
    else if (n === 29) next.strike = false;
    else if (n >= 30 && n <= 37) next.fg = n - 30;
    else if (n >= 90 && n <= 97) next.fg = n - 90 + 8;
    else if (n >= 40 && n <= 47) next.bg = n - 40;
    else if (n >= 100 && n <= 107) next.bg = n - 100 + 8;
    else if (n === 39) delete next.fg;
    else if (n === 49) delete next.bg;
    else if (n === 38 || n === 48) {
      const [c, used] = extColor(p, i + 1);
      if (n === 38) next.fg = c;
      else next.bg = c;
      i += used;
    }
  }
  return next;
}

/** 把一行带颜色控制序列的文字拆成样式相同的若干段；其他控制序列和控制字符去掉。 */
export function parseAnsi(text: string): AnsiSpan[] {
  const spans: AnsiSpan[] = [];
  let style: AnsiStyle = {};
  let last = 0;
  const push = (s: string) => {
    if (!s) return;
    const prev = spans[spans.length - 1];
    if (prev && sameStyle(prev, style)) prev.text += s;
    else spans.push({ ...style, text: s });
  };
  for (const m of text.matchAll(CONTROL)) {
    push(text.slice(last, m.index));
    last = m.index + m[0].length;
    if (m[2] === "m") style = applySgr(style, m[1]);
  }
  push(text.slice(last));
  return spans;
}

const KEYS = ["fg", "bg", "bold", "dim", "italic", "underline", "strike", "inverse"] as const;
const sameStyle = (a: AnsiStyle, b: AnsiStyle) => KEYS.every((k) => (a[k] || undefined) === (b[k] || undefined));

const BASE = [
  "black",
  "red",
  "green",
  "yellow",
  "blue",
  "magenta",
  "cyan",
  "white",
  "brightBlack",
  "brightRed",
  "brightGreen",
  "brightYellow",
  "brightBlue",
  "brightMagenta",
  "brightCyan",
  "brightWhite",
] as const;

const CUBE = [0, 95, 135, 175, 215, 255];

/** 调色板颜色按终端配色取前 16 色，其余按标准 256 色计算。 */
export function ansiColor(c: AnsiColor, theme: ITheme): string {
  if (typeof c === "string") return c;
  if (c < 16) return theme[BASE[c]] ?? "inherit";
  if (c < 232) {
    const i = c - 16;
    return `#${hex(CUBE[Math.floor(i / 36)])}${hex(CUBE[Math.floor(i / 6) % 6])}${hex(CUBE[i % 6])}`;
  }
  const g = 8 + (c - 232) * 10;
  return `#${hex(g)}${hex(g)}${hex(g)}`;
}

/** 一段文字的行内样式；没有任何样式时返回 undefined，沿用外层的颜色。 */
export function spanStyle(s: AnsiStyle, theme: ITheme): CSSProperties | undefined {
  let fg = s.fg !== undefined ? ansiColor(s.fg, theme) : undefined;
  let bg = s.bg !== undefined ? ansiColor(s.bg, theme) : undefined;
  if (s.inverse) [fg, bg] = [bg ?? theme.background, fg ?? theme.foreground];
  const deco = [s.underline && "underline", s.strike && "line-through"].filter(Boolean).join(" ");
  if (!fg && !bg && !s.bold && !s.dim && !s.italic && !deco) return undefined;
  return {
    color: fg,
    backgroundColor: bg,
    fontWeight: s.bold ? 600 : undefined,
    opacity: s.dim ? 0.6 : undefined,
    fontStyle: s.italic ? "italic" : undefined,
    textDecorationLine: deco || undefined,
  };
}
