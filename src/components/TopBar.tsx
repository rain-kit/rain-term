import { isTauri } from "@tauri-apps/api/core";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { Cable, Copy, KeyRound, Minus, Settings, Square, X } from "lucide-react";
import { useEffect, useState, type ComponentType, type ReactNode } from "react";
import { events } from "../lib/api";
import { isMac, isTunnelActive, isWindows } from "../lib/format";
import { useI18n } from "../lib/i18n";
import { useTunnels, useUpdate } from "../lib/store";
import KeysDialog from "./KeysDialog";
import TunnelsDialog from "./tunnel/TunnelsDialog";
import { cx, IconButton } from "./ui";

export type View = "terminal" | "settings";

function WindowControls() {
  const { t } = useI18n();
  const win = getCurrentWindow();
  const [maximized, setMaximized] = useState(false);
  useEffect(() => {
    win.isMaximized().then(setMaximized);
    const un = win.onResized(() => win.isMaximized().then(setMaximized));
    return () => {
      un.then((f) => f());
    };
  }, [win]);
  const btn = "flex h-full w-11.5 items-center justify-center text-muted transition-colors hover:text-ink";
  return (
    <div className="flex h-full">
      <button className={cx(btn, "hover:bg-subtle")} onClick={() => win.minimize()} title={t("window.minimize")}>
        <Minus size={16} strokeWidth={1.5} />
      </button>
      <button className={cx(btn, "hover:bg-subtle")} onClick={() => win.toggleMaximize()} title={t(maximized ? "window.restore" : "window.maximize")}>
        {maximized ? <Copy size={12} strokeWidth={1.5} className="-scale-x-100" /> : <Square size={12} strokeWidth={1.5} />}
      </button>
      <button className={cx(btn, "hover:bg-red-600 hover:text-white")} onClick={() => win.close()} title={t("common.close")}>
        <X size={17} strokeWidth={1.5} />
      </button>
    </div>
  );
}

/** 顶栏带文字的按钮，点开一个窗口。 */
function DialogButton({
  icon,
  label,
  dialog: Dlg,
}: {
  icon: ReactNode;
  label: string;
  dialog: ComponentType<{ open: boolean; onClose: () => void }>;
}) {
  const [open, setOpen] = useState(false);
  return (
    <>
      <button
        onClick={() => setOpen(true)}
        className={cx(
          "inline-flex items-center transition-colors hover:bg-subtle hover:text-ink",
          isMac ? "h-6 gap-1 rounded-md px-1.5 text-xs" : "h-8 gap-1.5 rounded-lg px-2.5 text-sm",
          open ? "bg-subtle text-ink" : "text-muted",
        )}
      >
        {icon}
        {label}
      </button>
      <Dlg open={open} onClose={() => setOpen(false)} />
    </>
  );
}

/** 顶栏的“隧道”按钮；有隧道在运行时显示“已连接/总数”，有失败或正在重连的隧道时标黄。 */
function TunnelsButton() {
  const { t } = useI18n();
  const { tunnels, dialog, openDialog } = useTunnels();
  const running = tunnels.filter((x) => isTunnelActive(x.status.state)).length;
  const connected = tunnels.filter((x) => x.status.state === "connected").length;
  const problem = tunnels.some((x) => x.status.state === "failed" || x.status.state === "reconnecting");
  return (
    <>
      <button
        onClick={() => openDialog()}
        className={cx(
          "inline-flex items-center transition-colors hover:bg-subtle hover:text-ink",
          isMac ? "h-6 gap-1 rounded-md px-1.5 text-xs" : "h-8 gap-1.5 rounded-lg px-2.5 text-sm",
          dialog.open ? "bg-subtle text-ink" : "text-muted",
        )}
      >
        <Cable size={isMac ? 13 : 15} />
        {t("tunnel.title")}
        {running > 0 && (
          <span
            title={t("tunnel.badgeTitle", { connected, total: tunnels.length })}
            className={cx(
              "rounded-full px-1.5 text-[11px] leading-4 font-medium tabular-nums",
              problem ? "bg-amber-500/15 text-amber-600 dark:text-amber-400" : "bg-emerald-500/12 text-emerald-600 dark:text-emerald-400",
            )}
          >
            {connected}/{tunnels.length}
          </span>
        )}
      </button>
      <TunnelsDialog />
    </>
  );
}

