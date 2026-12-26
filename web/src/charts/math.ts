import { fmtUsd } from "../api";

export const MONTHS = [
  "Jan",
  "Feb",
  "Mar",
  "Apr",
  "May",
  "Jun",
  "Jul",
  "Aug",
  "Sep",
  "Oct",
  "Nov",
  "Dec",
];

export const DAY_MS = 86_400_000;

export const CHART_COLORS = [
  "var(--wc-chart-1)",
  "var(--wc-chart-2)",
  "var(--wc-chart-3)",
  "var(--wc-chart-4)",
  "var(--wc-chart-5)",
  "var(--wc-chart-6)",
];

export function fmtShortDate(iso: string): string {
  const parts = iso.split("-");
  if (parts.length !== 3) return iso;
  const month = MONTHS[Number(parts[1]) - 1];
  const day = Number(parts[2]);
  if (!month || Number.isNaN(day)) return iso;
  return `${month} ${day}`;
}

export function fmtLongDate(iso: string): string {
  const parts = iso.split("-");
  if (parts.length !== 3) return iso;
  const year = Number(parts[0]);
  const month = MONTHS[Number(parts[1]) - 1];
  const day = Number(parts[2]);
  if (!month || Number.isNaN(day) || Number.isNaN(year)) return iso;
  return `${month} ${day}, ${year}`;
}

export function parseIsoUtcMs(iso: string): number {
  const [y, m, d] = iso.split("-").map(Number);
  return Date.UTC(y || 1970, (m || 1) - 1, d || 1);
}

export function toIsoUtc(ms: number): string {
  const dt = new Date(ms);
  const y = dt.getUTCFullYear();
  const m = String(dt.getUTCMonth() + 1).padStart(2, "0");
  const d = String(dt.getUTCDate()).padStart(2, "0");
  return `${y}-${m}-${d}`;
}

export function addDaysIso(iso: string, delta: number): string {
  return toIsoUtc(parseIsoUtcMs(iso) + delta * DAY_MS);
}

export function diffDaysIso(startIso: string, endIso: string): number {
  return Math.round((parseIsoUtcMs(endIso) - parseIsoUtcMs(startIso)) / DAY_MS);
}

export function niceUsdScale(maxVal: number): { ceiling: number; ticks: number[] } {
  if (!(maxVal > 0)) {
    return { ceiling: 100, ticks: [100, 50, 0] };
  }
  const rough = maxVal / 3;
  const mag = 10 ** Math.floor(Math.log10(rough));
  const norm = rough / mag;
  const stepNorm = norm <= 1 ? 1 : norm <= 2 ? 2 : norm <= 2.5 ? 2.5 : norm <= 5 ? 5 : 10;
  const step = stepNorm * mag;
  const ceiling = Math.ceil(maxVal / step) * step;
  const ticks: number[] = [];
  for (let v = ceiling; v > step * 0.1; v -= step) {
    ticks.push(Math.round(v * 100) / 100);
  }
  ticks.push(0);
  return { ceiling, ticks };
}

export function fmtUsdAxis(n: number): string {
  if (n === 0) return "$0";
  if (n >= 1000) {
    const k = n / 1000;
    return `$${Number.isInteger(k) ? k.toFixed(0) : k.toFixed(1)}K`;
  }
  if (n < 10) return `$${n.toFixed(2).replace(/\.00$/, "")}`;
  return `$${Math.round(n)}`;
}

export function fmtAvgLabel(n: number): string {
  if (n >= 1000) return `$${(n / 1000).toFixed(1)}K`;
  if (n >= 10) return `$${Math.round(n)}`;
  return `$${n.toFixed(0)}`;
}

export function fmtWholeUsd(n: number): string {
  return fmtUsd(Math.round(n)).replace(/\.00$/, "");
}

export function polarToCartesian(cx: number, cy: number, r: number, angleRad: number) {
  return {
    x: cx + r * Math.cos(angleRad),
    y: cy + r * Math.sin(angleRad),
  };
}

