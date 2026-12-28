import { readText, writeText } from "@tauri-apps/plugin-clipboard-manager";
import { FitAddon } from "@xterm/addon-fit";
import { SearchAddon, type ISearchOptions } from "@xterm/addon-search";
import { Unicode11Addon } from "@xterm/addon-unicode11";
import { WebLinksAddon } from "@xterm/addon-web-links";
import { WebglAddon } from "@xterm/addon-webgl";
import { Terminal } from "@xterm/xterm";
import "@xterm/xterm/css/xterm.css";
import { ArrowDown, ArrowUp, CaseSensitive, ClipboardPaste, Copy, X } from "lucide-react";
import { memo, useEffect, useRef, useState } from "react";
import { directFix, errorMessage, sessionApi, settingsApi, type DirectFix } from "../lib/api";
import { clickMovesCursor } from "../lib/clickMove";
import { devTimer } from "../lib/devTimer";
import { terminalFont } from "../lib/fonts";
import { formatBytes, formatLatency } from "../lib/format";
import { useI18n } from "../lib/i18n";
import { inSftpPanel, isEditable, isEnter, isReconnectEnter } from "../lib/reconnectKey";
import { useSettings, useToast } from "../lib/store";
import { isLightScheme, terminalTheme } from "../lib/terminalThemes";
import type { SessionClosed, TerminalSettings } from "../lib/types";
import { usePageVisible } from "../lib/visible";
import { ConnStatus } from "./StatusBar";
import { Confirm, ContextMenu, cx, focusBehindDialogs, IconButton } from "./ui";

export type TermStatus = "connecting" | "connected" | "closed";

/** 处理完这么多字节输出就告诉后端一次，见 src-tauri/src/service/session.rs 的 MAX_UNACKED。 */
const ACK_BYTES = 64 * 1024;
/**
 * 标签隐藏时输出先暂存，不到这么多字节时收到就确认，同一连接上的其他标签不会被它拖住；
 * 超过后等写进终端再确认，暂存不会无限增长。
 */
const STASH_LIMIT = 8 * 1024 * 1024;
/** 切回标签时每帧最多写入这么多暂存的输出。 */
const DRAIN_SLICE = 256 * 1024;
/** 从按键发出到下一次输出写进终端的间隔。 */
const echoTimer = devTimer("终端回显");
const RESIZE_DELAY = 80;
/** 标签正在显示时测延迟的间隔，上一次有结果后才开始计时。 */
const PING_INTERVAL = 5000;
const isMac = navigator.platform.toUpperCase().includes("MAC");
/**
 * 重新连接前恢复上一个会话可能留下的状态：先关掉鼠标上报，其余交给软重置（DECSTR），
 * 包括焦点上报、方向键模式、括号粘贴、滚动区域、字符集、隐藏光标和颜色；不清屏，也不移动光标。
 */
const RESET_MODES = "\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\x1b[!p";

/** 搜索高亮，浅色和深色配色各一套，保证文字看得清。 */
const searchDecorations = (light: boolean): ISearchOptions["decorations"] =>
  light
    ? {
        matchBackground: "#fde68a",
        matchBorder: "#f59e0b",
        matchOverviewRuler: "#f59e0b",
        activeMatchBackground: "#fbbf24",
        activeMatchBorder: "#d97706",
        activeMatchColorOverviewRuler: "#d97706",
      }
    : {
        matchBackground: "#5a4a1a",
        matchBorder: "#a08a3a",
        matchOverviewRuler: "#d4a72c",
        activeMatchBackground: "#8a6a10",
        activeMatchBorder: "#f0c040",
        activeMatchColorOverviewRuler: "#f0c040",
      };

function options(s: TerminalSettings, dark: boolean) {
  return {
    fontFamily: terminalFont(s.fontFamily),
    fontSize: s.fontSize,
    scrollback: s.scrollback,
    cursorStyle: s.cursorStyle,
    theme: terminalTheme(s.colorScheme, dark),
  };
}

