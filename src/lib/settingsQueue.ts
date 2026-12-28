import type { Settings, SettingsInput } from "./types";

export type SettingsEdit = (base: Settings) => Partial<SettingsInput>;

/** 按发起顺序提交。后续修改每次从最近一次成功的设置重算，不把失败的值带入下一次请求。 */
export function settingsQueue(publish: (s: Settings) => void) {
  let saved: Settings | null = null;
  let tail = Promise.resolve();
  const pending: SettingsEdit[] = [];
  const render = () => {
    if (saved) publish(pending.reduce((s, edit) => ({ ...s, ...edit(s) }), saved));
  };

  const enqueue = (run: (base: Settings | null) => Promise<Settings>, edit?: SettingsEdit) => {
    if (edit) {
      pending.push(edit);
      render();
    }
    const job = tail.then(async () => {
      try {
        saved = await run(saved);
        return saved;
      } finally {
        if (edit) pending.shift();
        render();
      }
    });
    tail = job.then(() => {}, () => {});
    return job;
  };
  return { enqueue, flushSettings: () => tail };
}
