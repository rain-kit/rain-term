import { useEffect, useRef, useState } from "react";
import { formatRate } from "../../lib/format";
import { useI18n } from "../../lib/i18n";
import { HISTORY_SIZE, useSettings } from "../../lib/store";
import type { TrafficPoint } from "../../lib/types";

// 取一个整齐的纵轴上限，避免刻度跳来跳去。
export function niceMax(v: number): number {
  const min = 1024;
  if (v <= min) return min;
  const exp = Math.pow(2, Math.ceil(Math.log2(v)));
  return exp * 0.75 >= v ? exp * 0.75 : exp;
}

/** 与 index.css 的 --color-up、--color-down 一致。 */
export const COLORS = { up: "#f59e0b", down: "#10b981" };

function withAlpha(hex: string, a: number) {
  const n = parseInt(hex.slice(1), 16);
  return `rgba(${(n >> 16) & 255}, ${(n >> 8) & 255}, ${n & 255}, ${a})`;
}

/** 画一条平滑折线，下方填充到 bottom 的渐变。 */
export function drawSeries(
  ctx: CanvasRenderingContext2D,
  pts: (readonly [number, number])[],
  color: string,
  top: number,
  bottom: number,
) {
  if (pts.length < 2) return;
  const path = new Path2D();
  path.moveTo(pts[0][0], pts[0][1]);
  for (let i = 1; i < pts.length; i++) {
    const [x0, y0] = pts[i - 1];
    const [x1, y1] = pts[i];
    const mx = (x0 + x1) / 2;
    path.bezierCurveTo(mx, y0, mx, y1, x1, y1);
  }
  const area = new Path2D(path);
  area.lineTo(pts[pts.length - 1][0], bottom);
  area.lineTo(pts[0][0], bottom);
  area.closePath();
  const grad = ctx.createLinearGradient(0, top, 0, bottom);
  grad.addColorStop(0, withAlpha(color, 0.22));
  grad.addColorStop(1, withAlpha(color, 0));
  ctx.fillStyle = grad;
  ctx.fill(area);
  ctx.strokeStyle = color;
  ctx.lineWidth = 2;
  ctx.lineJoin = "round";
  ctx.stroke(path);
}

/** 最近 90 秒的上传、下载速率折线图，高度随容器变化。 */
export default function TrafficChart({ history }: { history: TrafficPoint[] }) {
  const { dark } = useSettings();
  const { t, locale } = useI18n();
  const wrapRef = useRef<HTMLDivElement>(null);
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const [size, setSize] = useState({ w: 0, h: 0 });

  useEffect(() => {
    const el = wrapRef.current;
    if (!el) return;
    const ro = new ResizeObserver(([entry]) =>
      setSize({ w: Math.floor(entry.contentRect.width), h: Math.floor(entry.contentRect.height) }),
    );
    ro.observe(el);
    return () => ro.disconnect();
  }, []);

  useEffect(() => {
    const canvas = canvasRef.current;
    const { w, h } = size;
    if (!canvas || w === 0 || h === 0) return;
    const dpr = window.devicePixelRatio || 1;
    canvas.width = w * dpr;
    canvas.height = h * dpr;
    const ctx = canvas.getContext("2d");
    if (!ctx) return;
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    ctx.clearRect(0, 0, w, h);

    const padTop = 20;
    const padBottom = 6;
    const plotH = Math.max(0, h - padTop - padBottom);
    // 按实际采样时间定位；休眠或事件中断时，间隔不能压缩成相邻两秒。
    const span = HISTORY_SIZE * 1000;
    const end = history.at(-1)?.t ?? Date.now();
    const visible = history.filter((p) => p.t > end - span);
    const peak = visible.reduce((m, p) => Math.max(m, p.up, p.down), 0);
    const max = niceMax(peak);
    const xOf = (time: number) => w * (1 - (end - time) / span);
    const yOf = (v: number) => padTop + plotH - (Math.min(v, max) / max) * plotH;

    ctx.strokeStyle = dark ? "#2a2f39" : "#e5e7ec";
    ctx.lineWidth = 1;
    ctx.setLineDash([3, 4]);
    for (let i = 0; i <= 3; i++) {
      const y = Math.round(padTop + (plotH * i) / 3) + 0.5;
      ctx.beginPath();
      ctx.moveTo(0, y);
      ctx.lineTo(w, y);
      ctx.stroke();
    }
    ctx.setLineDash([]);
    ctx.fillStyle = dark ? "#8b93a1" : "#6b7280";
    ctx.font = `11px ${getComputedStyle(document.body).fontFamily}`;
    ctx.textBaseline = "bottom";
    ctx.fillText(formatRate(max), 2, padTop - 4);
    ctx.textAlign = "right";
    ctx.fillText(t("tunnel.chart.seconds", { count: HISTORY_SIZE }), w - 2, padTop - 4);
    ctx.textAlign = "left";

    for (const key of ["up", "down"] as const) {
      const pts = visible.map((p) => [xOf(p.t), yOf(p[key])] as const);
      drawSeries(ctx, pts, COLORS[key], padTop, padTop + plotH);
    }
  }, [history, size, dark, locale]);

  return (
    <div ref={wrapRef} className="relative h-full w-full">
      <canvas ref={canvasRef} className="absolute inset-0 block size-full" />
    </div>
  );
}