/** 多于一行的粘贴内容（末尾单个换行不算），返回行数；单行返回 0。 */
function multiLine(text: string) {
  const lines = text.replace(/\r\n?/g, "\n").replace(/\n$/, "").split("\n");
  return lines.length > 1 ? lines.length : 0;
}

function pasteMessage(t: ReturnType<typeof useI18n>["t"], text: string, production: boolean, name: string) {
  const lines = multiLine(text);
  if (!production) return t("terminal.pasteMessage", { lines });
  return lines ? t("terminal.pasteProdLines", { name, lines }) : t("terminal.pasteProdMessage", { name });
}

/** OSC 7 的 file://主机/路径，路径按 URL 编码；编码不合法时按原样使用。 */
function osc7Path(data: string) {
  const m = /^file:\/\/[^/]*(\/.*)$/.exec(data);
  if (!m) return null;
  try {
    return decodeURIComponent(m[1]);
  } catch {
    return m[1];
  }
}

let webglBroken = false;
/** 这么长时间里连续丢失 WEBGL_MAX_LOSSES 次上下文，就不再重建，改用 DOM 渲染。 */
const WEBGL_LOSS_WINDOW = 60_000;
const WEBGL_MAX_LOSSES = 3;
const webglLosses: number[] = [];

/**
 * 只给正在显示的终端开 WebGL：每个 WebGL 上下文占几十 MB，
 * 而且浏览器同时最多保留约 16 个，超出时最早的会丢失。
 * 上下文丢失（显卡驱动重置、睡眠唤醒）后，keep() 仍为真就在下一帧重建，否则一直停在慢得多的 DOM 渲染上。
 */
function setWebgl(xt: Terminal, gl: { current: WebglAddon | null }, on: boolean, keep: (xt: Terminal) => boolean) {
  if (!on) {
    gl.current?.dispose();
    gl.current = null;
    return;
  }
  if (gl.current || webglBroken) return;
  let addon: WebglAddon;
  try {
    addon = new WebglAddon();
    xt.loadAddon(addon);
  } catch {
    // 不支持 WebGL 时使用默认的 DOM 渲染。
    webglBroken = true;
    return;
  }
  gl.current = addon;
  addon.onContextLoss(() => {
    if (gl.current !== addon) return;
    gl.current = null;
    addon.dispose();
    const now = Date.now();
    while (webglLosses.length && now - webglLosses[0] > WEBGL_LOSS_WINDOW) webglLosses.shift();
    webglLosses.push(now);
    if (webglLosses.length >= WEBGL_MAX_LOSSES) {
      webglBroken = true;
      return;
    }
    requestAnimationFrame(() => {
      if (keep(xt)) setWebgl(xt, gl, true, keep);
    });
  });
}

/** 延迟高时换成醒目的颜色，超时（null）按最高算。 */
function latencyClass(ms: number | null) {
  if (ms === null || ms >= 300) return "text-red-500";
  if (ms >= 150) return "text-amber-600 dark:text-amber-400";
  return undefined;
}

