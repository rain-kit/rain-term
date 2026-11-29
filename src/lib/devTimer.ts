/**
 * 开发版每秒在控制台汇总一次某段操作的次数、平均和最长耗时，用来找卡顿出在哪一段。
 * 正式版返回 null，调用处用 `?.` 跳过，不产生开销。
 */
export function devTimer(label: string) {
  if (!import.meta.env.DEV) return null;
  let count = 0;
  let total = 0;
  let max = 0;
  let since = performance.now();
  const record = (ms: number) => {
    count++;
    total += ms;
    max = Math.max(max, ms);
    const now = performance.now();
    if (now - since < 1000) return;
    console.debug(`[${label}] ${count} 次，平均 ${(total / count).toFixed(1)}ms，最长 ${max.toFixed(1)}ms`);
    count = total = max = 0;
    since = now;
  };
  return {
    /** 开始计时，返回结束计时的函数。 */
    start() {
      const begin = performance.now();
      return () => record(performance.now() - begin);
    },
  };
}
