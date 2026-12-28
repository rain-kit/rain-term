// 回车键的判断；断开后按回车重新连接的部分由终端、远程桌面和 SFTP 侧栏共用。

/**
 * 真正按下的回车，不是输入法用来上屏的那一下。
 * macOS 上组字刚结束时那次回车的 isComposing 已经是 false，只能从 keyCode 229 看出来。
 */
export function isEnter(e: KeyboardEvent | { nativeEvent: KeyboardEvent }) {
  const k = "nativeEvent" in e ? e.nativeEvent : e;
  return k.key === "Enter" && !k.isComposing && k.keyCode !== 229;
}

/** 控件上的回车交给控件；不能在这里排除 textarea，xterm 自己也用它接收按键。 */
const enterControls = 'button, a[href], summary, [role="button"], [role="link"], [role="menu"], [role^="menuitem"]';

/** 单独按下的回车：没有修饰键，不是按住不放的重复，不在输入法组字中，页面上也没有打开的对话框。 */
export function isReconnectEnter(e: KeyboardEvent) {
  return (
    isEnter(e) &&
    !e.ctrlKey &&
    !e.altKey &&
    !e.shiftKey &&
    !e.metaKey &&
    !e.repeat &&
    !(e.target instanceof Element && e.target.closest(enterControls)) &&
    !document.querySelector('[role="dialog"]')
  );
}

/** 输入框、文本框和可编辑区域里的回车留给它们自己。 */
export function isEditable(el: EventTarget | null) {
  return el instanceof HTMLElement && (el.isContentEditable || el.matches("input, textarea, select"));
}

/** 在 SFTP 侧栏里；侧栏用 data-panel 标出当前显示的内容。 */
export function inSftpPanel(el: EventTarget | null) {
  return el instanceof Element && el.closest('[data-panel="sftp"]') !== null;
}