/** 一个 SSH 终端标签：xterm 加上后端会话，断开后可以重新连接。 */
function TerminalView({
  connId,
  name,
  active,
  production,
  incognito = false,
  onStatus,
  onCwd,
  onRunner,
}: {
  connId: string;
  name: string;
  active: boolean;
  /** 生产环境：任何粘贴（包括单行）都要确认。 */
  production: boolean;
  /** 无痕模式：状态栏显示标记。 */
  incognito?: boolean;
  onStatus: (s: TermStatus) => void;
  /** shell 报告了当前目录（OSC 7 或 OSC 1337 CurrentDir）。 */
  onCwd?: (path: string) => void;
  /** 交出在终端里执行一行命令的函数，没有连接时它返回 false；终端释放时交出 null。 */
  onRunner?: (run: ((command: string) => boolean) | null) => void;
}) {
  const { t, tm } = useI18n();
  const toast = useToast();
  const { settings, dark } = useSettings();
  const box = useRef<HTMLDivElement>(null);
  const term = useRef<Terminal | null>(null);
  const fit = useRef<FitAddon | null>(null);
  const search = useRef<SearchAddon | null>(null);
  const gl = useRef<WebglAddon | null>(null);
  const activeRef = useRef(active);
  activeRef.current = active;
  /** 终端实例还在且正在显示：只有这时才重建丢失的 WebGL。 */
  const keepWebgl = (xt: Terminal) => term.current === xt && activeRef.current;
  const session = useRef<string | null>(null);
  /** 每次连接加一，旧连接迟到的消息据此丢弃。 */
  const gen = useRef(0);
  /** 重连时等当前连接的暂存输出和 xterm 写入队列都处理完再继续。 */
  const drain = useRef<((after?: () => void) => void) | null>(null);
  const echoed = useRef<(() => void) | null>(null);
  const input = useRef<{ queue: (string | Uint8Array)[]; busy: boolean }>({ queue: [], busy: false });
  const clickMoves = useRef(false);
  clickMoves.current = settings?.tools.enhance.clickMovesCursor ?? false;
  const productionRef = useRef(production);
  productionRef.current = production;
  const onStatusRef = useRef(onStatus);
  onStatusRef.current = onStatus;
  const onCwdRef = useRef(onCwd);
  onCwdRef.current = onCwd;
  const onRunnerRef = useRef(onRunner);
  onRunnerRef.current = onRunner;

  const [status, setStatus] = useState<{ s: TermStatus; message?: string; fix?: DirectFix }>({ s: "connecting" });
  const statusRef = useRef(status.s);
  statusRef.current = status.s;
  const [pasting, setPasting] = useState<string | null>(null);
  const [finding, setFinding] = useState(false);
  const [menu, setMenu] = useState<{ x: number; y: number; selected: boolean } | null>(null);
  /** 往返延迟，毫秒；undefined 是还没测到，null 是上一次超时。 */
  const [latency, setLatency] = useState<number | null>();
  const visible = usePageVisible();

  useEffect(() => onStatusRef.current(status.s), [status.s]);

  // 已连接、标签正在显示且窗口可见时定时测延迟；断开后清掉，重新连接后重新测。
  useEffect(() => {
    if (status.s !== "connected") {
      setLatency(undefined);
      return;
    }
    const id = session.current;
    if (!active || !visible || !id) return;
    let stopped = false;
    let timer: number | undefined;
    const tick = () => {
      sessionApi
        .ping(id)
        .then((ms) => !stopped && setLatency(ms), () => {})
        .finally(() => {
          if (!stopped) timer = window.setTimeout(tick, PING_INTERVAL);
        });
    };
    tick();
    return () => {
      stopped = true;
      clearTimeout(timer);
    };
  }, [status.s, active, visible]);

  // 输入按顺序逐个发送：并发的 invoke 不保证到达顺序。连续的文本合并成一次发送。
  const send = (d: string | Uint8Array) => {
    if (!session.current) return;
    if (echoTimer && !echoed.current) echoed.current = echoTimer.start();
    const q = input.current;
    const last = q.queue[q.queue.length - 1];
    if (typeof d === "string" && typeof last === "string") q.queue[q.queue.length - 1] = last + d;
    else q.queue.push(d);
    if (q.busy) return;
    q.busy = true;
    (async () => {
      while (q.queue.length) {
        const item = q.queue.shift()!;
        const id = session.current;
        if (!id) break;
        await sessionApi.write(id, item).catch(() => {});
      }
      q.queue = [];
      q.busy = false;
    })();
  };

  const closedMessage = (c: SessionClosed) => {
    if (c.error) return tm(c.error);
    if (c.exitCode !== undefined) return t("terminal.exitCode", { code: c.exitCode });
    if (c.exitSignal) return t("terminal.exitSignal", { signal: c.exitSignal });
    return t("terminal.exited");
  };

  const connect = () => {
    const xt = term.current;
    if (!xt) return;
    const my = ++gen.current;
    let sid: string | null = null;
    let ended = false;
    let done = 0;
    const processed = (n: number) => {
      done += n;
      if (done >= ACK_BYTES && sid) {
        sessionApi.ack(sid, done).catch(() => {});
        done = 0;
      }
    };
    // 隐藏期间的输出按顺序暂存；acked 表示收到时已经确认过。
    const stash: { data: Uint8Array; acked: boolean }[] = [];
    let stashed = 0;
    let draining = false;
    let afterDrain: (() => void) | undefined;
    const step = () => {
      if (gen.current !== my) return;
      // 已请求重连时，即使又切走也要继续排空旧输出。
      if ((!activeRef.current && !afterDrain) || !stash.length) {
        draining = false;
        if (afterDrain) {
          // 暂存为空时 xterm 仍可能在解析已提交的输出，等它更新屏幕模式和光标。
          xt.write("", afterDrain);
          afterDrain = undefined;
        }
        return;
      }
      let size = 0;
      let unacked = 0;
      const slice: Uint8Array[] = [];
      while (stash.length && size < DRAIN_SLICE) {
        const item = stash.shift()!;
        slice.push(item.data);
        size += item.data.length;
        if (!item.acked) unacked += item.data.length;
      }
      stashed -= size;
      slice.forEach((d, i) => xt.write(d, i < slice.length - 1 ? undefined : () => {
        processed(unacked);
        requestAnimationFrame(step);
      }));
    };
    const startDrain = (after?: () => void) => {
      if (after) afterDrain = after;
      if (draining || (!stash.length && !afterDrain)) return;
      draining = true;
      step();
    };
    drain.current = startDrain;
    setStatus({ s: "connecting" });
    sessionApi
      .open(connId, xt.cols, xt.rows, (e) => {
        if (gen.current !== my) return;
        if (e.type === "output") {
          const n = e.data.length;
          if (!activeRef.current) {
            const acked = stashed < STASH_LIMIT;
            stash.push({ data: e.data, acked });
            stashed += n;
            if (acked) processed(n);
          } else if (stash.length) {
            stash.push({ data: e.data, acked: false });
            stashed += n;
            startDrain();
          } else {
            xt.write(e.data, () => {
              processed(n);
              echoed.current?.();
              echoed.current = null;
            });
          }
          return;
        }
        if (e.type === "skipped") {
          // 后端积压超限丢掉了一段输出；提示排在原来的位置，不计入需要确认的字节数。
          const text = `\x1b[0m\r\n\x1b[90m${t("terminal.skipped", { size: formatBytes(e.bytes) })}\x1b[0m\r\n`;
          const data = new TextEncoder().encode(text);
          if (!activeRef.current || stash.length) {
            stash.push({ data, acked: true });
            stashed += data.length;
            if (activeRef.current) startDrain();
          } else {
            xt.write(data);
          }
          return;
        }
        ended = true;
        session.current = null;
        setStatus({ s: "closed", message: closedMessage(e), fix: directFix(e.error) });
      })
      .then((id) => {
        if (gen.current !== my || ended) {
          if (gen.current !== my) sessionApi.close(id).catch(() => {});
          return;
        }
        sid = id;
        session.current = id;
        if (done > 0) {
          sessionApi.ack(id, done).catch(() => {});
          done = 0;
        }
        setStatus({ s: "connected" });
        // 连接期间窗口大小可能变了。
        if (xt.cols && xt.rows) sessionApi.resize(id, xt.cols, xt.rows).catch(() => {});
      })
      .catch((err) => {
        if (gen.current === my) setStatus({ s: "closed", message: errorMessage(err), fix: directFix(err) });
      });
  };

  const reconnect = () => {
    const xt = term.current;
    if (!xt || !drain.current || statusRef.current !== "closed") return;
    const my = gen.current;
    statusRef.current = "connecting";
    setStatus({ s: "connecting" });
    if (activeRef.current) focusBehindDialogs(xt.textarea);
    drain.current(() => {
      if (gen.current !== my) return;
      // ?1049l 在普通屏幕下也会恢复保存的光标位置，只在备用屏幕（vim 等）中才发。
      const alt = xt.buffer.active.type === "alternate" ? "\x1b[?1049l" : "";
      const newline = xt.buffer.active.cursorX > 0 ? "\r\n" : "";
      xt.write(alt + RESET_MODES + newline);
      connect();
    });
  };
  const reconnectRef = useRef(reconnect);
  reconnectRef.current = reconnect;

  // 断开后焦点不在终端里时（点过状态栏、侧栏标题等），按回车也重新连接；焦点在 SFTP 侧栏里时留给侧栏。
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

  const copy = () => {
    const sel = term.current?.getSelection();
    if (sel) writeText(sel).catch(toast.error);
  };

  const paste = (text: string) => {
    if (!text || !session.current) return;
    if (productionRef.current || multiLine(text)) setPasting(text);
    else term.current?.paste(text);
  };

  const pasteClipboard = () => readText().then(paste, () => {});

  // 创建终端和会话，标签关闭时一起释放。
  useEffect(() => {
    const el = box.current!;
    const s = settings!.terminal;
    const xt = new Terminal({
      ...options(s, dark),
      allowProposedApi: true,
      cursorBlink: true,
      rightClickSelectsWord: false,
      macOptionIsMeta: true,
    });
    const fitAddon = new FitAddon();
    const searchAddon = new SearchAddon();
    xt.loadAddon(fitAddon);
    xt.loadAddon(searchAddon);
    xt.loadAddon(new Unicode11Addon());
    xt.unicode.activeVersion = "11";
    xt.loadAddon(new WebLinksAddon((_e, uri) => settingsApi.openUrl(uri).catch(toast.error)));
    xt.parser.registerOscHandler(7, (data) => {
      const p = osc7Path(data);
      if (p) onCwdRef.current?.(p);
      return true;
    });
    xt.parser.registerOscHandler(1337, (data) => {
      if (!data.startsWith("CurrentDir=")) return false;
      const p = data.slice("CurrentDir=".length);
      if (p.startsWith("/")) onCwdRef.current?.(p);
      return true;
    });
    xt.open(el);
    term.current = xt;
    setWebgl(xt, gl, activeRef.current, keepWebgl);
    fit.current = fitAddon;
    search.current = searchAddon;

    const clickMove = clickMovesCursor(xt, el, () => clickMoves.current, send);
    xt.onData((d) => {
      clickMove.cancel();
      send(d);
    });
    xt.onBinary((d) => send(Uint8Array.from(d, (c) => c.charCodeAt(0))));
    // 在这个终端里按下、还没松开的键。
    const held = new Set<string>();
    xt.textarea?.addEventListener("blur", () => held.clear());
    xt.attachCustomKeyEventHandler((e) => {
      if (e.type === "keyup") held.delete(e.code);
      if (e.type !== "keydown") return true;
      // 按住回车或 Esc 关掉粘贴确认后焦点回到终端，后面的自动重复不能发给 shell。
      if (e.repeat && !held.has(e.code)) {
        e.preventDefault();
        return false;
      }
      held.add(e.code);
      // 会话已经结束，回车写不出去；吃掉这次按键，改为重新连接。
      if (statusRef.current === "closed" && e.key === "Enter") {
        e.preventDefault();
        if (isReconnectEnter(e)) reconnectRef.current();
        return false;
      }
      const ctrlShift = e.ctrlKey && e.shiftKey && !e.altKey && !e.metaKey;
      if (ctrlShift && e.code === "KeyC") {
        e.preventDefault();
        copy();
        return false;
      }
      if (ctrlShift && e.code === "KeyV") {
        e.preventDefault();
        pasteClipboard();
        return false;
      }
      if ((ctrlShift || (isMac && e.metaKey && !e.ctrlKey)) && e.code === "KeyF") {
        e.preventDefault();
        setFinding(true);
        return false;
      }
      return true;
    });

    let timer: number | undefined;
    xt.onResize(({ cols, rows }) => {
      clearTimeout(timer);
      timer = window.setTimeout(() => {
        if (session.current) sessionApi.resize(session.current, cols, rows).catch(() => {});
      }, RESIZE_DELAY);
    });

    // 所有粘贴（Ctrl+V 以外的快捷键、系统菜单、拖放文本）都先经过 paste 的确认。
    const onPaste = (e: ClipboardEvent) => {
      const text = e.clipboardData?.getData("text/plain");
      e.preventDefault();
      e.stopPropagation();
      if (text) paste(text);
    };
    el.addEventListener("paste", onPaste, true);

    let frame = 0;
    const ro = new ResizeObserver(() => {
      cancelAnimationFrame(frame);
      frame = requestAnimationFrame(() => {
        if (el.clientWidth > 0 && el.clientHeight > 0) fitAddon.fit();
      });
    });
    ro.observe(el);
    if (el.clientWidth > 0 && el.clientHeight > 0) fitAddon.fit();

    connect();
    onRunnerRef.current?.((command) => {
      if (!session.current) return false;
      send(command + "\r");
      xt.focus();
      return true;
    });
    return () => {
      onRunnerRef.current?.(null);
      gen.current++;
      drain.current = null;
      ro.disconnect();
      cancelAnimationFrame(frame);
      clearTimeout(timer);
      el.removeEventListener("paste", onPaste, true);
      clickMove.dispose();
      if (session.current) sessionApi.close(session.current).catch(() => {});
      session.current = null;
      term.current = null;
      setWebgl(xt, gl, false, keepWebgl);
      xt.dispose();
    };
  }, [connId]);

  // 设置或明暗主题变化时立即生效。
  useEffect(() => {
    const xt = term.current;
    if (!xt || !settings) return;
    Object.assign(xt.options, options(settings.terminal, dark));
    if (box.current && box.current.clientWidth > 0) fit.current?.fit();
  }, [settings?.terminal, dark]);

  // 切换到这个标签时开 WebGL、重新适配尺寸、写入隐藏期间的输出并聚焦；切走时释放 WebGL。
  useEffect(() => {
    if (term.current) setWebgl(term.current, gl, active, keepWebgl);
    if (!active) return;
    const id = requestAnimationFrame(() => {
      if (box.current && box.current.clientWidth > 0) fit.current?.fit();
      drain.current?.();
      focusBehindDialogs(term.current?.textarea);
    });
    return () => cancelAnimationFrame(id);
  }, [active]);

  const bg = settings ? terminalTheme(settings.terminal.colorScheme, dark).background : undefined;

  return (
    <div className="relative flex min-h-0 flex-1 flex-col">
      {/* 内边距放在外层：FitAddon 按父元素的 border-box 高度算行数，内边距加在父元素上会把最后一行挤出可见区域。 */}
      <div
        className="flex min-h-0 flex-1 flex-col py-1 pl-2"
        style={{ background: bg }}
        onContextMenu={(e) => {
          e.preventDefault();
          e.stopPropagation();
          const xt = term.current;
          // 程序自己处理鼠标时（vim 的 set mouse=a、tmux 等）右键已经发给了程序；按住 Shift 仍然弹出菜单。
          if (!xt || (xt.modes.mouseTrackingMode !== "none" && !e.shiftKey)) return;
          setMenu({ x: e.clientX, y: e.clientY, selected: xt.hasSelection() });
        }}
      >
        <div ref={box} className="min-h-0 flex-1 overflow-hidden" />
      </div>

      <ContextMenu
        at={menu}
        items={[
          {
            label: t("terminal.copy"),
            icon: <Copy size={14} />,
            disabled: !menu?.selected,
            onClick: () => {
              copy();
              term.current?.clearSelection();
            },
          },
          { label: t("terminal.paste"), icon: <ClipboardPaste size={14} />, onClick: pasteClipboard },
        ]}
        onClose={() => {
          setMenu(null);
          term.current?.focus();
        }}
      />

      {finding && (
        <SearchBar
          addon={search.current}
          light={settings ? isLightScheme(settings.terminal.colorScheme, dark) : !dark}
          onClose={() => {
            setFinding(false);
            search.current?.clearDecorations();
            term.current?.focus();
          }}
        />
      )}

      {active && (
        <ConnStatus
          status={status.s}
          name={name}
          incognito={incognito}
          connectingText={t("terminal.connecting", { name })}
          message={status.message}
          fix={status.fix}
          extra={
            latency !== undefined && (
              <span title={t("status.latencyHint")} className={latencyClass(latency)}>
                {latency === null ? t("status.latencyTimeout") : formatLatency(latency)}
              </span>
            )
          }
          onReconnect={reconnect}
        />
      )}

      <Confirm
        open={pasting !== null}
        title={t(production ? "terminal.pasteProdTitle" : "terminal.pasteTitle")}
        danger={production}
        enterConfirms={!production}
        message={
          <>
            <div>{pasteMessage(t, pasting ?? "", production, name)}</div>
            <pre className="mt-2 max-h-40 overflow-auto rounded-lg bg-subtle p-2 font-mono text-xs whitespace-pre-wrap text-ink select-text">
              {pasting?.slice(0, 2000)}
            </pre>
          </>
        }
        confirmText={t("terminal.paste")}
        onConfirm={() => pasting && term.current?.paste(pasting)}
        onClose={() => {
          setPasting(null);
          term.current?.focus();
        }}
      />
    </div>
  );
}

