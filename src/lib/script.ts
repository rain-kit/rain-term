import { shellQuote } from "./dockerfile";

/** 脚本用到的一个位置参数。 */
export interface ScriptParam {
  /** 第几个参数，从 1 开始。 */
  index: number;
  /** 参数赋给的变量名（如 ENV=$1），没有时取用法说明里的名字。 */
  name?: string;
  /** 只预填能确定的常量，不求值脚本里的表达式。 */
  value?: string;
  /** 无法预填时，脚本是对空字符串也取默认值，还是仅在省略参数时取默认值。 */
  dynamicDefault?: "empty" | "unset";
  /** case "$1" in start|stop) 这类分支列出的取值。 */
  choices: string[];
}

export interface ScriptInfo {
  /** #! 行指定的解释器和参数；没有 #! 行时为 undefined。 */
  shebang?: string;
  /** 按序号排好的位置参数，中间没用到的序号也列出来；脚本自己解析选项时为空。 */
  params: ScriptParam[];
  /** 用 getopts 或循环加 shift 自己解析参数，序号不固定，不逐个列出。 */
  options: boolean;
  /** 用到了 $@ 或 $*，可以接收任意多个参数。 */
  variadic: boolean;
  /** 脚本里写的用法说明，$0 已换成脚本名，如 "deploy.sh <env> [version]"。 */
  usage?: string;
}

/** 可以右键执行的脚本后缀。 */
export const isShellScript = (name: string) => /\.(sh|bash|zsh|ksh)$/i.test(name);

/** 没有 #! 行时，.zsh、.ksh 用对应的 shell，其余用 bash。 */
export function defaultInterpreter(name: string, shebang?: string) {
  if (shebang) return shebang;
  const ext = name.toLowerCase().split(".").pop();
  return ext === "zsh" || ext === "ksh" ? ext : "bash";
}

function parseShebang(line: string) {
  if (!line.startsWith("#!")) return undefined;
  const words = line.slice(2).trim().split(/\s+/).filter(Boolean);
  if (words[0]?.split("/").pop() !== "env") return words.length ? words.join(" ") : undefined;
  const rest = words.slice(1);
  while (rest[0]?.startsWith("-")) rest.shift();
  return rest.length ? rest.join(" ") : undefined;
}

/**
 * 去掉注释和引号对查找的干扰，保留换行：单引号里的 $ { } 换成空格，反斜杠转义的字符换成空格，
 * 引号作为分界的 here-document 内容整段去掉，不加引号的只去掉其中的引号和转义。
 */
