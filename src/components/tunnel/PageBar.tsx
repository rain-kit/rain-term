import type { ReactNode } from "react";

/** 隧道窗口每页顶部的一行：左边是切换页面的 nav，右边是当前页的操作。 */
export default function PageBar({ nav, children }: { nav: ReactNode; children?: ReactNode }) {
  return (
    <div className="flex shrink-0 flex-wrap items-center gap-2">
      {nav}
      <span className="flex-1" />
      {children}
    </div>
  );
}