function SearchBar({ addon, light, onClose }: { addon: SearchAddon | null; light: boolean; onClose: () => void }) {
  const { t } = useI18n();
  const [q, setQ] = useState("");
  const [caseSensitive, setCaseSensitive] = useState(false);
  const [result, setResult] = useState<{ index: number; count: number } | null>(null);

  useEffect(() => {
    if (!addon) return;
    const sub = addon.onDidChangeResults((r) => setResult({ index: r.resultIndex, count: r.resultCount }));
    return () => sub.dispose();
  }, [addon]);

  const opts = (incremental: boolean): ISearchOptions => ({ caseSensitive, incremental, decorations: searchDecorations(light) });
  const next = () => q && addon?.findNext(q, opts(false));
  const prev = () => q && addon?.findPrevious(q, opts(false));

  useEffect(() => {
    if (!addon) return;
    if (q) addon.findNext(q, opts(true));
    else {
      addon.clearDecorations();
      setResult(null);
    }
  }, [q, caseSensitive]);

  return (
    <div className="absolute top-2 right-4 z-10 flex items-center gap-1 rounded-lg border border-line bg-surface p-1 shadow-lg">
      <input
        autoFocus
        spellCheck={false}
        value={q}
        placeholder={t("terminal.search")}
        onChange={(e) => setQ(e.target.value)}
        onKeyDown={(e) => {
          if (e.key === "Escape") onClose();
          else if (isEnter(e)) {
            e.preventDefault();
            if (e.shiftKey) prev();
            else next();
          }
        }}
        className="h-7 w-48 rounded-md bg-transparent px-2 text-[13px] text-ink outline-none placeholder:text-muted/60"
      />
      <span className="min-w-12 text-center text-xs text-muted tabular-nums">
        {q && result ? (result.count ? `${result.index + 1}/${result.count}` : t("terminal.noResults")) : ""}
      </span>
      <IconButton
        label={t("terminal.caseSensitive")}
        size="sm"
        className={cx(caseSensitive && "bg-accent/12 text-accent")}
        onClick={() => setCaseSensitive((v) => !v)}
      >
        <CaseSensitive size={16} />
      </IconButton>
      <IconButton label={t("terminal.searchPrev")} size="sm" onClick={prev}>
        <ArrowUp size={15} />
      </IconButton>
      <IconButton label={t("terminal.searchNext")} size="sm" onClick={next}>
        <ArrowDown size={15} />
      </IconButton>
      <IconButton label={t("common.close")} size="sm" onClick={onClose}>
        <X size={15} />
      </IconButton>
    </div>
  );
}

export default memo(TerminalView);
