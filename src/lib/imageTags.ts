/**
 * 更换镜像时版本号（tag）的下拉列表：从镜像的全部版本里挑出和当前版本同一类的最新几个，
 * 以及按输入的关键字搜索。tag 拆成前缀 v、版本号和后缀，如 7.4.2-alpine3.22 拆成 7.4.2 和 -alpine3.22。
 */

interface Parsed {
  tag: string;
  /** 以 v 开头，如 v2.11.0。 */
  v: boolean;
  /** 版本号的各段；没有版本号（如 latest、alpine）时为 null。 */
  nums: number[] | null;
  suffix: string;
  /** 后缀去掉数字和点：-alpine3.20 和 -alpine3.22 都是 -alpine，算同一类。 */
  kind: string;
  /** 后缀里的数字，版本号相同时用来比较，-alpine3.22 排在 -alpine3.20 前面。 */
  suffixNums: number[];
  /** 预发布版本，如 8.2-rc1、2.0.0-beta.3。 */
  pre: boolean;
}

const VERSION = /^(v?)(\d+(?:\.\d+)*)(.*)$/i;
const PRE = /(?:^|[-._])(?:rc|beta|alpha|preview|pre|dev|nightly|snapshot)(?:\d|[-._]|$)/i;
/** 当前版本是这些时，推荐不带后缀的版本号。 */
const BARE = new Set(["latest", "stable"]);

function parseTag(tag: string): Parsed {
  const m = VERSION.exec(tag);
  const suffix = m ? m[3] : tag;
  return {
    tag,
    v: !!m?.[1],
    nums: m ? m[2].split(".").map(Number) : null,
    suffix,
    kind: suffix.replace(/[\d.]+/g, "").toLowerCase(),
    suffixNums: (suffix.match(/\d+/g) ?? []).map(Number),
    pre: PRE.test(suffix),
  };
}

/** 逐段比较，大的在前；段数不同时缺少的段比任何数字都小。 */
function compareNums(a: number[], b: number[]) {
  for (let i = 0; i < Math.max(a.length, b.length); i++) {
    const x = a[i] ?? -1;
    const y = b[i] ?? -1;
    if (x !== y) return y - x;
  }
  return 0;
}

/** 有版本号的在前，版本号大的在前；相同时后缀等于 exactSuffix 的在前，再比后缀里的数字。 */
function byVersion(a: Parsed, b: Parsed, exactSuffix?: string) {
  if (a.nums && b.nums) {
    const c = compareNums(a.nums, b.nums);
    if (c) return c;
  } else if (a.nums || b.nums) {
    return a.nums ? -1 : 1;
  }
  if (exactSuffix !== undefined) {
    const ea = a.suffix === exactSuffix;
    const eb = b.suffix === exactSuffix;
    if (ea !== eb) return ea ? -1 : 1;
  }
  return compareNums(a.suffixNums, b.suffixNums) || a.tag.localeCompare(b.tag);
}

/**
 * 和 current 同一类的最新 limit 个版本，不含预发布版本（current 本身是预发布时除外）。
 * current 有版本号时，同一类要求前缀、版本号段数和后缀类型都相同；
 * 没有版本号时（latest、alpine 等），取对应后缀类型里段数最多的版本，避免 8.2.1、8.2、8 同时出现。
 * 像 mainline-alpine、lts 这样找不到对应版本的，依次去掉开头的词再找（-alpine），最后退回不带后缀的版本。
 */
export function recommend(tags: string[], current: string, limit = 10): string[] {
  const cur = parseTag(current || "latest");
  const versions = tags.map(parseTag).filter((p) => p.nums);
  let candidates: Parsed[] = [];
  let exact = cur.suffix;
  if (cur.nums) {
    const len = cur.nums.length;
    candidates = versions.filter((p) => p.v === cur.v && p.nums!.length === len && p.kind === cur.kind && (cur.pre || !p.pre));
  } else {
    const words = BARE.has(cur.tag.toLowerCase()) ? [] : cur.tag.toLowerCase().split("-");
    for (let i = 0; i <= words.length && !candidates.length; i++) {
      const rest = words.slice(i).join("-");
      exact = rest ? `-${rest}` : "";
      const kind = exact.replace(/[\d.]+/g, "");
      const same = versions.filter((p) => p.kind === kind && !p.pre);
      const preferV = same.filter((p) => p.v).length * 2 > same.length;
      const len = same.reduce((n, p) => (p.v === preferV ? Math.max(n, p.nums!.length) : n), 0);
      candidates = same.filter((p) => p.v === preferV && p.nums!.length === len);
    }
  }
  candidates.sort((a, b) => byVersion(a, b, exact));
  const seen = new Set<string>();
  const out: string[] = [];
  for (const p of candidates) {
    const key = `${p.v ? "v" : ""}${p.nums!.join(".")}`;
    if (seen.has(key)) continue;
    seen.add(key);
    out.push(p.tag);
    if (out.length >= limit) break;
  }
  return out;
}

/**
 * 按空格分成多个词，每个词都出现在版本里才算匹配，不区分大小写。
 * 和输入完全相同的排最前，其次是以第一个词开头的，其余按版本号从大到小，版本号相同时不带后缀的在前；
 * more 是没显示的个数。
 */
export function searchTags(tags: string[], query: string, limit = 50): { items: string[]; more: number } {
  const terms = query.toLowerCase().split(/\s+/).filter(Boolean);
  const whole = query.trim().toLowerCase();
  const head = terms[0] ?? "";
  const rank = (t: string) => {
    const l = t.toLowerCase();
    return l === whole ? 0 : l.startsWith(head) ? 1 : 2;
  };
  const hits = tags
    .filter((t) => {
      const l = t.toLowerCase();
      return terms.every((w) => l.includes(w));
    })
    .map((t) => ({ p: parseTag(t), r: rank(t) }))
    .sort((a, b) => a.r - b.r || byVersion(a.p, b.p, ""));
  return { items: hits.slice(0, limit).map((h) => h.p.tag), more: Math.max(0, hits.length - limit) };
}
