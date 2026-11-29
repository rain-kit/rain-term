// 断开后按回车重新连接，终端、远程桌面和 SFTP 侧栏共用的判断。

/** 单独按下的回车：没有修饰键，不是按住不放的重复，不在输入法组字中，页面上也没有打开的对话框。 */
export function isReconnectEnter(e: KeyboardEvent) {
  return (
    e.key === "Enter" &&
    !e.ctrlKey &&
    !e.altKey &&
    !e.shiftKey &&
    !e.metaKey &&
    !e.repeat &&
    !e.isComposing &&
    e.keyCode !== 229 &&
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
