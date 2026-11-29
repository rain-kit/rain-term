import { getCurrentWindow } from "@tauri-apps/api/window";
import { useSyncExternalStore } from "react";

// Windows 上 WebView2 在窗口最小化时不会把页面标记为 hidden，要另外问窗口是否最小化。
let minimized = false;
let started = false;
const listeners = new Set<() => void>();
const notify = () => listeners.forEach((f) => f());

function start() {
  if (started) return;
  started = true;
  document.addEventListener("visibilitychange", notify);
  const win = getCurrentWindow();
  const check = () =>
    win.isMinimized().then(
      (m) => {
        if (m === minimized) return;
        minimized = m;
        notify();
      },
      () => {},
    );
  win.onResized(check).catch(() => {});
  win.onFocusChanged(check).catch(() => {});
}

const subscribe = (f: () => void) => {
  start();
  listeners.add(f);
  return () => {
    listeners.delete(f);
  };
};

const snapshot = () => !minimized && document.visibilityState !== "hidden";

/** 窗口是否可见：最小化或页面被标记为 hidden 时为 false。 */
export const usePageVisible = () => useSyncExternalStore(subscribe, snapshot);
