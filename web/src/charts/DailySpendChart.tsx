import { useMemo, useState } from "preact/hooks";
import { DailyRow, fmtNum, fmtUsd } from "../api";
import { useElementSize } from "../hooks/useElementSize";
import { IconArrowRight, IconX } from "../icons";
import {
  DAY_MS,
  MONTHS,
  addDaysIso,
  diffDaysIso,
  fmtAvgLabel,
  fmtLongDate,
  fmtShortDate,
  fmtUsdAxis,
  niceUsdScale,
  parseIsoUtcMs,
  toIsoUtc,
} from "./math";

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
        longLabel:
          cur === bucketEnd
            ? fmtLongDate(cur)
            : `${fmtShortDate(cur)} – ${fmtShortDate(bucketEnd)}`,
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
    if (!globalSince || daily.length > 14) {
      list.push({ value: "active30", label: "30 active days" });
    }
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

  const [plotRef, { w: W, h: H }] = useElementSize<HTMLDivElement>(
    { w: 680, h: 216 },
    { w: 240, h: 160 },
  );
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
    // The first and last labels hang inward from the edge, so they reach further than a centred one.
    const minSpacingPx = 72;
    const rawStep = Math.max(1, Math.ceil(minSpacingPx / Math.max(slotW, 1)));
    const stride = Math.max(rawStep, Math.ceil((buckets.length - 1) / (target - 1)));
    const out: { idx: number; label: string }[] = [];
    for (let idx = 0; idx < buckets.length; idx += stride) {
      out.push({ idx, label: buckets[idx].shortLabel });
    }
    const lastIdx = buckets.length - 1;
    const prevIdx = out[out.length - 1]?.idx ?? -1;
    if (prevIdx !== lastIdx) {
      if ((lastIdx - prevIdx) * slotW >= minSpacingPx) {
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
                <strong>{fmtUsd(activeBucket.cost_usd)}</strong> · {fmtNum(activeBucket.sessions)}{" "}
                sessions · {fmtNum(activeBucket.turns)} turns
              </>
            ) : (
              "No spend"
            )}
          </span>
        ) : (
          <span class="chart-readout">
            <strong>{fmtUsd(windowTotal)}</strong> total ·{" "}
            <strong>{fmtUsd(avgPerBucket)}</strong>/{unit} · {activeDayCount} active{" "}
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

      <div class="daily-plot" ref={plotRef}>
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
              <line x1={padL} x2={W - padR} y1={avgY} y2={avgY} class="daily-avg-line" />
              <text x={W - padR + 6} y={avgLabelY} text-anchor="start" class="daily-avg-label">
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
    </div>
  );
}
