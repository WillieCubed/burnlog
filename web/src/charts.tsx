import { useMemo, useRef, useState } from "preact/hooks";
import { fmtNum, fmtTok, fmtUsd } from "./api";

export const CHART_COLORS = [
  "var(--wc-chart-1)",
  "var(--wc-chart-2)",
  "var(--wc-chart-3)",
  "var(--wc-chart-4)",
  "var(--wc-chart-5)",
  "var(--wc-chart-6)",
];

function polarToCartesian(cx: number, cy: number, r: number, angleRad: number) {
  return {
    x: cx + r * Math.cos(angleRad),
    y: cy + r * Math.sin(angleRad),
  };
}

function arcPath(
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

function shortLabel(text: string, maxLen: number): string {
  if (text.length <= maxLen) return text;
  return `${text.slice(0, Math.max(3, maxLen - 1))}…`;
}

export interface SunburstNode {
  key: string;
  label: string;
  value: number;
  children: { key: string; label: string; value: number }[];
}

export function SunburstChart({
  orgs,
  total,
  onSelect,
}: {
  orgs: SunburstNode[];
  total: number;
  onSelect: (orgKey: string, productKey?: string) => void;
}) {
  const [hovered, setHovered] = useState<{
    id: string;
    orgKey: string;
    label: string;
    value: number;
    pct: number;
    isChild: boolean;
  } | null>(null);

  const safeTotal = Math.max(total, orgs.reduce((acc, o) => acc + o.value, 0), 1e-9);
  const cx = 132;
  const cy = 132;
  const r0 = 62;
  const r1 = 90;
  const r2 = 94;
  const r3 = 124;

  const rings = useMemo(() => {
    const startOffset = -Math.PI / 2;
    let angle = startOffset;
    const inner: {
      id: string;
      orgKey: string;
      label: string;
      value: number;
      pct: number;
      color: string;
      d: string;
    }[] = [];
    const outer: {
      id: string;
      orgKey: string;
      productKey: string;
      label: string;
      value: number;
      pct: number;
      color: string;
      d: string;
    }[] = [];

    orgs.forEach((org, oi) => {
      if (org.value <= 0) return;
      const span = (org.value / safeTotal) * Math.PI * 2;
      const color =
        org.key === "unmapped" ? "var(--wc-chart-6)" : CHART_COLORS[oi % CHART_COLORS.length];
      inner.push({
        id: `org:${org.key}`,
        orgKey: org.key,
        label: org.label,
        value: org.value,
        pct: (org.value / safeTotal) * 100,
        color,
        d: arcPath(cx, cy, r0, r1, angle, angle + span),
      });

      let cAngle = angle;
      const childTotal = org.children.reduce((acc, c) => acc + Math.max(c.value, 0), 0);
      if (childTotal > 0) {
        org.children.forEach((child) => {
          if (child.value <= 0) return;
          const cSpan = (child.value / childTotal) * span;
          if (cSpan >= 0.012) {
            outer.push({
              id: `prod:${child.key}`,
              orgKey: org.key,
              productKey: child.key,
              label: child.label,
              value: child.value,
              pct: (child.value / safeTotal) * 100,
              color,
              d: arcPath(cx, cy, r2, r3, cAngle, cAngle + cSpan),
            });
          }
          cAngle += cSpan;
        });
      }
      angle += span;
    });
    return { inner, outer };
  }, [orgs, safeTotal]);

  const activeId = hovered?.id ?? null;
  const activeOrg = hovered?.orgKey ?? null;

  return (
    <div class="sunburst-layout">
      <div class="sunburst-wrap" onMouseLeave={() => setHovered(null)}>
        <svg viewBox="0 0 264 264" class="sunburst-svg" role="img" aria-label="Spend map by org and product">
          {rings.inner.map((arc) => {
            const isDim = activeId !== null && arc.orgKey !== activeOrg;
            return (
              <path
                key={arc.id}
                d={arc.d}
                fill={arc.color}
                stroke="var(--wc-card)"
                stroke-width="2"
                class={isDim ? "sunburst-arc dim" : "sunburst-arc"}
                tabIndex={0}
                role="button"
                aria-label={`${arc.label}: ${fmtUsd(arc.value)} (${arc.pct.toFixed(1)}%)`}
                onMouseEnter={() =>
                  setHovered({
                    id: arc.id,
                    orgKey: arc.orgKey,
                    label: arc.label,
                    value: arc.value,
                    pct: arc.pct,
                    isChild: false,
                  })
                }
                onFocus={() =>
                  setHovered({
                    id: arc.id,
                    orgKey: arc.orgKey,
                    label: arc.label,
                    value: arc.value,
                    pct: arc.pct,
                    isChild: false,
                  })
                }
                onClick={() => onSelect(arc.orgKey)}
                onKeyDown={(e) => {
                  if (e.key === "Enter" || e.key === " ") {
                    e.preventDefault();
                    onSelect(arc.orgKey);
                  }
                }}
              />
            );
          })}
          {rings.outer.map((arc) => {
            const isDim =
              activeId !== null &&
              (hovered?.isChild ? arc.id !== activeId : arc.orgKey !== activeOrg);
            return (
              <path
                key={arc.id}
                d={arc.d}
                fill={arc.color}
                fill-opacity="0.72"
                stroke="var(--wc-card)"
                stroke-width="1.5"
                class={isDim ? "sunburst-arc dim" : "sunburst-arc"}
                tabIndex={0}
                role="button"
                aria-label={`${arc.label}: ${fmtUsd(arc.value)} (${arc.pct.toFixed(1)}%)`}
                onMouseEnter={() =>
                  setHovered({
                    id: arc.id,
                    orgKey: arc.orgKey,
                    label: arc.label,
                    value: arc.value,
                    pct: arc.pct,
                    isChild: true,
                  })
                }
                onFocus={() =>
                  setHovered({
                    id: arc.id,
                    orgKey: arc.orgKey,
                    label: arc.label,
                    value: arc.value,
                    pct: arc.pct,
                    isChild: true,
                  })
                }
                onClick={() => onSelect(arc.orgKey, arc.productKey)}
                onKeyDown={(e) => {
                  if (e.key === "Enter" || e.key === " ") {
                    e.preventDefault();
                    onSelect(arc.orgKey, arc.productKey);
                  }
                }}
              />
            );
          })}
        </svg>
        <div class="sunburst-center" aria-live="polite">
          <div class="sunburst-center-label">
            {hovered ? shortLabel(hovered.label, 18) : `${orgs.length} orgs`}
          </div>
          <div class="sunburst-center-val">
            {fmtUsd(hovered ? hovered.value : total).replace(/\.00$/, "")}
          </div>
          <div class="sunburst-center-sub">
            {hovered ? `${hovered.pct.toFixed(1)}% share` : "Click ring to drill"}
          </div>
        </div>
      </div>

      <div class="sunburst-legend" onMouseLeave={() => setHovered(null)}>
        {rings.inner.slice(0, 7).map((arc) => {
          const isActive = activeOrg === arc.orgKey;
          return (
            <button
              type="button"
              key={arc.id}
              class={isActive ? "sunburst-legend-row active" : "sunburst-legend-row"}
              onMouseEnter={() =>
                setHovered({
                  id: arc.id,
                  orgKey: arc.orgKey,
                  label: arc.label,
                  value: arc.value,
                  pct: arc.pct,
                  isChild: false,
                })
              }
              onClick={() => onSelect(arc.orgKey)}
            >
              <span class="swatch" style={`background:${arc.color};`} />
              <span class="sunburst-legend-name">{arc.label}</span>
              <span class="sunburst-legend-pct">{arc.pct.toFixed(1)}%</span>
              <span class="sunburst-legend-usd">{fmtUsd(arc.value)}</span>
            </button>
          );
        })}
      </div>
    </div>
  );
}

export interface TreemapItem {
  key: string;
  label: string;
  value: number;
  sharePct: number;
  sessions: number;
  tokens: number;
  drillable: boolean;
}

interface Rect {
  x: number;
  y: number;
  w: number;
  h: number;
  item: TreemapItem;
  colorIndex: number;
}

function layoutSquarified(items: TreemapItem[], width: number, height: number): Rect[] {
  const valid = items
    .map((item, colorIndex) => ({ item, colorIndex }))
    .filter((x) => x.item.value > 0)
    .sort((a, b) => b.item.value - a.item.value);
  const total = valid.reduce((acc, x) => acc + x.item.value, 0);
  if (total <= 0 || valid.length === 0) return [];

  const rects: Rect[] = [];
  let x = 0;
  let y = 0;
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
    const rowSum = row.reduce((a, r) => a + r.area, 0);
    const thickness = side > 0 ? rowSum / side : 0;
    let offset = 0;
    for (const r of row) {
      const length = thickness > 0 ? r.area / thickness : 0;
      if (horizontal) {
        rects.push({ x, y: y + offset, w: thickness, h: length, item: r.item, colorIndex: r.colorIndex });
      } else {
        rects.push({ x: x + offset, y, w: length, h: thickness, item: r.item, colorIndex: r.colorIndex });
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

export function TreemapChart({
  items,
  hoveredKey,
  onHover,
  onSelect,
}: {
  items: TreemapItem[];
  hoveredKey: string | null;
  onHover: (key: string | null) => void;
  onSelect: (key: string) => void;
}) {
  const W = 1000;
  const H = 250;
  const gap = 3;
  const rects = useMemo(() => layoutSquarified(items.slice(0, 24), W, H), [items]);

  if (rects.length === 0) return null;

  return (
    <div class="treemap-wrap" onMouseLeave={() => onHover(null)}>
      <svg
        viewBox={`0 0 ${W} ${H}`}
        class="treemap-svg"
        role="img"
        aria-label="Spend treemap"
      >
        {rects.map((r) => {
          const rx = r.x + gap / 2;
          const ry = r.y + gap / 2;
          const rw = Math.max(0, r.w - gap);
          const rh = Math.max(0, r.h - gap);
          if (rw < 2 || rh < 2) return null;
          const isUnmapped = r.item.key.startsWith("unmapped");
          const color = isUnmapped
            ? "var(--wc-chart-6)"
            : CHART_COLORS[r.colorIndex % CHART_COLORS.length];
          const isActive = hoveredKey === r.item.key;
          const isDim = hoveredKey !== null && !isActive;
          const showFull = rw >= 112 && rh >= 48;
          const showCompact = !showFull && rw >= 68 && rh >= 28;
          const maxChars = Math.max(6, Math.floor((rw - 20) / 7.2));
          return (
            <g
              key={r.item.key}
              class={isDim ? "treemap-tile dim" : "treemap-tile"}
              tabIndex={r.item.drillable ? 0 : undefined}
              role={r.item.drillable ? "button" : undefined}
              aria-label={`${r.item.label}: ${fmtUsd(r.item.value)} (${r.item.sharePct.toFixed(1)}%)`}
              onMouseEnter={() => onHover(r.item.key)}
              onFocus={() => onHover(r.item.key)}
              onClick={r.item.drillable ? () => onSelect(r.item.key) : undefined}
              onKeyDown={
                r.item.drillable
                  ? (e) => {
                      if (e.key === "Enter" || e.key === " ") {
                        e.preventDefault();
                        onSelect(r.item.key);
                      }
                    }
                  : undefined
              }
            >
              <rect
                x={rx}
                y={ry}
                width={rw}
                height={rh}
                rx={8}
                fill={color}
                fill-opacity={r.colorIndex >= 6 && !isUnmapped ? 0.78 : 1}
              />
              {showFull && (
                <>
                  <text x={rx + 12} y={ry + 24} class="treemap-text treemap-title">
                    {shortLabel(r.item.label, maxChars)}
                  </text>
                  <text x={rx + 12} y={ry + 44} class="treemap-text treemap-sub">
                    {fmtUsd(r.item.value).replace(/\.00$/, "")} · {r.item.sharePct.toFixed(1)}%
                  </text>
                </>
              )}
              {showCompact && (
                <text x={rx + 10} y={ry + rh / 2 + 4} class="treemap-text treemap-compact">
                  {shortLabel(r.item.label, maxChars)}
                </text>
              )}
            </g>
          );
        })}
      </svg>
    </div>
  );
}

export interface SawtoothEntry {
  idx: number;
  turnId: string;
  model: string;
  ctx: number;
  costUsd: number;
  compacted: boolean;
}

function niceTokCeiling(maxVal: number): { ceiling: number; ticks: number[] } {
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

export function ContextSawtoothChart({
  entries,
  height = 148,
  onSelectTurn,
}: {
  entries: SawtoothEntry[];
  height?: number;
  onSelectTurn?: (idx: number) => void;
}) {
  const svgRef = useRef<SVGSVGElement | null>(null);
  const [hoverIdx, setHoverIdx] = useState<number | null>(null);

  const sampled = useMemo(() => {
    if (entries.length <= 220) return entries;
    const step = (entries.length - 1) / 170;
    const chosen = new Set<number>([0, entries.length - 1]);
    for (let i = 0; i < 170; i++) chosen.add(Math.round(i * step));
    let peakIdx = 0;
    let peakCtx = -1;
    const compactions: number[] = [];
    for (const e of entries) {
      if (e.ctx > peakCtx) {
        peakCtx = e.ctx;
        peakIdx = e.idx;
      }
      if (e.compacted) compactions.push(e.idx);
    }
    chosen.add(peakIdx);
    const budget = Math.max(0, 220 - chosen.size);
    if (compactions.length <= budget) {
      for (const c of compactions) chosen.add(c);
    } else if (budget > 0) {
      for (let i = 0; i < budget; i++) {
        chosen.add(compactions[Math.round((i * (compactions.length - 1)) / Math.max(budget - 1, 1))]);
      }
    }
    return Array.from(chosen)
      .sort((a, b) => a - b)
      .map((i) => entries[i]);
  }, [entries]);

  const maxCtx = useMemo(() => Math.max(...sampled.map((e) => e.ctx), 1), [sampled]);
  const { ceiling, ticks } = useMemo(() => niceTokCeiling(maxCtx), [maxCtx]);
  const maxTurn = Math.max(entries.length - 1, 1);

  const W = 760;
  const H = height;
  const padL = 52;
  const padR = 14;
  const padT = 10;
  const padB = 22;
  const plotW = W - padL - padR;
  const plotH = H - padT - padB;

  const xOf = (idx: number) => padL + (idx / maxTurn) * plotW;
  const yOf = (ctx: number) => padT + plotH - (ctx / ceiling) * plotH;

  const linePath = useMemo(() => {
    if (sampled.length === 0) return "";
    return sampled
      .map((p, i) => `${i === 0 ? "M" : "L"} ${xOf(p.idx).toFixed(1)} ${yOf(p.ctx).toFixed(1)}`)
      .join(" ");
  }, [sampled, maxTurn, ceiling, plotH]);

  const areaPath = useMemo(() => {
    if (sampled.length === 0) return "";
    const first = sampled[0];
    const last = sampled[sampled.length - 1];
    return `${linePath} L ${xOf(last.idx).toFixed(1)} ${(padT + plotH).toFixed(1)} L ${xOf(first.idx).toFixed(1)} ${(padT + plotH).toFixed(1)} Z`;
  }, [linePath, sampled, maxTurn, plotH]);

  const compactionDots = useMemo(
    () => sampled.filter((p) => p.compacted).slice(0, 60),
    [sampled],
  );

  const activePoint = hoverIdx !== null ? sampled[hoverIdx] ?? null : null;

  const handleMove = (ev: MouseEvent) => {
    const svg = svgRef.current;
    if (!svg || sampled.length === 0) return;
    const rect = svg.getBoundingClientRect();
    const relX = ((ev.clientX - rect.left) / Math.max(rect.width, 1)) * W;
    const clampedX = Math.max(padL, Math.min(W - padR, relX));
    const targetIdx = ((clampedX - padL) / plotW) * maxTurn;
    let best = 0;
    let bestDist = Infinity;
    for (let i = 0; i < sampled.length; i++) {
      const dist = Math.abs(sampled[i].idx - targetIdx);
      if (dist < bestDist) {
        bestDist = dist;
        best = i;
      }
    }
    setHoverIdx(best);
  };

  if (entries.length < 2) return null;

  const xTickValues = [0, Math.round(maxTurn * 0.25), Math.round(maxTurn * 0.5), Math.round(maxTurn * 0.75), maxTurn];

  return (
    <div class="sawtooth-card">
      <div class="sawtooth-head">
        <span class="sawtooth-title">Context window over turns</span>
        {activePoint ? (
          <span class="chart-readout">
            Turn <strong>#{fmtNum(activePoint.idx + 1)}</strong> ·{" "}
            <span class="mono">{activePoint.model}</span> ·{" "}
            <strong>{fmtTok(activePoint.ctx)}</strong> · {fmtUsd(activePoint.costUsd)}
            {activePoint.compacted ? " · compacted" : ""}
          </span>
        ) : (
          <span class="chart-readout">
            Scrub chart to inspect · <span class="dot-legend" /> compaction drop
          </span>
        )}
      </div>
      <svg
        ref={svgRef}
        viewBox={`0 0 ${W} ${H}`}
        class="sawtooth-svg"
        role="img"
        aria-label="Context window tokens over turns"
        onMouseMove={handleMove}
        onMouseLeave={() => setHoverIdx(null)}
        onClick={() => {
          if (activePoint && onSelectTurn) onSelectTurn(activePoint.idx);
        }}
      >
        {ticks.map((t) => {
          const y = yOf(t);
          return (
            <g key={t}>
              <line
                x1={padL}
                x2={W - padR}
                y1={y}
                y2={y}
                class={t === 0 ? "svg-grid baseline" : "svg-grid"}
              />
              <text x={padL - 8} y={y + 4} text-anchor="end" class="svg-axis">
                {t === 0 ? "0" : fmtTok(t)}
              </text>
            </g>
          );
        })}
        <path d={areaPath} class="sawtooth-area" />
        <path d={linePath} class="sawtooth-line" />
        {compactionDots.map((p) => (
          <circle
            key={p.idx}
            cx={xOf(p.idx)}
            cy={yOf(p.ctx)}
            r={2.5}
            fill="var(--wc-chart-2)"
          />
        ))}
        {activePoint && (
          <g>
            <line
              x1={xOf(activePoint.idx)}
              x2={xOf(activePoint.idx)}
              y1={padT}
              y2={padT + plotH}
              class="sawtooth-crosshair"
            />
            <circle
              cx={xOf(activePoint.idx)}
              cy={yOf(activePoint.ctx)}
              r={4.5}
              fill={activePoint.compacted ? "var(--wc-chart-2)" : "var(--wc-chart-1)"}
              stroke="var(--wc-card)"
              stroke-width="2"
            />
          </g>
        )}
        {xTickValues.map((idx, i) => (
          <text
            key={`${idx}-${i}`}
            x={xOf(idx)}
            y={H - 5}
            text-anchor={i === 0 ? "start" : i === xTickValues.length - 1 ? "end" : "middle"}
            class="svg-axis"
          >
            #{fmtNum(idx + 1)}
          </text>
        ))}
      </svg>
    </div>
  );
}

export interface ScatterRow {
  repo_label: string;
  spend_usd: number;
  commits: number;
  cost_per_commit: number | null;
  net_loc: number;
}

function logTicks(minVal: number, maxVal: number): { minPow: number; maxPow: number; ticks: number[] } {
  const safeMin = Math.max(minVal, 0.01);
  const safeMax = Math.max(maxVal, safeMin * 10);
  const minPow = Math.floor(Math.log10(safeMin));
  const maxPow = Math.max(minPow + 1, Math.ceil(Math.log10(safeMax)));
  const ticks: number[] = [];
  for (let p = minPow; p <= maxPow; p++) ticks.push(10 ** p);
  return { minPow, maxPow, ticks };
}

function fmtCompactCount(n: number): string {
  if (n >= 1000) return `${n / 1000}K`;
  return String(n);
}

function fmtCompactUsd(n: number): string {
  if (n >= 1000) return `$${n / 1000}K`;
  if (n < 1) return `$${n.toFixed(n < 0.1 ? 2 : 1)}`;
  return `$${n}`;
}

interface LabelBox {
  x: number;
  y: number;
  w: number;
  h: number;
}

interface LabelPlacement {
  x: number;
  y: number;
  anchor: "start" | "end";
  box: LabelBox;
}

function boxesOverlap(a: LabelBox, b: LabelBox, pad = 3): boolean {
  return !(
    a.x + a.w + pad < b.x ||
    a.x > b.x + b.w + pad ||
    a.y + a.h + pad < b.y ||
    a.y > b.y + b.h + pad
  );
}

function chooseLabelPlacement(
  cx: number,
  cy: number,
  text: string,
  bounds: { left: number; right: number; top: number; bottom: number },
  placed: LabelBox[],
  dots: LabelBox[],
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
    if (inBounds(box) && !placed.some((b) => boxesOverlap(box, b)) && !dots.some((d) => boxesOverlap(box, d, 2))) {
      return { x: c.x, y: c.y, anchor: c.anchor, box };
    }
  }
  for (const c of candidates) {
    const box = { x: c.bx, y: c.by, w, h };
    if (inBounds(box) && !placed.some((b) => boxesOverlap(box, b))) {
      return { x: c.x, y: c.y, anchor: c.anchor, box };
    }
  }
  return null;
}

export function RoiScatterChart({
  rows,
  hoveredRepo,
  onHover,
  onSelect,
}: {
  rows: ScatterRow[];
  hoveredRepo: string | null;
  onHover: (repo: string | null) => void;
  onSelect: (repo: string) => void;
}) {
  const { pts, omittedCount } = useMemo(() => {
    const positive = rows.filter((r) => r.spend_usd > 0 && r.commits > 0);
    const mapped = positive.filter((r) => r.repo_label !== "unmapped" && r.spend_usd >= 1);
    if (mapped.length > 0) {
      return { pts: mapped, omittedCount: positive.length - mapped.length };
    }
    return { pts: positive, omittedCount: 0 };
  }, [rows]);
  if (pts.length === 0) return null;

  const minC = Math.min(...pts.map((p) => p.commits));
  const maxC = Math.max(...pts.map((p) => p.commits));
  const minS = Math.min(...pts.map((p) => p.spend_usd));
  const maxS = Math.max(...pts.map((p) => p.spend_usd));
  const xAxis = logTicks(minC, maxC);
  const yAxis = logTicks(minS, maxS);

  const W = 1000;
  const H = 268;
  const padL = 56;
  const padR = 46;
  const padT = 26;
  const padB = 34;
  const plotW = W - padL - padR;
  const plotH = H - padT - padB;

  const xOf = (c: number) =>
    padL + ((Math.log10(c) - xAxis.minPow) / (xAxis.maxPow - xAxis.minPow)) * plotW;
  const yOf = (s: number) =>
    padT + plotH - ((Math.log10(s) - yAxis.minPow) / (yAxis.maxPow - yAxis.minPow)) * plotH;

  // Pick up to 5 key points to label without overlapping each other or dots.
  const placements = useMemo(() => {
    const bounds = { left: padL + 4, right: W - padR - 4, top: padT + 4, bottom: padT + plotH - 4 };
    const dotBoxes: LabelBox[] = pts.map((p) => ({
      x: xOf(p.commits) - 8,
      y: yOf(p.spend_usd) - 8,
      w: 16,
      h: 16,
    }));
    const bySpend = [...pts].sort((a, b) => b.spend_usd - a.spend_usd);
    const byCpc = [...pts]
      .filter((p) => p.cost_per_commit !== null)
      .sort((a, b) => (b.cost_per_commit ?? 0) - (a.cost_per_commit ?? 0));
    const candidates = [
      ...bySpend.slice(0, 2),
      ...byCpc.slice(0, 2),
      ...(byCpc.length > 0 ? [byCpc[byCpc.length - 1]] : []),
    ];
    const placed: LabelBox[] = [];
    const out = new Map<string, LabelPlacement>();
    for (const c of candidates) {
      if (out.has(c.repo_label) || out.size >= 5) continue;
      const short = c.repo_label.split("/").pop() ?? c.repo_label;
      const ownDots = dotBoxes.filter((_, i) => pts[i].repo_label !== c.repo_label);
      const choice = chooseLabelPlacement(xOf(c.commits), yOf(c.spend_usd), short, bounds, placed, ownDots);
      if (choice) {
        placed.push(choice.box);
        out.set(c.repo_label, choice);
      }
    }
    return out;
  }, [pts, xAxis.minPow, xAxis.maxPow, yAxis.minPow, yAxis.maxPow]);

  const activeRow = hoveredRepo ? pts.find((p) => p.repo_label === hoveredRepo) ?? null : null;
  const isoRates = [1, 5, 20];
  const labelBounds = { left: padL + 4, right: W - padR - 4, top: padT + 4, bottom: padT + plotH - 4 };

  return (
    <div class="scatter-wrap" onMouseLeave={() => onHover(null)}>
      <div class="panel-head">
        <span class="scatter-sub">Spend vs. commits (log–log scale)</span>
        {activeRow ? (
          <span class="chart-readout">
            <span class="mono">{activeRow.repo_label}</span> ·{" "}
            <strong>{fmtUsd(activeRow.spend_usd)}</strong> · {fmtNum(activeRow.commits)} commits ·{" "}
            <strong>
              {activeRow.cost_per_commit !== null ? `${fmtUsd(activeRow.cost_per_commit)}/commit` : "—"}
            </strong>
          </span>
        ) : (
          <span class="chart-readout">
            Dashed diagonals mark $1, $5, and $20 per commit · Click a dot to filter sessions
            {omittedCount > 0 ? ` · ${omittedCount} unmapped or < $1 omitted` : ""}
          </span>
        )}
      </div>
      <svg viewBox={`0 0 ${W} ${H}`} class="scatter-svg" role="img" aria-label="Spend versus commits scatter plot">
        <defs>
          <clipPath id="roi-plot-clip">
            <rect x={padL} y={padT} width={plotW} height={plotH} />
          </clipPath>
        </defs>

        {yAxis.ticks.map((t) => {
          const y = yOf(t);
          return (
            <g key={`y-${t}`}>
              <line
                x1={padL}
                x2={W - padR}
                y1={y}
                y2={y}
                class={t === yAxis.ticks[0] ? "svg-grid baseline" : "svg-grid"}
              />
              <text x={padL - 8} y={y + 4} text-anchor="end" class="svg-axis">
                {fmtCompactUsd(t)}
              </text>
            </g>
          );
        })}

        {xAxis.ticks.map((t) => {
          const x = xOf(t);
          return (
            <g key={`x-${t}`}>
              <line
                x1={x}
                x2={x}
                y1={padT}
                y2={padT + plotH}
                class="svg-grid"
              />
              <text x={x} y={padT + plotH + 16} text-anchor="middle" class="svg-axis">
                {fmtCompactCount(t)}
              </text>
            </g>
          );
        })}

        <g clip-path="url(#roi-plot-clip)">
          {isoRates.map((rate) => {
            const c1 = 10 ** xAxis.minPow;
            const c2 = 10 ** xAxis.maxPow;
            return (
              <line
                key={`iso-${rate}`}
                x1={xOf(c1)}
                y1={yOf(c1 * rate)}
                x2={xOf(c2)}
                y2={yOf(c2 * rate)}
                class="scatter-iso"
              />
            );
          })}
        </g>

        {isoRates.map((rate) => {
          const cRight = 10 ** xAxis.maxPow;
          const sRight = cRight * rate;
          const sTop = 10 ** yAxis.maxPow;
          const hitTop = sRight > sTop;
          // Keep iso-cost labels in the top/right outer gutters so they never collide with points.
          const lx = hitTop ? xOf(sTop / rate) : W - padR + 6;
          const ly = hitTop ? padT - 8 : yOf(sRight) + 4;
          if (hitTop && (lx < padL + 12 || lx > W - padR - 12)) return null;
          if (!hitTop && (ly < padT + 4 || ly > padT + plotH + 4)) return null;
          return (
            <text
              key={`iso-lbl-${rate}`}
              x={lx}
              y={ly}
              text-anchor={hitTop ? "middle" : "start"}
              class="scatter-iso-label"
            >
              ${rate}/c
            </text>
          );
        })}

        {pts.map((p) => {
          const cx = xOf(p.commits);
          const cy = yOf(p.spend_usd);
          const outlier = (p.cost_per_commit ?? 0) >= 10;
          const isActive = hoveredRepo === p.repo_label;
          const isDim = hoveredRepo !== null && !isActive;
          const r = isActive ? 8.5 : 6.2;
          const short = p.repo_label.split("/").pop() ?? p.repo_label;
          const placement =
            placements.get(p.repo_label) ??
            (isActive
              ? chooseLabelPlacement(cx, cy, short, labelBounds, [], [])
              : null);
          return (
            <g
              key={p.repo_label}
              class={isDim ? "scatter-pt dim" : "scatter-pt"}
              tabIndex={0}
              role="button"
              aria-label={`${p.repo_label}: ${fmtUsd(p.spend_usd)}, ${fmtNum(p.commits)} commits`}
              onMouseEnter={() => onHover(p.repo_label)}
              onFocus={() => onHover(p.repo_label)}
              onClick={() => onSelect(p.repo_label)}
              onKeyDown={(e) => {
                if (e.key === "Enter" || e.key === " ") {
                  e.preventDefault();
                  onSelect(p.repo_label);
                }
              }}
            >
              <circle
                cx={cx}
                cy={cy}
                r={r}
                fill={outlier ? "var(--wc-chart-2)" : "var(--wc-chart-1)"}
                stroke="var(--wc-card)"
                stroke-width={isActive ? "2.5" : "1.5"}
              />
              {placement && (placements.has(p.repo_label) || isActive) && (
                <text
                  x={placement.x}
                  y={placement.y}
                  text-anchor={placement.anchor}
                  class="scatter-label"
                >
                  {short}
                </text>
              )}
            </g>
          );
        })}

        <text x={padL + plotW / 2} y={H - 4} text-anchor="middle" class="svg-axis-title">
          Commits (log)
        </text>
      </svg>
    </div>
  );
}