export function arcPath(
  cx: number,
  cy: number,
  rInner: number,
  rOuter: number,
  startAngle: number,
  endAngle: number,
): string {
  const sweep = endAngle - startAngle;
  if (sweep <= 0.0001) return "";
  // Clamp full circles slightly so SVG arc does not collapse onto a single point.
  const end = sweep >= Math.PI * 2 - 0.0001 ? startAngle + Math.PI * 2 - 0.0005 : endAngle;
  const large = end - startAngle > Math.PI ? 1 : 0;
  const p1 = polarToCartesian(cx, cy, rOuter, startAngle);
  const p2 = polarToCartesian(cx, cy, rOuter, end);
  const p3 = polarToCartesian(cx, cy, rInner, end);
  const p4 = polarToCartesian(cx, cy, rInner, startAngle);
  return [
    `M ${p1.x.toFixed(2)} ${p1.y.toFixed(2)}`,
    `A ${rOuter} ${rOuter} 0 ${large} 1 ${p2.x.toFixed(2)} ${p2.y.toFixed(2)}`,
    `L ${p3.x.toFixed(2)} ${p3.y.toFixed(2)}`,
    `A ${rInner} ${rInner} 0 ${large} 0 ${p4.x.toFixed(2)} ${p4.y.toFixed(2)}`,
    "Z",
  ].join(" ");
}

export function shortLabel(text: string, maxLen: number): string {
  if (text.length <= maxLen) return text;
  return `${text.slice(0, Math.max(3, maxLen - 1))}…`;
}

export interface LayoutRect<T> {
  x: number;
  y: number;
  w: number;
  h: number;
  item: T;
  rank: number;
}

export function layoutSquarified<T extends { value: number }>(
  items: T[],
  bx: number,
  by: number,
  width: number,
  height: number,
): LayoutRect<T>[] {
  const valid = items
    .map((item, rank) => ({ item, rank }))
    .filter((x) => x.item.value > 0)
    .sort((a, b) => b.item.value - a.item.value);
  const total = valid.reduce((acc, x) => acc + x.item.value, 0);
  if (total <= 0 || valid.length === 0 || width <= 0.5 || height <= 0.5) return [];

  const rects: LayoutRect<T>[] = [];
  let x = bx;
  let y = by;
  let w = width;
  let h = height;
  let remaining = valid.map((v) => ({
    ...v,
    area: (v.item.value / total) * width * height,
  }));

  const worstRatio = (row: typeof remaining, side: number): number => {
    const sum = row.reduce((a, r) => a + r.area, 0);
    const maxA = Math.max(...row.map((r) => r.area));
    const minA = Math.min(...row.map((r) => r.area));
    const s2 = side * side;
    const sum2 = sum * sum;
    if (sum2 <= 0 || minA <= 0) return Infinity;
    return Math.max((s2 * maxA) / sum2, sum2 / (s2 * minA));
  };

  while (remaining.length > 0 && w > 0.5 && h > 0.5) {
    const horizontal = w >= h;
    const side = horizontal ? h : w;
    const row: typeof remaining = [];
    let best = Infinity;
    let idx = 0;
    while (idx < remaining.length) {
      row.push(remaining[idx]);
      const ratio = worstRatio(row, side);
      if (ratio <= best) {
        best = ratio;
        idx++;
      } else {
        row.pop();
        break;
      }
    }
    if (row.length === 0) break;
    const rowSum = row.reduce((a, r) => a + r.area, 0);
    const thickness = side > 0 ? rowSum / side : 0;
    let offset = 0;
    for (const r of row) {
      const length = thickness > 0 ? r.area / thickness : 0;
      if (horizontal) {
        rects.push({ x, y: y + offset, w: thickness, h: length, item: r.item, rank: r.rank });
      } else {
        rects.push({ x: x + offset, y, w: length, h: thickness, item: r.item, rank: r.rank });
      }
      offset += length;
    }
    if (horizontal) {
      x += thickness;
      w -= thickness;
    } else {
      y += thickness;
      h -= thickness;
    }
    remaining = remaining.slice(row.length);
  }
  return rects;
}

