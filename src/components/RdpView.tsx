import { isTauri } from "@tauri-apps/api/core";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { readText, writeText } from "@tauri-apps/plugin-clipboard-manager";
import { LoaderCircle, Maximize, Minimize, RotateCw, Unplug } from "lucide-react";
import { memo, useEffect, useRef, useState, type MouseEvent as ReactMouseEvent, type KeyboardEvent as ReactKeyboardEvent } from "react";
import { directFix, errorMessage, rdpApi, sftpApi, type DirectFix } from "../lib/api";
import { devTimer } from "../lib/devTimer";
import { formatResolution, isMac } from "../lib/format";
import { useI18n } from "../lib/i18n";
import { inSftpPanel, isEditable, isReconnectEnter } from "../lib/reconnectKey";
import { InputQueue, Keyboard, settled, splitWheel } from "../lib/rdpInput";
import { useToast } from "../lib/store";
import { usePageVisible } from "../lib/visible";
import type { RdpInput, RdpNotice, RdpRemoteFiles, RdpTransfer } from "../lib/types";
import RdpFiles, { transferActive, type RdpShare } from "./RdpFiles";
import { ConnStatus } from "./StatusBar";
import { Button, cx, IconButton } from "./ui";
import UseDirectButton from "./UseDirectButton";

export type RdpStatus = "connecting" | "connected" | "closed";

/** 与 src-tauri/src/core/rdp/session.rs 的 MSG_* 一致。 */
const MSG_POINTER = 2;
const MSG_POINTER_DEFAULT = 3;
const MSG_POINTER_HIDDEN = 4;

/** 标签大小停止变化这么久后再请求新的分辨率，拖动窗口时不会频繁切换。 */
const RESIZE_DELAY = 500;
/** 浏览器滚一格约 100 像素，RDP 一格是 120。 */
const WHEEL_RATIO = 1.2;
const FALLBACK_SIZE = { w: 1920, h: 1080 };
/** 和 SFTP 共用上次下载到的文件夹。 */
const DOWNLOAD_DIR_KEY = "sftp.downloadDir";
/** 取帧耗时包含画面没有变化时的等待，画面持续变化时才能反映传输耗时。 */
const fetchTimer = devTimer("RDP 取帧");
const drawTimer = devTimer("RDP 绘制");

/** Ctrl+V、Shift+Insert，macOS 上 ⌘ 当作 Ctrl。 */
const isPaste = (e: ReactKeyboardEvent) =>
  (e.code === "KeyV" && (e.ctrlKey || (isMac && e.metaKey))) || (e.code === "Insert" && e.shiftKey && !e.ctrlKey);

const dpr = () => window.devicePixelRatio || 1;
const clamp = (v: number, min: number, max: number) => Math.min(max, Math.max(min, v));

/** 元素的物理像素大小，标签隐藏时为 null。 */
function physicalSize(el: HTMLElement) {
  const w = Math.round(el.clientWidth * dpr());
  const h = Math.round(el.clientHeight * dpr());
  return w > 0 && h > 0 ? { w, h } : null;
}

/**
 * `[u16 画面宽][u16 画面高][u16 块数]`，每块 `[u16 x][u16 y][u16 宽][u16 高][RGBA]`，均为小端。
 * 画面大小变了先调整 canvas，返回是否调整过。
 */
function drawFrame(c: HTMLCanvasElement, ctx: CanvasRenderingContext2D, d: Uint8Array<ArrayBuffer>) {
  const dv = new DataView(d.buffer, d.byteOffset, d.byteLength);
  const [width, height, count] = [0, 2, 4].map((k) => dv.getUint16(k, true));
  const resized = c.width !== width || c.height !== height;
  if (resized) {
    c.width = width;
    c.height = height;
  }
  let off = 6;
  for (let i = 0; i < count; i++) {
    const [x, y, w, h] = [0, 2, 4, 6].map((k) => dv.getUint16(off + k, true));
    off += 8;
    const len = w * h * 4;
    if (w && h) ctx.putImageData(new ImageData(new Uint8ClampedArray(d.buffer, d.byteOffset + off, len), w, h), x, y);
    off += len;
  }
  return resized;
}