/**
 * 窗口顶栏，同时作为拖动区域（data-tauri-drag-region="deep" 让非按钮区域都能拖动和双击缩放）：
 * - macOS：左侧留给系统红绿灯按钮，中间显示窗口标题（设置页点击回到终端），右侧是设置；
 *   密钥/用户和隧道在屏幕顶部菜单栏；
 * - Windows / Linux：左侧是名称（点击回到终端）、密钥/用户和隧道，右侧是设置和 Windows 的窗口按钮。
 */
export default function TopBar({ view, onChange }: { view: View; onChange: (v: View) => void }) {
  const { t } = useI18n();
  const update = useUpdate().info;
  const { openDialog } = useTunnels();
  const [keysOpen, setKeysOpen] = useState(false);
  // 浏览器里没有系统菜单栏，仍用窗口里的按钮。
  const inMenuBar = isMac && isTauri();
  const settingsActive = view === "settings";
  const toggleSettings = () => onChange(settingsActive ? "terminal" : "settings");
  useEffect(() => {
    if (!inMenuBar) return;
    return events.onMenuOpen((id) => {
      if (id === "menu-keys") setKeysOpen(true);
      if (id === "menu-tunnels") openDialog();
    });
  }, [inMenuBar, openDialog]);
  const settingsLabel = settingsActive
    ? t("nav.backToTerminal")
    : update?.hasUpdate
      ? t("update.found", { version: update.latest ?? "" })
      : t("nav.settings");

  const settingsBtn = (
    <IconButton
      size={isMac ? "xs" : "md"}
      label={settingsLabel}
      onClick={toggleSettings}
      className={cx("relative", settingsActive && "bg-subtle text-ink")}
    >
      {settingsActive ? <X size={isMac ? 14 : 17} /> : <Settings size={isMac ? 14 : 17} />}
      {update?.hasUpdate && !settingsActive && (
        <span className={cx("absolute rounded-full bg-red-500", isMac ? "top-0.5 right-0.5 size-1.5" : "top-1.5 right-1.5 size-2")} />
      )}
    </IconButton>
  );

  const dialogs = (
    <div className={cx("flex items-center", isMac ? "gap-0.5" : "-ml-2 gap-1")}>
      <DialogButton icon={<KeyRound size={isMac ? 13 : 15} />} label={t("keys.title")} dialog={KeysDialog} />
      <TunnelsButton />
    </div>
  );

  if (isMac) {
    return (
      <>
        <header
          data-tauri-drag-region="deep"
          className="relative flex h-8 shrink-0 items-center justify-end border-b border-line bg-surface/60 pr-2 pl-18"
        >
          {view === "settings" ? (
            <button
              onClick={() => onChange("terminal")}
              title={t("nav.backToTerminal")}
              className="absolute left-1/2 -translate-x-1/2 rounded px-1.5 py-0.5 text-xs font-medium text-muted transition-colors hover:bg-subtle hover:text-ink"
            >
              Rain Term
            </button>
          ) : (
            <span className="pointer-events-none absolute left-1/2 -translate-x-1/2 text-xs font-medium text-muted">
              Rain Term
            </span>
          )}
          {!inMenuBar && (
            <>
              {dialogs}
              <div className="mx-1 h-3 w-px bg-line" />
            </>
          )}
          {settingsBtn}
        </header>
        {inMenuBar && (
          <>
            <KeysDialog open={keysOpen} onClose={() => setKeysOpen(false)} />
            <TunnelsDialog />
          </>
        )}
      </>
    );
  }

  return (
    <header data-tauri-drag-region="deep" className="flex h-12 shrink-0 items-center gap-5 border-b border-line bg-surface/60">
      <div className="flex items-center pl-4">
        <button
          onClick={() => onChange("terminal")}
          title={t("nav.backToTerminal")}
          className="-ml-1.5 flex h-8 items-center gap-2.5 rounded-lg px-1.5 transition-colors hover:bg-subtle"
        >
          <img src="/logo.svg" alt="" className="pointer-events-none size-6" />
          <span className="font-bold tracking-tight">Rain Term</span>
        </button>
      </div>

      {dialogs}

      <div className="flex-1 self-stretch" />

      <div className="flex items-center gap-1">{settingsBtn}</div>

      {isWindows && isTauri() ? (
        <div className="h-full">
          <WindowControls />
        </div>
      ) : (
        <div className="w-1" />
      )}
    </header>
  );
}