export function niceTokCeiling(maxVal: number): { ceiling: number; ticks: number[] } {
  if (!(maxVal > 0)) return { ceiling: 1000, ticks: [1000, 500, 0] };
  const rough = maxVal / 2;
  const mag = 10 ** Math.floor(Math.log10(rough));
  const norm = rough / mag;
  const stepNorm = norm <= 1 ? 1 : norm <= 2 ? 2 : norm <= 2.5 ? 2.5 : norm <= 5 ? 5 : 10;
  const step = stepNorm * mag;
  const ceiling = Math.ceil(maxVal / step) * step;
  const ticks: number[] = [];
  for (let v = ceiling; v > step * 0.1; v -= step) ticks.push(Math.round(v));
  ticks.push(0);
  return { ceiling, ticks };
}

export function logTicks(
  minVal: number,
  maxVal: number,
): { minPow: number; maxPow: number; ticks: number[] } {
  const safeMin = Math.max(minVal, 0.01);
  const safeMax = Math.max(maxVal, safeMin * 10);
  const minPow = Math.floor(Math.log10(safeMin));
  const maxPow = Math.max(minPow + 1, Math.ceil(Math.log10(safeMax)));
  const ticks: number[] = [];
  for (let p = minPow; p <= maxPow; p++) ticks.push(10 ** p);
  return { minPow, maxPow, ticks };
}

export function fmtCompactCount(n: number): string {
  if (n >= 1000) return `${n / 1000}K`;
  return String(n);
}

export function fmtCompactUsd(n: number): string {
  if (n >= 1000) return `$${n / 1000}K`;
  if (n < 1) return `$${n.toFixed(n < 0.1 ? 2 : 1)}`;
  return `$${n}`;
}

export interface LabelBox {
  x: number;
  y: number;
  w: number;
  h: number;
}

export interface LabelPlacement {
  x: number;
  y: number;
  anchor: "start" | "end";
  box: LabelBox;
}

export function boxesOverlap(a: LabelBox, b: LabelBox, pad = 3): boolean {
  return !(
    a.x + a.w + pad < b.x ||
    a.x > b.x + b.w + pad ||
    a.y + a.h + pad < b.y ||
    a.y > b.y + b.h + pad
  );
}

export function chooseLabelPlacement(
  cx: number,
  cy: number,
  text: string,
  bounds: { left: number; right: number; top: number; bottom: number },
  placed: LabelBox[],
  dots: LabelBox[],
  strictDots = true,
): LabelPlacement | null {
  const w = text.length * 6.8 + 8;
  const h = 14;
  const candidates: { x: number; y: number; anchor: "start" | "end"; bx: number; by: number }[] = [
    { x: cx + 10, y: cy + 4, anchor: "start", bx: cx + 8, by: cy - 8 },
    { x: cx - 10, y: cy + 4, anchor: "end", bx: cx - 8 - w, by: cy - 8 },
    { x: cx + 8, y: cy + 20, anchor: "start", bx: cx + 6, by: cy + 8 },
    { x: cx - 8, y: cy + 20, anchor: "end", bx: cx - 6 - w, by: cy + 8 },
    { x: cx + 8, y: cy - 11, anchor: "start", bx: cx + 6, by: cy - 23 },
    { x: cx - 8, y: cy - 11, anchor: "end", bx: cx - 6 - w, by: cy - 23 },
  ];

  const inBounds = (box: LabelBox) =>
    box.x >= bounds.left &&
    box.x + box.w <= bounds.right &&
    box.y >= bounds.top &&
    box.y + box.h <= bounds.bottom;

  // Prefer placements that stay inside the frame and clear both labels and dots.
  for (const c of candidates) {
    const box = { x: c.bx, y: c.by, w, h };
    if (
      inBounds(box) &&
      !placed.some((b) => boxesOverlap(box, b)) &&
      !dots.some((d) => boxesOverlap(box, d, 2))
    ) {
      return { x: c.x, y: c.y, anchor: c.anchor, box };
    }
  }
  if (!strictDots) {
    for (const c of candidates) {
      const box = { x: c.bx, y: c.by, w, h };
      if (inBounds(box) && !placed.some((b) => boxesOverlap(box, b))) {
        return { x: c.x, y: c.y, anchor: c.anchor, box };
      }
    }
  }
  return null;
}