/** `[2][u16 宽][u16 高][u16 热点 x][u16 热点 y][RGBA]` 转成 CSS cursor。 */
function pointerCursor(d: Uint8Array<ArrayBuffer>) {
  const dv = new DataView(d.buffer, d.byteOffset, d.byteLength);
  const [w, h, hx, hy] = [1, 3, 5, 7].map((k) => dv.getUint16(k, true));
  if (!w || !h) return "none";
  const c = document.createElement("canvas");
  c.width = w;
  c.height = h;
  c.getContext("2d")!.putImageData(new ImageData(new Uint8ClampedArray(d.buffer, d.byteOffset + 9, w * h * 4), w, h), 0, 0);
  return `url(${c.toDataURL()}) ${hx} ${hy}, default`;
}

/** 一个远程桌面标签：canvas 显示画面，把键盘、鼠标和剪贴板转给后端，断开后可以重新连接。 */
function RdpView({
  connId,
  name,
  active,
  fit,
  clipboard,
  shareDir,
  onStatus,
}: {
  connId: string;
  name: string;
  active: boolean;
  /** 分辨率跟随标签大小。 */
  fit: boolean;
  /** 和远程桌面共享文本剪贴板，也用于复制粘贴传文件。 */
  clipboard: boolean;
  /** 共享给远程桌面的本机文件夹，为空时不共享。 */
  shareDir: string;
  onStatus: (s: RdpStatus) => void;
}) {
  const { t, tm } = useI18n();
  const toast = useToast();
  const box = useRef<HTMLDivElement>(null);
  const canvas = useRef<HTMLCanvasElement>(null);
  const session = useRef<string | null>(null);
  /** 每次连接加一，旧连接迟到的消息据此丢弃。 */
  const gen = useRef(0);
  const [queue] = useState(
    () =>
      new InputQueue(
        async (batch) => session.current && rdpApi.input(session.current, batch),
        async () => session.current && rdpApi.releaseAll(session.current),
      ),
  );
  const [keyboard] = useState(() => new Keyboard(isMac));
  const wheel = useRef({ v: 0, h: 0 });
  /** 最近一次和远程同步过的剪贴板文本，避免来回同步同一段内容。 */
  const lastClip = useRef<string | null>(null);
  /** 最近一次同步，远程接受 lastClip 后完成。 */
  const clipSync = useRef<Promise<void>>(Promise.resolve());
  /** 最近一次请求的分辨率；画面要等远程调整完才变，不能拿画面大小比较。 */
  const requested = useRef(FALLBACK_SIZE);
  const fitRef = useRef(fit);
  fitRef.current = fit;
  const clipboardRef = useRef(clipboard);
  clipboardRef.current = clipboard;
  const shareDirRef = useRef(shareDir);
  shareDirRef.current = shareDir;
  const onStatusRef = useRef(onStatus);
  onStatusRef.current = onStatus;
  // 标签不在前台或窗口最小化时暂停取帧；后端期间的变化会合并，恢复后补上。
  const pageVisible = usePageVisible();
  const shown = active && pageVisible;
  const shownRef = useRef(shown);
  shownRef.current = shown;
  const waiters = useRef<(() => void)[]>([]);
  const wake = () => waiters.current.splice(0).forEach((f) => f());
  const untilShown = () => (shownRef.current ? Promise.resolve() : new Promise<void>((r) => waiters.current.push(r)));

  useEffect(() => {
    if (shown) wake();
  }, [shown]);

  const [status, setStatus] = useState<{ s: RdpStatus; message?: string; fix?: DirectFix }>({ s: "connecting" });
  const [size, setSize] = useState<{ width: number; height: number } | null>(null);
  const [fullscreen, setFullscreen] = useState(false);
  /** 当前连接建立时用的共享文件夹。 */
  const [linkedDir, setLinkedDir] = useState(shareDir);
  const [share, setShare] = useState<RdpShare | null>(null);
  const [remoteFiles, setRemoteFiles] = useState<RdpRemoteFiles | null>(null);
  const [transfers, setTransfers] = useState<RdpTransfer[]>([]);
  const [dropping, setDropping] = useState(false);

  useEffect(() => onStatusRef.current(status.s), [status.s]);

  /** 进度通知和命令返回值可能先后颠倒，命令返回的只在列表里还没有时加入。 */
  const putTransfer = (x: RdpTransfer, replace = true) =>
    setTransfers((l) => {
      const i = l.findIndex((y) => y.id === x.id);
      if (i < 0) return [x, ...l];
      if (!replace) return l;
      const next = l.slice();
      next[i] = x;
      return next;
    });

  /** 按远程分辨率等比缩小到标签里，不放大。 */
  const layout = () => {
    const el = box.current;
    const c = canvas.current;
    if (!el || !c || !el.clientWidth || !el.clientHeight) return;
    const w = c.width / dpr();
    const h = c.height / dpr();
    const k = Math.min(1, el.clientWidth / w, el.clientHeight / h);
    c.style.width = `${w * k}px`;
    c.style.height = `${h * k}px`;
  };

  const send = (...events: RdpInput[]) => {
    if (session.current && events.length) queue.push(...events);
  };

  /** 失去焦点时松开所有按键，避免远程卡键；排在还没发出的按键后面。 */
  const releaseAll = () => {
    keyboard.reset();
    if (session.current) queue.releaseAll();
  };

  /** 标签大小和上次请求的分辨率不同时，请求新的分辨率。 */
  const requestSize = () => {
    const id = session.current;
    const px = box.current && physicalSize(box.current);
    if (!fitRef.current || !id || !px) return;
    if (px.w === requested.current.w && px.h === requested.current.h) return;
    requested.current = px;
    rdpApi.resize(id, px.w, px.h, Math.round(dpr() * 100)).catch(() => {});
  };

  /** 本机剪贴板有新文本时交给远程，远程接受后才完成。 */
  const syncClipboard = async () => {
    const id = session.current;
    if (!id || !clipboardRef.current) return;
    const text = await readText().catch(() => "");
    if (!text || session.current !== id) return;
    // 同样的文本可能还在等远程接受，一起等它完成。
    if (text !== lastClip.current) {
      lastClip.current = text;
      clipSync.current = rdpApi.clipboard(id, text).catch(() => {});
    }
    await clipSync.current;
  };

  /** shareDir 是这次连接要用的共享文件夹，刚改过时连接设置可能还没刷新到 props。 */
  const connect = (shareDir = shareDirRef.current) => {
    const el = box.current;
    const c = canvas.current;
    const ctx = c?.getContext("2d", { alpha: false });
    if (!el || !c || !ctx) return;
    const my = ++gen.current;
    wake();
    let ended = false;
    // 新会话的远程剪贴板里还没有本机的内容。
    lastClip.current = null;
    clipSync.current = Promise.resolve();
    queue.clear();
    keyboard.reset();
    setLinkedDir(shareDir);
    setShare(null);
    setRemoteFiles(null);
    setTransfers([]);
    // 取到一条先发起下一次取帧再画，传输和绘制同时进行，始终只有一个请求在等；会话结束或被关闭时取到 null。
    const pull = async (id: string) => {
      const fetchFrame = () => {
        const fetched = fetchTimer?.start();
        return rdpApi.frame(id).then(
          (d) => {
            fetched?.();
            return d;
          },
          () => null,
        );
      };
      const draw = (d: Uint8Array<ArrayBuffer>) => {
        const drawn = drawTimer?.start();
        const resized = drawFrame(c, ctx, d);
        drawn?.();
        if (resized) {
          layout();
          setSize({ width: c.width, height: c.height });
        }
      };
      let next = fetchFrame();
      for (;;) {
        const d = await next;
        if (!d || gen.current !== my) return;
        if (!shownRef.current) {
          draw(d);
          await untilShown();
          if (gen.current !== my) return;
          next = fetchFrame();
          continue;
        }
        next = fetchFrame();
        draw(d);
      }
    };
    const px = physicalSize(el) ?? FALLBACK_SIZE;
    requested.current = px;
    setStatus({ s: "connecting" });
    rdpApi
      .open(
        connId,
        px.w,
        px.h,
        Math.round(dpr() * 100),
        (d) => {
          if (gen.current !== my) return;
          if (d[0] === MSG_POINTER) c.style.cursor = pointerCursor(d);
          else if (d[0] === MSG_POINTER_DEFAULT) c.style.cursor = "default";
          else if (d[0] === MSG_POINTER_HIDDEN) c.style.cursor = "none";
        },
        (n: RdpNotice) => {
          if (gen.current !== my) return;
          if (n.type === "clipboard") {
            lastClip.current = n.text;
            writeText(n.text).catch(toast.error);
          } else if (n.type === "share") {
            setShare({ name: n.name, error: n.error });
          } else if (n.type === "remoteFiles") {
            setRemoteFiles(n.items ? n : null);
          } else if (n.type === "transfer") {
            putTransfer(n);
          } else {
            ended = true;
            session.current = null;
            setStatus({ s: "closed", message: n.error ? tm(n.error) : t("rdp.ended"), fix: directFix(n.error) });
            setRemoteFiles(null);
            setTransfers((l) => l.map((x) => (transferActive(x) ? { ...x, state: "failed" } : x)));
          }
        },
      )
      .then((id) => {
        if (gen.current !== my || ended) {
          if (gen.current !== my) rdpApi.close(id).catch(() => {});
          return;
        }
        session.current = id;
        pull(id);
        setStatus({ s: "connected" });
        // 连接期间标签大小可能变过。
        requestSize();
        if (document.activeElement === el) syncClipboard();
      })
      .catch((err) => {
        if (gen.current === my) setStatus({ s: "closed", message: errorMessage(err), fix: directFix(err) });
      });
  };

  const reconnect = () => {
    connect();
    box.current?.focus();
  };
  const reconnectRef = useRef(reconnect);
  reconnectRef.current = reconnect;

  // 断开后焦点不在画面上时，按回车也重新连接；画面上的回车在 onKey 里处理。
  useEffect(() => {
    if (!active || status.s !== "closed") return;
    const fn = (e: KeyboardEvent) => {
      if (e.defaultPrevented || !isReconnectEnter(e) || isEditable(e.target) || inSftpPanel(e.target)) return;
      e.preventDefault();
      reconnectRef.current();
    };
    window.addEventListener("keydown", fn);
    return () => window.removeEventListener("keydown", fn);
  }, [active, status.s]);

  const toggleFullscreen = (on = !fullscreen) => {
    setFullscreen(on);
    getCurrentWindow()
      .setFullscreen(on)
      .catch(() => {});
    requestAnimationFrame(() => box.current?.focus());
  };

  // 创建会话，标签关闭时释放。
  useEffect(() => {
    const el = box.current!;
    let timer: number | undefined;
    const ro = new ResizeObserver(() => {
      layout();
      if (!fitRef.current) return;
      clearTimeout(timer);
      timer = window.setTimeout(requestSize, RESIZE_DELAY);
    });
    ro.observe(el);
    connect();
    return () => {
      gen.current++;
      wake();
      ro.disconnect();
      clearTimeout(timer);
      if (session.current) rdpApi.close(session.current).catch(() => {});
      session.current = null;
    };
  }, [connId]);

  // 关闭标签时退出全屏。
  useEffect(() => {
    if (!fullscreen) return;
    return () => {
      getCurrentWindow()
        .setFullscreen(false)
        .catch(() => {});
    };
  }, [fullscreen]);

  // 切换到这个标签时聚焦；切走时松开所有按键，避免远程卡键。
  useEffect(() => {
    if (!active) {
      releaseAll();
      return;
    }
    const id = requestAnimationFrame(() => {
      layout();
      box.current?.focus();
    });
    return () => cancelAnimationFrame(id);
  }, [active]);

  const pos = (e: { clientX: number; clientY: number }) => {
    const c = canvas.current!;
    const r = c.getBoundingClientRect();
    if (!r.width || !r.height) return null;
    return {
      x: clamp(Math.floor(((e.clientX - r.left) * c.width) / r.width), 0, c.width - 1),
      y: clamp(Math.floor(((e.clientY - r.top) * c.height) / r.height), 0, c.height - 1),
    };
  };

  const move = (e: { clientX: number; clientY: number }) => {
    const p = pos(e);
    if (p) send({ t: "move", ...p });
  };

  const onButton = (e: ReactMouseEvent, down: boolean) => {
    e.preventDefault();
    if (down) box.current?.focus();
    move(e);
    send({ t: "button", button: e.button, down });
  };

  const onKey = (e: ReactKeyboardEvent, down: boolean) => {
    // 断开提示里打开的对话框不在画面里，但按键会沿组件树冒泡到这里，留给对话框处理。
    if (!box.current?.contains(e.target as Node)) return;
    const fullscreenKey = down && e.ctrlKey && e.altKey && e.code === "Enter";
    // 会话已经结束，回车不发给远程，改为重新连接；焦点在按钮上时由按钮响应。
    if (status.s === "closed" && !fullscreenKey) {
      if (e.target !== box.current) {
        if (e.key === "Enter") e.stopPropagation();
        return;
      }
      // Tab 用来移到按钮上，其他按键（如 F5）不触发浏览器的默认操作。
      if (e.key !== "Tab") e.preventDefault();
      if (down && isReconnectEnter(e.nativeEvent)) reconnect();
      return;
    }
    e.preventDefault();
    e.stopPropagation();
    if (fullscreenKey) {
      toggleFullscreen();
      return;
    }
    // 获得焦点时的同步可能还没完成，或者剪贴板是在焦点没离开时变的；粘贴键排在同步之后，否则远程粘贴出旧内容。
    if (down && isPaste(e) && session.current) queue.hold(syncClipboard());
    send(...keyboard.events(e.nativeEvent, down));
  };

  const tapWin = () => {
    send({ t: "key", code: "MetaLeft", down: true }, { t: "key", code: "MetaLeft", down: false });
    box.current?.focus();
  };

  const ctrlAltDel = () => {
    if (session.current) rdpApi.ctrlAltDel(session.current).catch(toast.error);
    box.current?.focus();
  };

  const connected = status.s === "connected";

  const upload = async (paths: string[]) => {
    const id = session.current;
    if (!id || !paths.length) return;
    try {
      // 本机剪贴板里还没同步的文本先交给远程，否则获得焦点时的同步会顶掉刚放上去的文件。
      await settled(syncClipboard());
      if (session.current !== id) return;
      const r = await rdpApi.upload(id, paths);
      putTransfer(r.transfer, false);
      toast.info(t("rdp.files.uploadReady"));
      if (r.skipped) toast.info(t("rdp.files.skipped", { count: r.skipped }));
    } catch (e) {
      toast.error(e);
    }
  };
  const uploadRef = useRef(upload);
  uploadRef.current = upload;
  const canDropRef = useRef(false);
  canDropRef.current = connected && clipboard;

  // 从系统拖入文件放到远程剪贴板；只有正在显示的远程桌面响应。
  useEffect(() => {
    if (!active || !isTauri()) return;
    const inside = ({ x, y }: { x: number; y: number }) => {
      const r = box.current?.getBoundingClientRect();
      const [px, py] = [x / devicePixelRatio, y / devicePixelRatio];
      return !!r && px >= r.left && px <= r.right && py >= r.top && py <= r.bottom;
    };
    let un: (() => void) | undefined;
    let cancelled = false;
    getCurrentWebview()
      .onDragDropEvent(({ payload: p }) => {
        if (p.type === "leave") setDropping(false);
        else if (p.type === "enter" || p.type === "over") setDropping(canDropRef.current && inside(p.position));
        else if (p.type === "drop") {
          setDropping(false);
          if (canDropRef.current && p.paths.length && inside(p.position)) uploadRef.current(p.paths);
        }
      })
      .then((u) => {
        if (cancelled) u();
        else un = u;
      });
    return () => {
      cancelled = true;
      un?.();
      setDropping(false);
    };
  }, [active]);

  const uploadFiles = async () => {
    try {
      await upload(await sftpApi.pickUploadFiles());
    } catch (e) {
      toast.error(e);
    }
  };

  const uploadFolder = async () => {
    try {
      const dir = await rdpApi.pickUploadDir();
      if (dir) await upload([dir]);
    } catch (e) {
      toast.error(e);
    }
  };

  const download = async () => {
    const id = session.current;
    if (!id) return;
    try {
      const dir = await sftpApi.pickDownloadDir(localStorage.getItem(DOWNLOAD_DIR_KEY) ?? undefined);
      if (!dir || session.current !== id) return;
      localStorage.setItem(DOWNLOAD_DIR_KEY, dir);
      putTransfer(await rdpApi.download(id, dir), false);
    } catch (e) {
      toast.error(e);
    }
  };

  const cancelTransfer = (transfer: number) => {
    if (session.current) rdpApi.cancelTransfer(session.current, transfer).catch(toast.error);
  };

  const openDir = (dir: string) => {
    rdpApi.openDir(dir).catch(toast.error);
  };

  /** 共享文件夹在连接时挂上：连接中且没有进行中的传输时立即重新连接，否则下次连接生效。 */
  const applyShare = async (dir: string) => {
    try {
      await rdpApi.setShareDir(connId, dir);
    } catch (e) {
      toast.error(e);
      return;
    }
    if (!connected) return;
    if (transfers.some(transferActive)) {
      toast.info(t("rdp.files.sharePending"));
      return;
    }
    toast.info(t(dir ? "rdp.files.reconnectShare" : "rdp.files.reconnectUnshare"));
    if (session.current) rdpApi.close(session.current).catch(() => {});
    session.current = null;
    connect(dir);
  };

  const chooseShare = async () => {
    try {
      const dir = await rdpApi.pickShareDir(shareDir || undefined);
      if (dir) await applyShare(dir);
    } catch (e) {
      toast.error(e);
    }
  };

  return (
    <div className={cx("flex min-h-0 flex-1 flex-col bg-zinc-900", fullscreen && "fixed inset-0 z-40")}>
      <div className="flex h-8 shrink-0 items-center gap-1 border-b border-line bg-surface px-2">
        <Button size="sm" variant="ghost" disabled={!connected} onClick={ctrlAltDel}>
          Ctrl+Alt+Del
        </Button>
        <Button size="sm" variant="ghost" disabled={!connected} title={t("rdp.winHint")} onClick={tapWin}>
          Win
        </Button>
        <span className="flex-1" />
        <RdpFiles
          connected={connected}
          clipboard={clipboard}
          shareDir={shareDir}
          linkedDir={linkedDir}
          share={share}
          remote={remoteFiles}
          transfers={transfers}
          onChooseShare={chooseShare}
          onStopShare={() => applyShare("")}
          onOpenDir={openDir}
          onUploadFiles={uploadFiles}
          onUploadFolder={uploadFolder}
          onDownload={download}
          onCancel={cancelTransfer}
          onClear={() => setTransfers((l) => l.filter(transferActive))}
        />
        <IconButton
          label={t(fullscreen ? "rdp.exitFullscreen" : "rdp.fullscreen")}
          size="sm"
          onClick={() => toggleFullscreen()}
        >
          {fullscreen ? <Minimize size={15} /> : <Maximize size={15} />}
        </IconButton>
      </div>
      <div
        ref={box}
        tabIndex={0}
        className="relative flex min-h-0 flex-1 items-center justify-center overflow-hidden outline-none"
        onKeyDown={(e) => onKey(e, true)}
        onKeyUp={(e) => onKey(e, false)}
        onFocus={syncClipboard}
        onBlur={releaseAll}
        onContextMenu={(e) => {
          e.preventDefault();
          e.stopPropagation();
        }}
      >
        <canvas
          ref={canvas}
          width={0}
          height={0}
          className={cx(!size && "invisible")}
          onPointerDown={(e) => e.currentTarget.setPointerCapture(e.pointerId)}
          onPointerMove={move}
          onMouseDown={(e) => onButton(e, true)}
          onMouseUp={(e) => onButton(e, false)}
          onWheel={(e) => {
            const k = (e.deltaMode === 1 ? 40 : e.deltaMode === 2 ? 800 : 1) * WHEEL_RATIO;
            const w = wheel.current;
            w.v -= e.deltaY * k;
            w.h += e.deltaX * k;
            const out: RdpInput[] = [];
            for (const vertical of [true, false]) {
              const key = vertical ? "v" : "h";
              const { units, rest } = splitWheel(w[key]);
              w[key] = rest;
              out.push(...units.map((n): RdpInput => ({ t: "wheel", vertical, units: n })));
            }
            send(...out);
          }}
        />
        {dropping && (
          <div className="pointer-events-none absolute inset-3 flex items-center justify-center rounded-xl border-2 border-dashed border-accent bg-accent/10 text-sm text-zinc-100">
            <span className="rounded-lg bg-black/60 px-3 py-1.5">{t("rdp.files.drop")}</span>
          </div>
        )}
        {status.s !== "connected" && (
          <div className="absolute inset-0 flex flex-col items-center justify-center gap-3 bg-black/50 px-6 text-center text-sm text-zinc-200">
            {status.s === "connecting" ? (
              <>
                <LoaderCircle size={22} className="animate-spin" />
                {t("rdp.connecting", { name })}
              </>
            ) : (
              <>
                <div className="max-w-lg break-words">{status.message}</div>
                <div className="flex gap-2">
                  {status.fix && (
                    <UseDirectButton
                      fix={status.fix}
                      onDone={reconnect}
                      trigger={(open) => (
                        <Button variant="primary" icon={<Unplug size={14} />} onClick={open}>
                          {t("conn.useDirect")}
                        </Button>
                      )}
                    />
                  )}
                  <Button variant={status.fix ? "secondary" : "primary"} icon={<RotateCw size={14} />} onClick={reconnect}>
                    {t("terminal.reconnect")}
                  </Button>
                </div>
              </>
            )}
          </div>
        )}
      </div>

      {active && (
        <ConnStatus
          status={status.s}
          name={name}
          connectingText={t("rdp.connecting", { name })}
          message={status.message}
          fix={status.fix}
          extra={size && formatResolution(size.width, size.height)}
          onReconnect={reconnect}
        />
      )}
    </div>
  );
}

export default memo(RdpView);
