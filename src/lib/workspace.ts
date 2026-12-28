/** 串行写入；写盘期间的新布局只保留最后一份。失败时仍可重试最新布局。 */
export function layoutWriter() {
  let pending: (() => Promise<void>) | undefined;
  let running: Promise<void> | undefined;
  const flush = (): Promise<void> => {
    if (running) return running.then(flush);
    if (!pending) return Promise.resolve();
    const write = pending;
    pending = undefined;
    running = Promise.resolve().then(write).catch((error) => {
      if (!pending) {
        pending = write;
        throw error;
      }
    }).finally(() => { running = undefined; });
    return running.then(flush);
  };
  return { schedule: (write: () => Promise<void>) => { pending = write; }, flush };
}

type Guard = () => Promise<boolean>;
const drafts = new Set<Guard>();

/** 安装更新也会销毁窗口，复用主窗口的关闭检查。 */
let beforeRestart: Guard | undefined;
export function registerRestartGuard(guard: Guard) {
  beforeRestart = guard;
  return () => { if (beforeRestart === guard) beforeRestart = undefined; };
}
export const prepareRestart = () => beforeRestart?.() ?? Promise.resolve(false);

/** 每个版本的草稿独立登记，授权放弃旧版本不等于授权放弃后续输入。 */
export function registerDraft(guard: Guard) {
  drafts.add(guard);
  return () => { drafts.delete(guard); };
}

let checking = false;
export async function prepareClose(
  show: () => Promise<void>,
  confirmTransfers: (() => Promise<boolean>) | null,
  flush: () => Promise<void>,
) {
  if (checking) return false;
  checking = true;
  try {
    if (drafts.size || confirmTransfers) await show();
    if (confirmTransfers && !(await confirmTransfers())) return false;
    const approved = new Set(drafts);
    for (const guard of approved) {
      if (drafts.has(guard) && !(await guard())) return false;
    }
    await flush();
    return [...drafts].every((guard) => approved.has(guard));
  } finally {
    checking = false;
  }
}
