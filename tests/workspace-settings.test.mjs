import assert from "node:assert/strict";
import test from "node:test";
import { runnerImport } from "vite";

const { module: { layoutWriter, registerDraft, prepareClose } } = await runnerImport("./src/lib/workspace.ts", { configFile: false });
const { module: { settingsQueue } } = await runnerImport("./src/lib/settingsQueue.ts", { configFile: false });

test("连续保存设置：请求按顺序执行，失败只撤销自己的字段", async () => {
  for (const fail of [true, false]) {
    let visible;
    const { enqueue, flushSettings } = settingsQueue((s) => { visible = s; });
    await enqueue(async () => ({ terminal: { size: 12, font: "a" }, follow: false }));
    const changeSize = ({ terminal }) => ({ terminal: { ...terminal, size: 14 } });
    const changeFont = ({ terminal }) => ({ terminal: { ...terminal, font: "b" } });
    const gate = Promise.withResolvers();
    const order = [];
    const first = enqueue(async (base) => {
      order.push(1);
      await gate.promise;
      if (fail) throw Error("write failed");
      return { ...base, ...changeSize(base) };
    }, changeSize);
    const second = enqueue(async (base) => {
      order.push(2);
      return { ...base, ...changeFont(base) };
    }, changeFont);
    const last = enqueue(async (base) => ({ ...base, follow: true }), () => ({ follow: true }));
    await Promise.resolve();
    assert.deepEqual(order, [1]);
    assert.deepEqual(visible, { terminal: { size: 14, font: "b" }, follow: true });
    const closing = flushSettings();
    gate.resolve();
    if (fail) await assert.rejects(first, /write failed/);
    else await first;
    await closing;
    assert.equal(visible.terminal.size, fail ? 12 : 14);
    await second;
    const persisted = await last;
    assert.deepEqual(order, [1, 2]);
    assert.deepEqual(persisted, { terminal: { size: fail ? 12 : 14, font: "b" }, follow: true });
    assert.deepEqual(visible, persisted);
  }
});

test("立即关闭：等待上次写入结束并提交最后一次标签排序，不重复提交", async () => {
  const writer = layoutWriter();
  const gate = Promise.withResolvers();
  const writes = [];
  writer.schedule(async () => { await gate.promise; writes.push("ab"); });
  const old = writer.flush();
  writer.schedule(async () => writes.push("abc"));
  writer.schedule(async () => writes.push("ca"));
  const close = prepareClose(async () => assert.fail(), null, writer.flush);
  assert.deepEqual(writes, []);
  gate.resolve();
  assert.equal(await close, true);
  await old;
  assert.deepEqual(writes, ["ab", "ca"]);
});

test("布局写盘失败仍可重试，未恢复时关闭不会写入空布局", async () => {
  const writer = layoutWriter();
  await writer.flush();
  let calls = 0;
  writer.schedule(async () => { if (++calls === 1) throw Error("io"); });
  await assert.rejects(writer.flush(), /io/);
  await writer.flush();
  assert.equal(calls, 2);
});

test("关闭前检查传输和草稿，取消、重复关闭或等待期间新增修改都不能销毁窗口", async () => {
  const calls = [];
  const show = async () => calls.push("show");
  const flush = async () => calls.push("flush");
  const remove = registerDraft(async () => { calls.push("draft"); return false; });
  try {
    assert.equal(await prepareClose(show, async () => false, flush), false);
    assert.equal(await prepareClose(show, async () => true, flush), false);
    assert.deepEqual(calls, ["show", "show", "draft"]);
  } finally {
    remove();
  }
  const gate = Promise.withResolvers();
  const unregister = registerDraft(() => gate.promise);
  let newer;
  try {
    const pending = prepareClose(show, null, async () => { newer = registerDraft(async () => false); });
    assert.equal(await prepareClose(show, null, flush), false);
    gate.resolve(true);
    assert.equal(await pending, false);
    newer();
    assert.equal(await prepareClose(show, null, flush), true);
  } finally {
    newer?.();
    unregister();
  }
});
