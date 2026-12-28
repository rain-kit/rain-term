/** Dockerfile 里用 ARG 声明的构建参数；value 是默认值，没写默认值时为 undefined。 */
export interface BuildArg {
  name: string;
  value?: string;
}

/** 文件名里含有 Dockerfile（不分大小写）时可以右键构建，如 Dockerfile、Dockerfile_dev、app.dockerfile。 */
export const isDockerfile = (name: string) => name.toLowerCase().includes("dockerfile");

const ARG_NAME = /^[A-Za-z_][A-Za-z0-9_]*$/;

/** 按引号外的空白分词，同时保留原文以区分 <<'EOF' 和 '<<EOF'。 */
function tokens(s: string) {
  const out: { raw: string; value: string }[] = [];
  let cur = "";
  let start = 0;
  let quote = "";
  for (let i = 0; i < s.length; i++) {
    const c = s[i];
    if (quote) {
      if (c === quote) quote = "";
      else if (c === "\\" && quote === '"' && i + 1 < s.length) cur += s[++i];
      else cur += c;
    } else if (c === '"' || c === "'") {
      quote = c;
    } else if (/\s/.test(c)) {
      if (i > start) out.push({ raw: s.slice(start, i), value: cur });
      cur = "";
      start = i + 1;
    } else {
      cur += c;
    }
  }
  if (start < s.length) out.push({ raw: s.slice(start), value: cur });
  return out;
}

/** 一条指令可以依次带多个内嵌文件，只有 <<- 允许结束符前有制表符。 */
function heredocs(line: string) {
  const docs: { tag: string; stripTabs: boolean }[] = [];
  if (!line.includes("<<") || !/^\s*(?:ONBUILD\s+)?(?:COPY|ADD|RUN)\s/i.test(line)) return docs;
  const words = tokens(line);
  for (let i = 0; i < words.length; i++) {
    const { raw, value } = words[i];
    if (raw.startsWith("#")) break;
    const m = /^\d*<<(?!<)(-?)/.exec(raw);
    if (!m) continue;
    const tag = (raw === m[0] ? words[++i]?.value : value.slice(m[0].length))?.replace(/^\\/, "");
    if (tag) docs.push({ tag, stripTabs: !!m[1] });
  }
  return docs;
}

/** 列出 Dockerfile 里声明的全部 ARG，按第一次出现的顺序去重；同名参数只要有一处写了默认值就用它。 */
export function parseBuildArgs(text: string): BuildArg[] {
  const lines = text.split(/\r?\n/);
  // 开头的解析指令可以把续行符从 \ 改成 `。
  let escape = "\\";
  for (const line of lines) {
    const m = /^\s*#\s*([a-z]+)\s*=\s*(\S+)\s*$/i.exec(line);
    if (!m) break;
    if (m[1].toLowerCase() === "escape" && (m[2] === "`" || m[2] === "\\")) escape = m[2];
  }

  const logical: string[] = [];
  let cur: string | null = null;
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    // 注释行整行忽略，末尾的续行符也不算；出现在续行中间时同样跳过。
    if (/^\s*#/.test(line)) continue;
    const trimmed = line.replace(/\s+$/, "");
    const more = trimmed.endsWith(escape);
    const part = more ? trimmed.slice(0, -1) : line;
    cur = cur === null ? part : `${cur} ${part}`;
    if (!more) {
      logical.push(cur);
      // 正文不是 Dockerfile 指令，不能先处理其中的注释或续行符。
      for (const { tag, stripTabs } of heredocs(cur)) {
        while (++i < lines.length) {
          const end = stripTabs ? lines[i].replace(/^\t+/, "") : lines[i];
          if (end === tag) break;
        }
      }
      cur = null;
    }
  }
  if (cur !== null) logical.push(cur);

  const args = new Map<string, BuildArg>();
  for (const line of logical) {
    const m = /^\s*ARG\s+(.+)$/i.exec(line);
    if (!m) continue;
    for (const { value: tok } of tokens(m[1])) {
      const eq = tok.indexOf("=");
      const name = eq < 0 ? tok : tok.slice(0, eq);
      if (!ARG_NAME.test(name)) continue;
      const value = eq < 0 ? undefined : tok.slice(eq + 1);
      const old = args.get(name);
      if (!old) args.set(name, { name, value });
      else if (old.value === undefined && value !== undefined) old.value = value;
    }
  }
  return [...args.values()];
}

/** 用目录名作为默认镜像名：转成小写，镜像名不允许的字符换成 -。 */
export function defaultImageName(dir: string) {
  const base = dir.replace(/\/+$/, "").split("/").pop() ?? "";
  return base
    .toLowerCase()
    .replace(/[^a-z0-9._-]+/g, "-")
    .replace(/^[^a-z0-9]+|[^a-z0-9]+$/g, "");
}

const COMPONENT = "[a-z0-9]+(?:(?:[._]|__|-+)[a-z0-9]+)*";
/** 镜像名，可以带仓库地址和端口，如 registry.example.com:5000/team/app。 */
const IMAGE = new RegExp(`^(?:[A-Za-z0-9-]+(?:\\.[A-Za-z0-9-]+)*(?::\\d+)?/)?${COMPONENT}(?:/${COMPONENT})*$`);
const TAG = /^\w[\w.-]{0,127}$/;

export const validImage = (s: string) => IMAGE.test(s);
export const validTag = (s: string) => TAG.test(s);

/** 按 POSIX shell 的规则加引号；只含安全字符时原样返回。 */
export function shellQuote(s: string) {
  if (/^[\w@%+=:,./-]+$/.test(s)) return s;
  return `'${s.replace(/'/g, `'\\''`)}'`;
}

export interface BuildOptions {
  /** 通过 sudo 使用 Docker。 */
  sudo: boolean;
  dockerfile: string;
  context: string;
  image: string;
  tag: string;
  /** 要传给 --build-arg 的参数，已经去掉了和默认值相同的。 */
  args: { name: string; value: string }[];
  /** 用户自己写的其他参数，原样加进命令。 */
  extra: string;
}

export function buildCommand(o: BuildOptions) {
  return [
    o.sudo ? "sudo docker build" : "docker build",
    `-f ${shellQuote(o.dockerfile)}`,
    `-t ${shellQuote(`${o.image}:${o.tag}`)}`,
    ...o.args.map((a) => `--build-arg ${shellQuote(`${a.name}=${a.value}`)}`),
    o.extra.trim(),
    shellQuote(o.context),
  ]
    .filter(Boolean)
    .join(" ");
}
