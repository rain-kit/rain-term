/** 日志文件后缀：以点开头，2 到 32 个字符，不含路径分隔符和空白；与后端 config.rs 的 valid_log_suffix 一致。 */
const SUFFIX = /^\.[^\s/\\]{1,31}$/;

/** 按后缀判断能否“查看日志”；同时匹配 app.log.1 这类编号轮转的文件，不匹配只有后缀的文件名。 */
export function isLogFile(name: string, suffixes: readonly string[]) {
  const n = name.toLowerCase();
  const base = n.replace(/\.\d+$/, "");
  return suffixes.some((s) => (n.endsWith(s) && n.length > s.length) || (base !== n && base.endsWith(s) && base.length > s.length));
}

/** 把设置里输入的后缀整理成小写、带前导点、去重的列表；有无效的项时返回第一个。 */
export function normalizeSuffixes(input: string): { list: string[]; invalid?: string } {
  const list: string[] = [];
  for (const item of input.split(/[\s,，;；]+/).filter(Boolean)) {
    const s = (item.startsWith(".") ? item : `.${item}`).toLowerCase();
    if (!SUFFIX.test(s)) return { list, invalid: item };
    if (!list.includes(s)) list.push(s);
  }
  return { list };
}
