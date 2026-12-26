import { useEffect, useMemo, useRef, useState } from "preact/hooks";
import { DailyRow, fmtNum, fmtTok, fmtUsd } from "./api";
import { IconArrowRight, IconX } from "./icons";
import { RichTooltip, splitScopedLabel } from "./ui";

const MONTHS = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
const DAY_MS = 86_400_000;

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

function parseIsoUtcMs(iso: string): number {
  const [y, m, d] = iso.split("-").map(Number);
  return Date.UTC(y || 1970, (m || 1) - 1, d || 1);
}

function toIsoUtc(ms: number): string {
  const dt = new Date(ms);
  const y = dt.getUTCFullYear();
  const m = String(dt.getUTCMonth() + 1).padStart(2, "0");
  const d = String(dt.getUTCDate()).padStart(2, "0");
  return `${y}-${m}-${d}`;
}

function addDaysIso(iso: string, delta: number): string {
  return toIsoUtc(parseIsoUtcMs(iso) + delta * DAY_MS);
}

function diffDaysIso(startIso: string, endIso: string): number {
  return Math.round((parseIsoUtcMs(endIso) - parseIsoUtcMs(startIso)) / DAY_MS);
}

function niceUsdScale(maxVal: number): { ceiling: number; ticks: number[] } {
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

function fmtUsdAxis(n: number): string {
  if (n === 0) return "$0";
  if (n >= 1000) {
    const k = n / 1000;
    return `$${Number.isInteger(k) ? k.toFixed(0) : k.toFixed(1)}K`;
  }
  if (n < 10) return `$${n.toFixed(2).replace(/\.00$/, "")}`;
  return `$${Math.round(n)}`;
}

function fmtAvgLabel(n: number): string {
  if (n >= 1000) return `$${(n / 1000).toFixed(1)}K`;
  if (n >= 10) return `$${Math.round(n)}`;
  return `$${n.toFixed(0)}`;
}

type DailyWindowMode = "14" | "30" | "90" | "all" | "active30";

interface DailyBucket {
  key: string;
  startIso: string;
  endIso: string;
  shortLabel: string;
  longLabel: string;
  cost_usd: number;
  sessions: number;
  turns: number;
  activeDays: number;
}

function buildCalendarBuckets(
  dailyMap: Map<string, DailyRow>,
  startIso: string,
  endIso: string,
): { buckets: DailyBucket[]; unit: "day" | "wk" | "mo" } {
  const span = Math.max(0, diffDaysIso(startIso, endIso)) + 1;
  if (span <= 45) {
    const buckets: DailyBucket[] = [];
    for (let i = 0; i < span; i++) {
      const iso = addDaysIso(startIso, i);
      const row = dailyMap.get(iso);
      buckets.push({
        key: iso,
        startIso: iso,
        endIso: iso,
        shortLabel: fmtShortDate(iso),
        longLabel: fmtLongDate(iso),
        cost_usd: row?.cost_usd ?? 0,
        sessions: row?.sessions ?? 0,
        turns: row?.turns ?? 0,
        activeDays: row && row.cost_usd > 0 ? 1 : 0,
      });
    }
    return { buckets, unit: "day" };
  }

  if (span <= 270) {
    const buckets: DailyBucket[] = [];
    let cur = startIso;
    while (parseIsoUtcMs(cur) <= parseIsoUtcMs(endIso)) {
      const rawEnd = addDaysIso(cur, 6);
      const bucketEnd = parseIsoUtcMs(rawEnd) <= parseIsoUtcMs(endIso) ? rawEnd : endIso;
      let cost = 0;
      let sessions = 0;
      let turns = 0;
      let activeDays = 0;
      const daysInBucket = diffDaysIso(cur, bucketEnd) + 1;
      for (let i = 0; i < daysInBucket; i++) {
        const iso = addDaysIso(cur, i);
        const row = dailyMap.get(iso);
        if (!row) continue;
        cost += row.cost_usd;
        sessions += row.sessions;
        turns += row.turns;
        if (row.cost_usd > 0) activeDays += 1;
      }
      buckets.push({
        key: cur,
        startIso: cur,
        endIso: bucketEnd,
        shortLabel: fmtShortDate(cur),
        longLabel: cur === bucketEnd ? fmtLongDate(cur) : `${fmtShortDate(cur)} – ${fmtShortDate(bucketEnd)}`,
        cost_usd: cost,
        sessions,
        turns,
        activeDays,
      });
      cur = addDaysIso(bucketEnd, 1);
    }
    return { buckets, unit: "wk" };
  }

  const byMonth = new Map<string, DailyBucket>();
  const [sy, sm] = startIso.split("-").map(Number);
  const [ey, em] = endIso.split("-").map(Number);
  let y = sy;
  let m = sm;
  while (y < ey || (y === ey && m <= em)) {
    const key = `${y}-${String(m).padStart(2, "0")}`;
    const mStart = `${key}-01`;
    const nextMonthMs = Date.UTC(y, m, 1);
    const mEnd = toIsoUtc(nextMonthMs - DAY_MS);
    const shortLabel = MONTHS[m - 1] ?? key;
    byMonth.set(key, {
      key,
      startIso: mStart,
      endIso: mEnd,
      shortLabel,
      longLabel: `${shortLabel} ${y}`,
      cost_usd: 0,
      sessions: 0,
      turns: 0,
      activeDays: 0,
    });
    m += 1;
    if (m > 12) {
      m = 1;
      y += 1;
    }
  }
  for (const [iso, row] of dailyMap.entries()) {
    const b = byMonth.get(iso.slice(0, 7));
    if (!b) continue;
    b.cost_usd += row.cost_usd;
    b.sessions += row.sessions;
    b.turns += row.turns;
    if (row.cost_usd > 0) b.activeDays += 1;
  }
  return { buckets: Array.from(byMonth.values()), unit: "mo" };
}

export function DailySpendChart({
  daily,
  globalSince,
  onOpenDay,
}: {
  daily: DailyRow[];
  globalSince: string;
  onOpenDay: (since: string, until: string) => void;
}) {
  const [mode, setMode] = useState<DailyWindowMode>("30");
  const [hoveredKey, setHoveredKey] = useState<string | null>(null);
  const [pinnedKey, setPinnedKey] = useState<string | null>(null);

  const { dailyMap, minIso, maxIso, availableSpan } = useMemo(() => {
    const map = new Map<string, DailyRow>();
    let min = "";
    let max = "";
    for (const row of daily) {
      map.set(row.key, row);
      if (!min || row.key < min) min = row.key;
      if (!max || row.key > max) max = row.key;
    }
    const effMin = globalSince && (!min || globalSince < min) ? globalSince : min;
    const span = effMin && max ? diffDaysIso(effMin, max) + 1 : 0;
    return { dailyMap: map, minIso: effMin, maxIso: max, availableSpan: span };
  }, [daily, globalSince]);

  // Clamp options so the card dropdown never advertises a wider window than the global filter allows.
  const options = useMemo<{ value: DailyWindowMode; label: string }[]>(() => {
    if (globalSince && availableSpan > 0 && availableSpan <= 14) {
      return [{ value: "all", label: `${availableSpan} day${availableSpan === 1 ? "" : "s"}` }];
    }
    const list: { value: DailyWindowMode; label: string }[] = [{ value: "14", label: "14 days" }];
    if (!globalSince || availableSpan >= 20) list.push({ value: "30", label: "30 days" });
    if (!globalSince || availableSpan >= 60) list.push({ value: "90", label: "90 days" });
    list.push({ value: "all", label: "All time" });
    if (!globalSince || daily.length > 14) list.push({ value: "active30", label: "30 active days" });
    return list;
  }, [globalSince, availableSpan, daily.length]);

  const effectiveMode: DailyWindowMode = options.some((o) => o.value === mode)
    ? mode
    : options[options.length - 1]?.value ?? "all";

  const { buckets, unit, windowTotal, avgPerBucket, activeDayCount } = useMemo(() => {
    if (!maxIso || daily.length === 0) {
      return {
        buckets: [] as DailyBucket[],
        unit: "day" as const,
        windowTotal: 0,
        avgPerBucket: 0,
        activeDayCount: 0,
      };
    }

    let built: { buckets: DailyBucket[]; unit: "day" | "wk" | "mo" };
    if (effectiveMode === "active30") {
      const recent = [...daily]
        .sort((a, b) => a.key.localeCompare(b.key))
        .slice(-30)
        .map<DailyBucket>((row) => ({
          key: row.key,
          startIso: row.key,
          endIso: row.key,
          shortLabel: fmtShortDate(row.key),
          longLabel: fmtLongDate(row.key),
          cost_usd: row.cost_usd,
          sessions: row.sessions,
          turns: row.turns,
          activeDays: row.cost_usd > 0 ? 1 : 0,
        }));
      built = { buckets: recent, unit: "day" };
    } else if (effectiveMode === "all") {
      built = buildCalendarBuckets(dailyMap, minIso || maxIso, maxIso);
    } else {
      const count = Number(effectiveMode);
      const rawStart = addDaysIso(maxIso, -(count - 1));
      const startIso = minIso && parseIsoUtcMs(rawStart) < parseIsoUtcMs(minIso) ? minIso : rawStart;
      built = buildCalendarBuckets(dailyMap, startIso, maxIso);
    }

    const total = built.buckets.reduce((sum, b) => sum + b.cost_usd, 0);
    const active = built.buckets.reduce((sum, b) => sum + b.activeDays, 0);
    const avg = built.buckets.length > 0 ? total / built.buckets.length : 0;
    return {
      buckets: built.buckets,
      unit: built.unit,
      windowTotal: total,
      avgPerBucket: avg,
      activeDayCount: active,
    };
  }, [daily, dailyMap, minIso, maxIso, effectiveMode]);

  const activeBucket = useMemo(() => {
    const key = hoveredKey ?? pinnedKey;
    return key ? buckets.find((b) => b.key === key) ?? null : null;
  }, [buckets, hoveredKey, pinnedKey]);

  const pinnedBucket = useMemo(
    () => (pinnedKey ? buckets.find((b) => b.key === pinnedKey) ?? null : null),
    [buckets, pinnedKey],
  );

  const maxCost = useMemo(() => Math.max(...buckets.map((b) => b.cost_usd), 0), [buckets]);
  const yScale = useMemo(() => niceUsdScale(maxCost), [maxCost]);

  const W = 680;
  const H = 216;
  const padL = 48;
  const padR = 62;
  const padT = 12;
  const padB = 26;
  const plotW = W - padL - padR;
  const plotH = H - padT - padB;
  const slotW = buckets.length > 0 ? plotW / buckets.length : plotW;
  const barW = Math.max(3, Math.min(28, slotW * 0.72));

  const yOf = (val: number) =>
    padT + plotH - (yScale.ceiling > 0 ? (val / yScale.ceiling) * plotH : 0);

  const xTicks = useMemo(() => {
    if (buckets.length === 0) return [];
    const target = Math.min(5, buckets.length);
    if (target <= 1) return [{ idx: 0, label: buckets[0].shortLabel }];
    const minSpacingPx = 62;
    const rawStep = Math.max(1, Math.ceil((minSpacingPx / Math.max(slotW, 1))));
    const stride = Math.max(rawStep, Math.ceil((buckets.length - 1) / (target - 1)));
    const out: { idx: number; label: string }[] = [];
    for (let idx = 0; idx < buckets.length; idx += stride) {
      out.push({ idx, label: buckets[idx].shortLabel });
    }
    const lastIdx = buckets.length - 1;
    const prevIdx = out[out.length - 1]?.idx ?? -1;
    if (prevIdx !== lastIdx) {
      if ((lastIdx - prevIdx) * slotW >= 54) {
        out.push({ idx: lastIdx, label: buckets[lastIdx].shortLabel });
      } else if (out.length > 1) {
        out[out.length - 1] = { idx: lastIdx, label: buckets[lastIdx].shortLabel };
      }
    }
    return out;
  }, [buckets, slotW]);

  const avgY = avgPerBucket > 0 ? yOf(avgPerBucket) : null;
  const avgLabelY = avgY !== null ? Math.max(padT + 8, Math.min(padT + plotH - 6, avgY + 3.5)) : 0;

  return (
    <div class="card daily-card">
      <div class="panel-head">
        <h2 class="panel-title">Daily spend</h2>
        <select
          class="pane-sort"
          aria-label="Chart range"
          value={effectiveMode}
          onChange={(e) => {
            setMode((e.target as HTMLSelectElement).value as DailyWindowMode);
            setHoveredKey(null);
            setPinnedKey(null);
          }}
        >
          {options.map((o) => (
            <option key={o.value} value={o.value}>
              {o.label}
            </option>
          ))}
        </select>
      </div>

      <div class="daily-readout-row" aria-live="polite">
        {activeBucket ? (
          <span class="chart-readout">
            <strong>{activeBucket.longLabel}</strong> ·{" "}
            {activeBucket.cost_usd > 0 ? (
              <>
                <strong>{fmtUsd(activeBucket.cost_usd)}</strong> · {fmtNum(activeBucket.sessions)} sessions ·{" "}
                {fmtNum(activeBucket.turns)} turns
              </>
            ) : (
              "No spend"
            )}
          </span>
        ) : (
          <span class="chart-readout">
            <strong>{fmtUsd(windowTotal)}</strong> total ·{" "}
            <strong>{fmtUsd(avgPerBucket)}</strong>/{unit} avg · {activeDayCount} active{" "}
            {activeDayCount === 1 ? "day" : "days"}
          </span>
        )}
        <div class="daily-readout-actions">
          {pinnedBucket && pinnedBucket.cost_usd > 0 && (
            <button
              type="button"
              class="btn btn-compact"
              onClick={() => onOpenDay(pinnedBucket.startIso, pinnedBucket.endIso)}
            >
              <span>
                {pinnedBucket.startIso === pinnedBucket.endIso
                  ? `Sessions on ${pinnedBucket.shortLabel}`
                  : `Sessions (${pinnedBucket.shortLabel})`}
              </span>
              <IconArrowRight size={13} />
            </button>
          )}
          {pinnedBucket && (
            <button
              type="button"
              class="icon-btn icon-btn-sm"
              aria-label="Clear pinned day"
              title="Clear selection"
              onClick={() => setPinnedKey(null)}
            >
              <IconX size={13} />
            </button>
          )}
        </div>
      </div>

      <svg
        viewBox={`0 0 ${W} ${H}`}
        class={activeBucket ? "daily-svg has-active" : "daily-svg"}
        role="img"
        aria-label="Daily spend bar chart"
        onMouseLeave={() => setHoveredKey(null)}
      >
        {yScale.ticks.map((tick) => {
          const y = yOf(tick);
          return (
            <g key={`y-${tick}`}>
              <line
                x1={padL}
                x2={W - padR}
                y1={y}
                y2={y}
                class={tick === 0 ? "svg-grid baseline" : "svg-grid"}
              />
              <text
                x={padL - 8}
                y={y + 3.5}
                text-anchor="end"
                class="svg-axis daily-y-tick"
                data-grid-y={y.toFixed(1)}
              >
                {fmtUsdAxis(tick)}
              </text>
            </g>
          );
        })}

        {buckets.map((b, i) => {
          const slotX = padL + i * slotW;
          const cx = slotX + slotW / 2;
          const barX = cx - barW / 2;
          const rawH = yScale.ceiling > 0 ? (b.cost_usd / yScale.ceiling) * plotH : 0;
          const barH = b.cost_usd > 0 ? Math.max(2, rawH) : 0;
          const barY = padT + plotH - barH;
          const isHovered = hoveredKey === b.key;
          const isPinned = pinnedKey === b.key;
          const isActive = isHovered || isPinned;
          const colCls = `daily-col${isActive ? " active" : ""}${isPinned ? " pinned" : ""}`;
          return (
            <g
              key={b.key}
              class={colCls}
              role="button"
              tabIndex={0}
              aria-pressed={isPinned}
              aria-label={`${b.longLabel}: ${b.cost_usd > 0 ? `${fmtUsd(b.cost_usd)}, ${fmtNum(b.sessions)} sessions` : "No spend"}`}
              onMouseEnter={() => setHoveredKey(b.key)}
              onFocus={() => setHoveredKey(b.key)}
              onBlur={() => setHoveredKey((prev) => (prev === b.key ? null : prev))}
              onClick={() => setPinnedKey((prev) => (prev === b.key ? null : b.key))}
              onKeyDown={(e) => {
                if (e.key === "Enter" || e.key === " ") {
                  e.preventDefault();
                  setPinnedKey((prev) => (prev === b.key ? null : b.key));
                } else if (e.key === "Escape" && isPinned) {
                  e.preventDefault();
                  setPinnedKey(null);
                }
              }}
            >
              <rect
                class="daily-col-track"
                x={slotX + 1}
                y={padT}
                width={Math.max(2, slotW - 2)}
                height={plotH}
                rx={4}
              />
              {barH > 0 && (
                <rect
                  class="daily-bar"
                  x={barX}
                  y={barY}
                  width={barW}
                  height={barH}
                  rx={barW >= 8 ? 4 : 2}
                />
              )}
              {isPinned && (
                <rect
                  class="daily-pin-dot"
                  x={cx - Math.min(8, barW / 2)}
                  y={padT + plotH + 2}
                  width={Math.min(16, barW)}
                  height={3}
                  rx={1.5}
                />
              )}
            </g>
          );
        })}

        {avgY !== null && (
          <g class="daily-avg-group">
            <line
              x1={padL}
              x2={W - padR}
              y1={avgY}
              y2={avgY}
              class="daily-avg-line"
            />
            <text
              x={W - padR + 6}
              y={avgLabelY}
              text-anchor="start"
              class="daily-avg-label"
            >
              Avg {fmtAvgLabel(avgPerBucket)}
            </text>
          </g>
        )}

        {xTicks.map((t) => {
          const cx = padL + (t.idx + 0.5) * slotW;
          const anchor = cx < padL + 22 ? "start" : cx > W - padR - 22 ? "end" : "middle";
          return (
            <text
              key={`x-${t.idx}`}
              x={cx}
              y={H - 6}
              text-anchor={anchor}
              class="svg-axis daily-x-tick"
            >
              {t.label}
            </text>
          );
        })}
      </svg>
    </div>
  );
}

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
          {hovered && (
            <div class="sunburst-center-sub">{hovered.pct.toFixed(1)}% share</div>
          )}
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

export interface TreemapNode {
  key: string;
  kind: "org" | "product" | "repo";
  label: string;
  pathLabel: string;
  value: number;
  sharePct: number;
  sessions: number;
  tokens: number;
  drillable: boolean;
  children?: TreemapNode[];
}

interface LayoutRect<T> {
  x: number;
  y: number;
  w: number;
  h: number;
  item: T;
  rank: number;
}

function layoutSquarified<T extends { value: number }>(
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

function fmtWholeUsd(n: number): string {
  return fmtUsd(Math.round(n)).replace(/\.00$/, "");
}

function clipIdFor(index: number): string {
  return `tm-clip-${index}`;
}

export function TreemapChart({
  nodes,
  hoveredKey,
  immersive = false,
  zoomKey,
  onHover,
  onSelect,
}: {
  nodes: TreemapNode[];
  hoveredKey: string | null;
  immersive?: boolean;
  zoomKey?: string;
  onHover: (node: TreemapNode | null) => void;
  onSelect: (node: TreemapNode) => void;
}) {
  const wrapRef = useRef<HTMLDivElement | null>(null);
  const [size, setSize] = useState<{ w: number; h: number }>({ w: 1360, h: 740 });

  useEffect(() => {
    if (!immersive) return;
    const el = wrapRef.current;
    if (!el) return;
    const update = () => {
      const rect = el.getBoundingClientRect();
      if (rect.width > 0 && rect.height > 0) {
        setSize({
          w: Math.max(320, Math.round(rect.width)),
          h: Math.max(240, Math.round(rect.height)),
        });
      }
    };
    update();
    if (typeof ResizeObserver !== "undefined") {
      const ro = new ResizeObserver(update);
      ro.observe(el);
      return () => ro.disconnect();
    }
    window.addEventListener("resize", update);
    return () => window.removeEventListener("resize", update);
  }, [immersive]);

  const W = immersive ? size.w : 1000;
  const H = immersive ? size.h : 360;

  const { elements, clips } = useMemo(() => {
    const clipDefs: { id: string; x: number; y: number; w: number; h: number }[] = [];
    let clipSeq = 0;

    const nextClip = (x: number, y: number, w: number, h: number): string => {
      const id = clipIdFor(clipSeq++);
      clipDefs.push({ id, x, y, w: Math.max(0, w), h: Math.max(0, h) });
      return id;
    };

    const topRects = layoutSquarified(nodes.slice(0, 24), 0, 0, W, H);

    const isExactActive = (key: string) => hoveredKey !== null && hoveredKey === key;
    const isInHoveredBranch = (key: string) =>
      hoveredKey !== null &&
      (hoveredKey === key || hoveredKey.startsWith(`${key}/`) || key.startsWith(`${hoveredKey}/`));

    const renderNode = (
      rect: LayoutRect<TreemapNode>,
      color: string,
      depth: number,
      siblingRank: number,
    ): preact.JSX.Element | null => {
      const node = rect.item;
      const gap = depth === 0 ? 4 : depth === 1 ? 3 : 2.5;
      const rx = rect.x + gap / 2;
      const ry = rect.y + gap / 2;
      const rw = Math.max(0, rect.w - gap);
      const rh = Math.max(0, rect.h - gap);
      if (rw < 3 || rh < 3) return null;

      const children = node.children ?? [];
      const minW0 = immersive ? 96 : 116;
      const minH0 = immersive ? 64 : 76;
      const minW1 = immersive ? 112 : 136;
      const minH1 = immersive ? 72 : 88;
      const canNest =
        children.length > 0 &&
        ((depth === 0 && rw >= minW0 && rh >= minH0) ||
          (depth === 1 && rw >= minW1 && rh >= minH1 && children.length >= 2));

      const exact = isExactActive(node.key);
      const inBranch = isInHoveredBranch(node.key);
      const dim = hoveredKey !== null && !inBranch;
      const handleEnter = (e: Event) => {
        e.stopPropagation();
        onHover(node);
      };
      const handleSelect = (e: Event) => {
        e.stopPropagation();
        if (node.drillable) onSelect(node);
      };
      const handleKeyDown = (e: KeyboardEvent) => {
        if (!node.drillable) return;
        if (e.key === "Enter" || e.key === " ") {
          e.preventDefault();
          e.stopPropagation();
          onSelect(node);
        }
      };

      if (canNest) {
        const headerH = depth === 0 ? 26 : 22;
        const pad = depth === 0 ? 5 : 4;
        const radius = depth === 0 ? 11 : 8;
        const fillPct = depth === 0 ? "15%" : "26%";
        const strokePct = depth === 0 ? "45%" : "58%";
        const valText = rw >= 165 ? fmtWholeUsd(node.value) : "";
        const valReserve = valText ? valText.length * 6.6 + 14 : 0;
        const availTitleW = rw - 16 - valReserve;
        const charW = depth === 0 ? 7.0 : 6.4;
        const titleChars = Math.max(4, Math.floor(availTitleW / charW));
        const headerClip = nextClip(rx + 6, ry, rw - 12, headerH);
        const innerRects = layoutSquarified(
          children.slice(0, 20),
          rx + pad,
          ry + headerH,
          rw - pad * 2,
          rh - headerH - pad,
        );
        const groupCls = `treemap-group depth-${depth}${exact ? " active" : ""}${dim && depth === 0 ? " treemap-dim" : ""}`;

        return (
          <g key={node.key} class={groupCls} data-kind={node.kind} data-key={node.key}>
            <rect
              x={rx}
              y={ry}
              width={rw}
              height={rh}
              rx={radius}
              class="treemap-group-bg"
              fill={`color-mix(in srgb, ${color} ${fillPct}, var(--wc-card))`}
              stroke={`color-mix(in srgb, ${color} ${strokePct}, transparent)`}
              stroke-width="1.25"
            />
            <g
              class="treemap-group-header"
              tabIndex={node.drillable ? 0 : undefined}
              role={node.drillable ? "button" : undefined}
              aria-label={`${node.pathLabel}: ${fmtUsd(node.value)} (${node.sharePct.toFixed(1)}%)`}
              onMouseEnter={handleEnter}
              onFocus={handleEnter}
              onClick={node.drillable ? handleSelect : undefined}
              onKeyDown={handleKeyDown}
            >
              <title>
                {`${node.pathLabel} · ${fmtUsd(node.value)} (${node.sharePct.toFixed(1)}%) · ${fmtNum(node.sessions)} sessions`}
              </title>
              <rect x={rx} y={ry} width={rw} height={headerH} rx={radius} fill="transparent" />
              <g clip-path={`url(#${headerClip})`}>
                <text
                  x={rx + 9}
                  y={ry + (depth === 0 ? 17 : 15)}
                  class={depth === 0 ? "treemap-group-title" : "treemap-group-title sub"}
                >
                  {shortLabel(node.label, titleChars)}
                </text>
                {valText && (
                  <text
                    x={rx + rw - 9}
                    y={ry + (depth === 0 ? 17 : 15)}
                    text-anchor="end"
                    class={depth === 0 ? "treemap-group-val" : "treemap-group-val sub"}
                  >
                    {valText}
                  </text>
                )}
              </g>
            </g>
            {innerRects.map((childRect, ci) => renderNode(childRect, color, depth + 1, ci))}
          </g>
        );
      }

      const leafRadius = depth === 0 ? 10 : depth === 1 ? 7 : 5;
      const fillOpacity = siblingRank === 0 ? 1 : siblingRank === 1 ? 0.9 : 0.82;
      const showFull = immersive ? rw >= 92 && rh >= 40 : rw >= 104 && rh >= 44;
      const showCompact = !showFull && rw >= 54 && rh >= 24;
      const maxChars = Math.max(4, Math.floor((rw - 16) / 6.7));
      const leafClip = showFull || showCompact ? nextClip(rx + 4, ry + 2, rw - 8, rh - 4) : null;
      const leafCls = `treemap-leaf${exact ? " active" : ""}${dim && depth === 0 ? " treemap-dim" : dim ? " treemap-leaf-dim" : ""}`;

      return (
        <g
          key={node.key}
          class={leafCls}
          data-kind={node.kind}
          data-key={node.key}
          tabIndex={node.drillable ? 0 : undefined}
          role={node.drillable ? "button" : undefined}
          aria-label={`${node.pathLabel}: ${fmtUsd(node.value)} (${node.sharePct.toFixed(1)}%)`}
          onMouseEnter={handleEnter}
          onFocus={handleEnter}
          onClick={node.drillable ? handleSelect : undefined}
          onKeyDown={handleKeyDown}
        >
          <title>
            {`${node.pathLabel} · ${fmtUsd(node.value)} (${node.sharePct.toFixed(1)}%) · ${fmtNum(node.sessions)} sessions`}
          </title>
          <rect
            x={rx}
            y={ry}
            width={rw}
            height={rh}
            rx={leafRadius}
            fill={color}
            fill-opacity={fillOpacity}
            stroke="var(--wc-card)"
            stroke-width="1.25"
          />
          {showFull && leafClip && (
            <g clip-path={`url(#${leafClip})`}>
              <text x={rx + 10} y={ry + 21} class="treemap-text treemap-title">
                {shortLabel(node.label, maxChars)}
              </text>
              <text x={rx + 10} y={ry + 38} class="treemap-text treemap-sub">
                {`${fmtWholeUsd(node.value)} · ${node.sharePct.toFixed(1)}%`}
              </text>
            </g>
          )}
          {showCompact && leafClip && (
            <g clip-path={`url(#${leafClip})`}>
              <text x={rx + 8} y={ry + rh / 2 + 4} class="treemap-text treemap-compact">
                {shortLabel(node.label, maxChars)}
              </text>
            </g>
          )}
        </g>
      );
    };

    const rendered = topRects.map((rect, i) => {
      const color = rect.item.key.startsWith("unmapped")
        ? "var(--wc-chart-6)"
        : CHART_COLORS[i % CHART_COLORS.length];
      return renderNode(rect, color, 0, 0);
    });

    return { elements: rendered, clips: clipDefs };
  }, [nodes, hoveredKey, W, H, immersive]);

  if (nodes.length === 0) return null;

  return (
    <div
      ref={wrapRef}
      class={immersive ? "treemap-wrap immersive" : "treemap-wrap"}
      onMouseLeave={() => onHover(null)}
    >
      <svg
        viewBox={`0 0 ${W} ${H}`}
        class="treemap-svg"
        role="img"
        aria-label="Hierarchical spend treemap"
      >
        <defs>
          {clips.map((c) => (
            <clipPath key={c.id} id={c.id}>
              <rect x={c.x} y={c.y} width={c.w} height={c.h} />
            </clipPath>
          ))}
        </defs>
        <g key={zoomKey ?? "root"} class="treemap-stage">
          {elements}
        </g>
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
    <div class="card">
      <div class="panel-head">
        <span class="panel-title-wrap">
          <h2 class="panel-title">Context window</h2>
          <RichTooltip
            title="Context window over turns"
            body="Total prompt tokens sent on each turn. Scrub to inspect a turn or click to jump to it below. Clay dots mark compaction drops."
          />
        </span>
        {activePoint ? (
          <span class="chart-readout">
            Turn <strong>#{fmtNum(activePoint.idx + 1)}</strong> ·{" "}
            <span class="mono">{activePoint.model}</span> ·{" "}
            <strong>{fmtTok(activePoint.ctx)}</strong> · {fmtUsd(activePoint.costUsd)}
            {activePoint.compacted ? " · compacted" : ""}
          </span>
        ) : (
          <span class="chart-readout">
            <span class="dot-legend" /> Compaction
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
  is_git_repo: boolean;
  spend_usd: number;
  active_hours: number;
  commits: number;
  merged_prs: number;
  cost_per_commit: number | null;
  cost_per_merged_pr: number | null;
  cost_per_hour: number | null;
  net_loc: number;
}

export type RoiMetric = "commits" | "prs" | "hours";

const ISO_RATE_CANDIDATES = [0.05, 0.2, 1, 5, 20, 100, 500, 2000];

function chooseIsoRates(rates: number[]): number[] {
  const valid = rates.filter((r) => Number.isFinite(r) && r > 0).sort((a, b) => a - b);
  if (valid.length === 0) return [1, 5, 20];
  const minR = valid[0];
  const maxR = valid[valid.length - 1];
  const inRange = ISO_RATE_CANDIDATES.filter((c) => c >= minR * 0.4 && c <= maxR * 2.5);
  if (inRange.length === 0) {
    const mid = valid[Math.floor(valid.length / 2)];
    const closest = ISO_RATE_CANDIDATES.reduce((best, c) =>
      Math.abs(Math.log10(c) - Math.log10(mid)) < Math.abs(Math.log10(best) - Math.log10(mid))
        ? c
        : best,
    );
    return [closest];
  }
  if (inRange.length <= 3) return inRange;
  return [inRange[0], inRange[Math.floor((inRange.length - 1) / 2)], inRange[inRange.length - 1]];
}

function roiMetricConfig(metric: RoiMetric) {
  if (metric === "prs") {
    return {
      title: "Spend vs. merged PRs",
      xLabel: "Merged PRs",
      unit: "PR",
      isoSuffix: "/PR",
      xVal: (r: ScatterRow) => r.merged_prs,
      rateVal: (r: ScatterRow) => r.cost_per_merged_pr,
    };
  }
  if (metric === "hours") {
    return {
      title: "Spend vs. active hours",
      xLabel: "Active hours",
      unit: "hr",
      isoSuffix: "/h",
      xVal: (r: ScatterRow) => r.active_hours,
      rateVal: (r: ScatterRow) => r.cost_per_hour,
    };
  }
  return {
    title: "Spend vs. commits",
    xLabel: "Commits",
    unit: "commit",
    isoSuffix: "/c",
    xVal: (r: ScatterRow) => r.commits,
    rateVal: (r: ScatterRow) => r.cost_per_commit,
  };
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
    if (inBounds(box) && !placed.some((b) => boxesOverlap(box, b)) && !dots.some((d) => boxesOverlap(box, d, 2))) {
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

export function RoiScatterChart({
  rows,
  metric,
  medianRate,
  note,
  hoveredRepo,
  onHover,
  onSelect,
}: {
  rows: ScatterRow[];
  metric: RoiMetric;
  medianRate: number | null;
  note: string;
  hoveredRepo: string | null;
  onHover: (repo: string | null) => void;
  onSelect: (repo: string) => void;
}) {
  const cfg = roiMetricConfig(metric);
  const { pts, omittedCount } = useMemo(() => {
    const positive = rows.filter((r) => r.spend_usd > 0 && cfg.xVal(r) > 0);
    const mapped = positive.filter((r) => r.repo_label !== "unmapped" && r.spend_usd >= 1);
    if (mapped.length > 0) {
      return { pts: mapped, omittedCount: positive.length - mapped.length };
    }
    return { pts: positive, omittedCount: 0 };
  }, [rows, metric]);
  if (pts.length === 0) return null;

  const minX = Math.min(...pts.map((p) => cfg.xVal(p)));
  const maxX = Math.max(...pts.map((p) => cfg.xVal(p)));
  const minS = Math.min(...pts.map((p) => p.spend_usd));
  const maxS = Math.max(...pts.map((p) => p.spend_usd));
  const xAxis = logTicks(minX, maxX);
  const yAxis = logTicks(minS, maxS);

  const W = 1000;
  const H = 268;
  const padL = 56;
  const padR = 54;
  const padT = 26;
  const padB = 34;
  const plotW = W - padL - padR;
  const plotH = H - padT - padB;

  const xOf = (v: number) =>
    padL + ((Math.log10(v) - xAxis.minPow) / (xAxis.maxPow - xAxis.minPow)) * plotW;
  const yOf = (s: number) =>
    padT + plotH - ((Math.log10(s) - yAxis.minPow) / (yAxis.maxPow - yAxis.minPow)) * plotH;

  // Pick up to 5 key points to label without overlapping each other or dots.
  const placements = useMemo(() => {
    const bounds = { left: padL + 4, right: W - padR - 4, top: padT + 4, bottom: padT + plotH - 4 };
    const dotBoxes: LabelBox[] = pts.map((p) => ({
      x: xOf(cfg.xVal(p)) - 8,
      y: yOf(p.spend_usd) - 8,
      w: 16,
      h: 16,
    }));
    const bySpend = [...pts].sort((a, b) => b.spend_usd - a.spend_usd);
    const byRate = [...pts]
      .filter((p) => cfg.rateVal(p) !== null)
      .sort((a, b) => (cfg.rateVal(b) ?? 0) - (cfg.rateVal(a) ?? 0));
    const candidates = [
      ...bySpend.slice(0, 2),
      ...byRate.slice(0, 2),
      ...(byRate.length > 0 ? [byRate[byRate.length - 1]] : []),
    ];
    const placed: LabelBox[] = [];
    const out = new Map<string, LabelPlacement>();
    for (const c of candidates) {
      if (out.has(c.repo_label) || out.size >= 5) continue;
      const short = c.repo_label.split("/").pop() ?? c.repo_label;
      const ownDots = dotBoxes.filter((_, i) => pts[i].repo_label !== c.repo_label);
      const choice = chooseLabelPlacement(xOf(cfg.xVal(c)), yOf(c.spend_usd), short, bounds, placed, ownDots);
      if (choice) {
        placed.push(choice.box);
        out.set(c.repo_label, choice);
      }
    }
    return out;
  }, [pts, metric, xAxis.minPow, xAxis.maxPow, yAxis.minPow, yAxis.maxPow]);

  const activeRow = hoveredRepo ? pts.find((p) => p.repo_label === hoveredRepo) ?? null : null;
  const isoRates = useMemo(
    () => chooseIsoRates(pts.map((p) => cfg.rateVal(p) ?? 0)),
    [pts, metric],
  );
  const labelBounds = { left: padL + 4, right: W - padR - 4, top: padT + 4, bottom: padT + plotH - 4 };

  const activeScoped = activeRow ? splitScopedLabel(activeRow.repo_label) : null;
  const activeRate = activeRow ? cfg.rateVal(activeRow) : null;
  const activeX = activeRow ? cfg.xVal(activeRow) : 0;
  const isoSummary = isoRates.map((r) => fmtCompactUsd(r)).join(", ");
  const scatterTipBody = `Compares attributed token spend against ${cfg.xLabel.toLowerCase()} on a logarithmic scale. Dashed lines mark ${isoSummary} per ${cfg.unit}; lower-right points are more efficient relative to the median${medianRate !== null ? ` (${fmtUsd(medianRate)}/${cfg.unit})` : ""}, and clay marks 2× median or higher.${omittedCount > 0 ? ` Excludes ${omittedCount} unmapped or sub-dollar row${omittedCount === 1 ? "" : "s"}.` : ""}`;

  return (
    <div class="card scatter-wrap" onMouseLeave={() => onHover(null)}>
      <div class="panel-head">
        <span class="panel-title-wrap">
          <h2 class="panel-title">{cfg.title}</h2>
          <RichTooltip title={cfg.title} body={scatterTipBody} />
        </span>
        <span class="chart-readout">
          {activeRow && activeScoped ? (
            <>
              <strong>{activeScoped.primary}</strong>
              {activeScoped.secondary ? ` (${activeScoped.secondary})` : ""} ·{" "}
              <strong>{fmtUsd(activeRow.spend_usd)}</strong> ·{" "}
              {metric === "hours" ? fmtNum(activeX, 1) : fmtNum(activeX)}{" "}
              {metric === "hours" ? "hrs" : cfg.xLabel.toLowerCase()} ·{" "}
              <strong>
                {activeRate !== null ? `${fmtUsd(activeRate)}/${cfg.unit}` : "—"}
              </strong>
            </>
          ) : (
            "Hover a dot to inspect · Click to filter sessions"
          )}
        </span>
      </div>
      <p class="card-note">{note}</p>
      <svg viewBox={`0 0 ${W} ${H}`} class="scatter-svg" role="img" aria-label={`${cfg.title} scatter plot`}>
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
                {metric === "hours" && t < 1 ? t.toString() : fmtCompactCount(t)}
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
              {fmtCompactUsd(rate)}
              {cfg.isoSuffix}
            </text>
          );
        })}

        {pts.map((p) => {
          const xv = cfg.xVal(p);
          const rate = cfg.rateVal(p);
          const cx = xOf(xv);
          const cy = yOf(p.spend_usd);
          const outlier = rate !== null && medianRate !== null && medianRate > 0 && rate >= medianRate * 2;
          const isActive = hoveredRepo === p.repo_label;
          const isDim = hoveredRepo !== null && !isActive;
          const r = isActive ? 8.5 : 6.2;
          const short = p.repo_label.split("/").pop() ?? p.repo_label;
          const placement =
            placements.get(p.repo_label) ??
            (isActive
              ? chooseLabelPlacement(cx, cy, short, labelBounds, [], [], false)
              : null);
          return (
            <g
              key={p.repo_label}
              class={isDim ? "scatter-pt dim" : "scatter-pt"}
              tabIndex={0}
              role="button"
              aria-label={`${p.repo_label}: ${fmtUsd(p.spend_usd)}, ${metric === "hours" ? fmtNum(xv, 1) : fmtNum(xv)} ${cfg.xLabel.toLowerCase()}`}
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
          {cfg.xLabel}
        </text>
      </svg>
    </div>
  );
}