export function sanitizeSvgId(raw: string): string {
  return raw.replace(/[^a-zA-Z0-9_-]/g, "");
}

export type BoxLabel =
  | { direction: "across"; lines: string[]; sub: string | null }
  | { direction: "down"; text: string; sub: string | null };

// Averages for the 13px and 11.5px label styles in charts.css.
const LABEL_CHAR_W = 6.6;
const LABEL_SUB_CHAR_W = 6.2;
const LABEL_PAD = 14;

function wrapInTwo(text: string, maxLen: number): string[] {
  // A name this short reads better turned down the box than split in two.
  if (text.length <= Math.max(maxLen, 8)) return [text];
  // Break after a space or hyphen so the pieces still join back into the full name.
  const at = Math.max(text.lastIndexOf(" ", maxLen), text.lastIndexOf("-", maxLen - 1) + 1);
  if (at <= 0) return [text];
  return [text.slice(0, at).trimEnd(), text.slice(at).trimStart()];
}

/**
 * Pick the label that fits a box: across it, or down it when the box is tall and narrow.
 * `subs` lists the second line from longest to shortest. Returns null when no name would be readable.
 */
export function fitBoxLabel(
  label: string,
  subs: string[],
  width: number,
  height: number,
): BoxLabel | null {
  const across = Math.floor((width - LABEL_PAD) / LABEL_CHAR_W);
  const down = Math.floor((height - LABEL_PAD) / LABEL_CHAR_W);
  const lines = height >= 60 ? wrapInTwo(label, across) : [label];
  const fitsAcross = height >= 18 && lines.every((l) => l.length <= across);

  if (!fitsAcross && width >= 20 && height > width && down >= Math.min(label.length, 8)) {
    const sub = subs.find((s) => label.length + s.length + 2 <= down) ?? null;
    return { direction: "down", text: shortLabel(label, down), sub };
  }
  if (height < 18 || (!fitsAcross && across < 7)) return null;
  const subRoom = height >= 26 + lines.length * 17;
  const sub = subRoom
    ? subs.find((s) => s.length * LABEL_SUB_CHAR_W <= width - LABEL_PAD) ?? null
    : null;
  return { direction: "across", lines: lines.map((l) => shortLabel(l, across)), sub };
}

/**
 * Lay out boxes and combine the smallest ones until every box can carry its label.
 * When no combination labels everything, the one that leaves the fewest unlabeled wins.
 */
export function layoutLabeled<T extends { value: number }>(
  items: T[],
  bx: number,
  by: number,
  width: number,
  height: number,
  combine: (smallest: T[]) => T,
  hasLabel: (rect: LayoutRect<T>) => boolean,
  maxBoxes = 24,
): LayoutRect<T>[] {
  const sorted = items.filter((i) => i.value > 0).sort((a, b) => b.value - a.value);
  let best: LayoutRect<T>[] = [];
  let bestUnlabeled = Infinity;
  for (let kept = sorted.length; kept >= 1; kept--) {
    if (kept === sorted.length - 1 || (kept < sorted.length ? kept + 1 : kept) > maxBoxes) continue;
    const boxes =
      kept === sorted.length ? sorted : [...sorted.slice(0, kept), combine(sorted.slice(kept))];
    const rects = layoutSquarified(boxes, bx, by, width, height);
    const unlabeled = boxes.length - rects.filter(hasLabel).length;
    if (unlabeled < bestUnlabeled) {
      best = rects;
      bestUnlabeled = unlabeled;
    }
    if (unlabeled === 0) break;
  }
  return best;
}