function clean(src: string) {
  let out = "";
  let quote = "";
  let heredocs: { tag: string; literal: boolean; stripTabs: boolean }[] = [];
  for (let i = 0; i < src.length; i++) {
    const c = src[i];
    if (quote === "'") {
      if (c === "'") quote = "";
      out += "${}".includes(c) ? " " : c;
      continue;
    }
    if (c === "\\") {
      // 保留行列位置，以便从原文读取未被替换的默认值。
      out += src[i + 1] === "\n" ? " \n" : i + 1 < src.length ? "  " : " ";
      i++;
      continue;
    }
    if (c === '"') {
      quote = quote ? "" : '"';
      out += c;
      continue;
    }
    if (!quote) {
      if (c === "'") {
        quote = "'";
        out += c;
        continue;
      }
      if (c === "#" && (i === 0 || /[\s;&|()]/.test(src[i - 1]))) {
        while (i + 1 < src.length && src[i + 1] !== "\n") i++;
        continue;
      }
      if (src.startsWith("<<<", i)) {
        // here-string 的右侧仍是普通参数，不能从第二个 < 开始匹配 here-document。
        out += "<<<";
        i += 2;
        continue;
      }
      if (src.startsWith("<<", i)) {
        const m = /^<<-?[ \t]*(?:(\\)?([A-Za-z_][\w.-]*)|(['"])([^'"\n]+)\3)/.exec(src.slice(i, i + 200));
        if (m) {
          heredocs.push({ tag: m[2] ?? m[4], literal: !!m[1] || !!m[3], stripTabs: m[0].startsWith("<<-") });
          out += " ".repeat(m[0].length);
          i += m[0].length - 1;
          continue;
        }
      }
      if (c === "\n" && heredocs.length) {
        out += c;
        let j = i + 1;
        for (const h of heredocs) {
          while (j < src.length) {
            const nl = src.indexOf("\n", j);
            const end = nl < 0 ? src.length : nl;
            const line = src.slice(j, end);
            j = end + 1;
            if ((h.stripTabs ? line.replace(/^\t+/, "") : line) === h.tag) break;
            out += (h.literal ? "" : line.replace(/\\./g, "  ").replace(/["']/g, " ")) + "\n";
          }
          out += "\n";
        }
        heredocs = [];
        i = j - 1;
        continue;
      }
    }
    out += c;
  }
  return out;
}

const unquote = (s: string) => {
  const t = s.trim();
  return /^(["']).*\1$/.test(t) ? t.slice(1, -1) : t;
};

type ScriptDefault = Pick<ScriptParam, "value" | "dynamicDefault">;

/** 仅接受完整的简单常量，转义、嵌套展开、命令替换等留给脚本自己处理。 */
function scriptDefault(op: string, word: string | undefined): ScriptDefault {
  if (word !== undefined) {
    if (/^[\p{L}\p{N}_@%+=:,./-]*$/u.test(word)) return { value: word };
    if (/^"[^"$`\\]*"$|^'[^'$`\\]*'$/.test(word)) return { value: word.slice(1, -1) };
  }
  return { dynamicDefault: op.startsWith(":") ? "empty" : "unset" };
}

interface Scope {
  refs: Set<number>;
  names: Map<number, string>;
  defaults: Map<number, ScriptDefault>;
  choices: Map<number, string[]>;
  variadic: boolean;
  getopts: boolean;
  shift: boolean;
  loop: boolean;
  /** 原样转交全部参数的函数，如 main "$@"。 */
  calls: Set<string>;
}

const newScope = (): Scope => ({
  refs: new Set(),
  names: new Map(),
  defaults: new Map(),
  choices: new Map(),
  variadic: false,
  getopts: false,
  shift: false,
  loop: false,
  calls: new Set(),
});

const FUNC_DEF = /^\s*(?:function\s+([\w.:@-]+)\s*(?:\(\s*\))?|([\w.:@-]+)\s*\(\s*\))\s*(\{)?/;
const OPEN = /(?:^|[\s;&|()])\{(?=\s|$)/g;
const CLOSE = /(?:^|[\s;&])\}(?=[\s;&|)]|$)/g;
const POSITIONAL = /(?:(?:^|[\s;&|(])([A-Za-z_]\w*)=("?))?\$(?:\{(\d+)(:?[-=])?|([1-9]))/g;
const ALL_ARGS = /\$(?:[@*]|\{[@*][^}]*\})/;
const FORWARD = /^\s*(?:exec\s+)?([\w.:@-]+)\s+"?\$(?:[@*]|\{[@*]\})"?\s*(?:[;&|]|$)/;
const CASE = /\bcase\s+"?\$\{?([1-9])\}?"?\s+in\b/;

/** 配对嵌套的 ${...}，并从函数体边界检查中排除这些大括号。 */
function scanExpansions(line: string) {
  const stack: number[] = [];
  const ends = new Map<number, number>();
  let bare = "";
  let from = 0;
  for (const m of line.matchAll(/\$\{|\}/g)) {
    if (m[0] === "${") stack.push(m.index);
    else if (stack.length) {
      const start = stack.pop()!;
      ends.set(start, m.index + 1);
      if (!stack.length) {
        bare += line.slice(from, start);
        from = m.index + 1;
      }
    }
  }
  return { ends, bare: bare + line.slice(from) };
}

const count = (re: RegExp, s: string) => s.match(re)?.length ?? 0;

/** 找脚本里的用法说明，如 echo "Usage: $0 <env> [version]"，把 $0 换成脚本名。 */
function findUsage(text: string, name: string) {
  for (const line of text.split(/\r?\n/)) {
    const m = /\busage\s*(?::\s*|\s+(?=[$`]))(.+)/i.exec(line);
    if (!m) continue;
    let s = m[1].replace(/\$\(\s*basename\s+["']?\$\{?0\}?["']?\s*\)|`\s*basename\s+["']?\$\{?0\}?["']?\s*`|\$\{0##\*\/\}|\$\{0\}|\$0/g, name);
    const before = line.slice(0, m.index);
    for (const q of ['"', "'"]) {
      if (before.split(q).length % 2 === 0 && s.includes(q)) s = s.slice(0, s.indexOf(q));
    }
    s = s.replace(/\\[nt].*$/, "").trim();
    if (s && s.length <= 200) return s;
  }
  return undefined;
}

/**
 * 用法说明里依次列出的位置参数：<名字>、[名字]、大写的 NAME，以及 {start|stop} 这类取值列表。
 * 遇到选项、任意多个参数（...）或认不出的写法时停止，免得序号对错。
 */
function usageParams(usage: string) {
  const out: { name?: string; choices: string[] }[] = [];
  const words = usage.match(/<[^<>]+>\S*|\[[^[\]]+\]\S*|\{[^{}]+\}\S*|\S+/g) ?? [];
  for (const w of words.slice(/^[<[{-]/.test(words[0] ?? "") ? 0 : 1)) {
    const m = /^[<[{](.+)[>\]}]$/.exec(w);
    const inner = (m ? m[1] : w).trim();
    if (w.endsWith("...") || inner.endsWith("...") || inner.startsWith("-") || /option/i.test(inner)) break;
    if (m && inner.includes("|")) out.push({ choices: inner.split("|").map((s) => s.trim()).filter(Boolean) });
    else if (m || /^[A-Z][A-Z0-9_]*$/.test(w)) out.push({ name: inner, choices: [] });
    else break;
  }
  return out;
}

/** 读出脚本的解释器和用到的参数；按常见写法估计，无法覆盖所有情况，结果供用户修改。 */
export function parseScript(text: string, name: string): ScriptInfo {
  const shebang = parseShebang(text.split(/\r?\n/, 1)[0] ?? "");
  const src = text.replace(/\r\n?/g, "\n");
  const raw = src.split("\n");
  const lines = clean(src).split("\n");
  const funcs = new Set(
    lines.flatMap((l) => {
      const m = FUNC_DEF.exec(l);
      return m ? [m[1] ?? m[2]] : [];
    }),
  );
  const scopes = new Map<string, Scope>();
  const top = newScope();
  const scopeOf = (n: string | null) => {
    if (n === null) return top;
    let s = scopes.get(n);
    if (!s) scopes.set(n, (s = newScope()));
    return s;
  };

  let cur: string | null = null;
  let depth = 0;
  let pending: string | null = null;
  let caseIndex = 0;
  for (const [row, line] of lines.entries()) {
    if (!line.trim()) continue;
    let fn: string | null = cur;
    const def: RegExpExecArray | null = cur === null ? FUNC_DEF.exec(line) : null;
    if (def) {
      fn = def[1] ?? def[2];
      pending = def[3] ? null : fn;
    } else if (cur === null && pending) fn = pending;
    const scope = scopeOf(fn);

    const { ends, bare } = scanExpansions(line);
    for (const m of line.matchAll(POSITIONAL)) {
      const [, name, quote, braced, op, digit] = m;
      const index = Number(braced ?? digit);
      if (!index) continue;
      scope.refs.add(index);
      const after = m.index + m[0].length;
      const end = braced ? ends.get(m.index + m[0].indexOf("$")) : after;
      if (op && !scope.defaults.has(index)) {
        const word = end === undefined ? undefined : raw[row].slice(after, end - 1);
        scope.defaults.set(index, scriptDefault(op, word));
      }
      if (name && end !== undefined && !scope.names.has(index) && line.startsWith(quote, end)) {
        const next = line[end + quote.length];
        if (!next || /[\s;&|)]/.test(next)) scope.names.set(index, name);
      }
    }
    const fwd = FORWARD.exec(line);
    if (fwd && funcs.has(fwd[1])) scope.calls.add(fwd[1]);
    else if (ALL_ARGS.test(line)) scope.variadic = true;
    if (/\bgetopts\b/.test(line)) scope.getopts = true;
    if (/\bshift\b/.test(line)) scope.shift = true;
    if (/\bwhile\b/.test(line) && /\$(?:#|\{?1)/.test(line)) scope.loop = true;

    const c = CASE.exec(line);
    if (c) caseIndex = Number(c[1]);
    else if (/\besac\b/.test(line)) caseIndex = 0;
    else if (caseIndex) {
      const m = /^\s*\(?\s*([^()]+?)\s*\)/.exec(line);
      if (m) {
        const list = scope.choices.get(caseIndex) ?? [];
        for (const v of m[1].split("|").map(unquote)) {
          if (v && !v.startsWith("-") && !/[*?[\]$\s]/.test(v) && !list.includes(v)) list.push(v);
        }
        if (list.length) scope.choices.set(caseIndex, list);
      }
    }

    const opens = count(OPEN, bare);
    const closes = count(CLOSE, bare);
    if (cur === null && fn !== null) {
      if (opens > 0) {
        pending = null;
        depth = Math.max(0, opens - closes);
        cur = depth > 0 ? fn : null;
      } else if (!def) pending = null;
    } else if (cur !== null) {
      depth += opens - closes;
      if (depth <= 0) {
        cur = null;
        depth = 0;
      }
    }
  }

  const all = newScope();
  const seen = new Set<string>();
  const merge = (s: Scope) => {
    for (const i of s.refs) all.refs.add(i);
    for (const [i, v] of s.names) if (!all.names.has(i)) all.names.set(i, v);
    for (const [i, v] of s.defaults) if (!all.defaults.has(i)) all.defaults.set(i, v);
    for (const [i, v] of s.choices) if (!all.choices.has(i)) all.choices.set(i, v);
    all.variadic ||= s.variadic;
    all.getopts ||= s.getopts;
    all.shift ||= s.shift;
    all.loop ||= s.loop;
    for (const f of s.calls) {
      if (seen.has(f) || !scopes.has(f)) continue;
      seen.add(f);
      merge(scopes.get(f)!);
    }
  };
  merge(top);

  const usage = findUsage(text, name);
  const options = all.getopts || (all.shift && all.loop);
  const listed = usage && !options ? usageParams(usage) : [];
  const max = options ? 0 : Math.max(0, ...all.refs, listed.length);
  const params = Array.from({ length: max }, (_, k) => ({
    index: k + 1,
    name: all.names.get(k + 1) ?? listed[k]?.name,
    ...all.defaults.get(k + 1),
    choices: all.choices.get(k + 1) ?? listed[k]?.choices ?? [],
  }));
  return { shebang, params, options, variadic: all.variadic, usage };
}

/** 省略末尾未改动的参数。中间的空位必须保留，不能用脚本表达式填补。 */
export function scriptArgs(params: ScriptParam[], values: string[]) {
  let count = params.length;
  while (count && (values[count - 1] ?? "") === (params[count - 1].value ?? "")) count--;
  return params.slice(0, count).map((_, k) => values[k] ?? "");
}

const parentOf = (p: string) => {
  const i = p.replace(/\/+$/, "").lastIndexOf("/");
  return i <= 0 ? "/" : p.slice(0, i);
};

export interface RunOptions {
  path: string;
  /** 执行时所在的目录；为空时不切换目录。 */
  dir: string;
  interpreter: string;
  sudo: boolean;
  /** 依次传给脚本的位置参数。 */
  args: string[];
  /** 用户自己写的其他参数，原样加在最后。 */
  extra: string;
}

/** 在子 shell 里切换到执行目录再运行脚本，不改变终端当前的目录。 */
export function scriptCommand(o: RunOptions) {
  const dir = o.dir.trim().replace(/(.)\/+$/, "$1");
  const name = o.path.slice(o.path.lastIndexOf("/") + 1);
  // 以 - 开头的文件名会被解释器当成选项。
  const target = dir && parentOf(o.path) === dir ? (name.startsWith("-") ? `./${name}` : name) : o.path;
  const run = [o.sudo ? "sudo" : "", o.interpreter.trim(), shellQuote(target), ...o.args.map(shellQuote), o.extra.trim()].filter(Boolean).join(" ");
  return dir ? `(cd ${shellQuote(dir)} && ${run})` : run;
}
