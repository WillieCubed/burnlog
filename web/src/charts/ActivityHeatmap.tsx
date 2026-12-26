import { useMemo, useState } from "preact/hooks";
import { InsightsResp, fmtNum, fmtUsd } from "../api";
import { useElementSize } from "../hooks/useElementSize";
import { RichTooltip } from "../ui";
import { fmtLongDate, fmtShortDate } from "./math";

const WEEKDAYS = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
const HOUR_TICKS = [0, 6, 12, 18, 23];

interface HeatmapDatum {
  weekday: number;
  hour: number;
  cost_usd: number;
  turns: number;
  sessions: number;
}

function fmtHourRange(hour: number): string {
  const start = String(hour).padStart(2, "0");
  const end = String((hour + 1) % 24).padStart(2, "0");
  return `${start}:00–${end}:00`;
}

function fmtBlockStart(iso: string | null): { short: string; long: string } | null {
  if (!iso) return null;
  const datePart = iso.slice(0, 10);
  const timePart = iso.length >= 16 ? iso.slice(11, 16) : null;
  const shortDate = fmtShortDate(datePart);
  const longDate = fmtLongDate(datePart);
  return {
    short: shortDate,
    long: timePart ? `${longDate} at ${timePart} UTC` : longDate,
  };
}

function levelOf(cell: HeatmapDatum, maxCost: number, maxTurns: number): number {
  const hasActivity = cell.cost_usd > 0 || cell.turns > 0 || cell.sessions > 0;
  if (!hasActivity) return 0;
  let ratio = 0;
  if (maxCost > 0) {
    if (cell.cost_usd <= 0) return 1;
    ratio = cell.cost_usd / maxCost;
  } else if (maxTurns > 0) {
    ratio = cell.turns / maxTurns;
  } else {
    return 1;
  }
  // Square-root scaling prevents one high-spend hour from flattening the rest of the grid.
  const scaled = Math.sqrt(Math.max(0, Math.min(1, ratio)));
  if (scaled >= 0.78) return 4;
  if (scaled >= 0.52) return 3;
  if (scaled >= 0.28) return 2;
  return 1;
}

export function ActivityHeatmap({ insights }: { insights?: InsightsResp | null }) {
  const concurrency = insights?.concurrency ?? null;
  const [hoveredIdx, setHoveredIdx] = useState<number | null>(null);
  const [focusIdx, setFocusIdx] = useState(0);

  const { grid, maxCost, maxTurns, activeCells, peakCell } = useMemo(() => {
    const cells: HeatmapDatum[] = Array.from({ length: 168 }, (_, idx) => ({
      weekday: Math.floor(idx / 24),
      hour: idx % 24,
      cost_usd: 0,
      turns: 0,
      sessions: 0,
    }));
    if (concurrency) {
      for (const c of concurrency.heatmap) {
        if (c.weekday < 0 || c.weekday > 6 || c.hour < 0 || c.hour > 23) continue;
        const idx = c.weekday * 24 + c.hour;
        cells[idx] = {
          weekday: c.weekday,
          hour: c.hour,
          cost_usd: c.cost_usd,
          turns: c.turns,
          sessions: c.sessions,
        };
      }
    }
    let mCost = 0;
    let mTurns = 0;
    let active = 0;
    let peak: HeatmapDatum | null = null;
    for (const c of cells) {
      if (c.cost_usd > mCost) mCost = c.cost_usd;
      if (c.turns > mTurns) mTurns = c.turns;
      if (c.cost_usd > 0 || c.turns > 0 || c.sessions > 0) {
        active += 1;
        if (
          !peak ||
          c.cost_usd > peak.cost_usd ||
          (c.cost_usd === peak.cost_usd && c.turns > peak.turns)
        ) {
          peak = c;
        }
      }
    }
    return { grid: cells, maxCost: mCost, maxTurns: mTurns, activeCells: active, peakCell: peak };
  }, [concurrency]);

  const activeCell = hoveredIdx !== null ? grid[hoveredIdx] ?? null : null;
  const peakStart = fmtBlockStart(concurrency?.peak_block_start_iso ?? null);

  const [plotRef, { w: W }] = useElementSize<HTMLDivElement>({ w: 491, h: 154 }, { w: 200, h: 1 });
  const padL = 34;
  const padT = 4;
  const padR = 4;
  const gap = W < 400 ? 2 : 3;
  const cellSize = (W - padL - padR - 23 * gap) / 24;
  const step = cellSize + gap;
  const padB = 20;
  const gridW = 24 * cellSize + 23 * gap;
  const gridH = 7 * cellSize + 6 * gap;
  const H = padT + gridH + padB;

  return (
    <div class="card heatmap-card">
      <div class="panel-head">
        <span class="panel-title-wrap">
          <h2 class="panel-title">Activity &amp; concurrency</h2>
          <RichTooltip
            title="Activity"
            body="Your busiest times of the week, in UTC."
          />
        </span>
      </div>

      {!concurrency || activeCells === 0 ? (
        <div class="empty-state">
          {insights ? "No activity recorded for this filter." : "Activity data unavailable."}
        </div>
      ) : (
        <>
          <div class="heatmap-stats">
            <div class="heatmap-stat">
              <span class="heatmap-stat-label">Peak 5h block</span>
              <strong class="heatmap-stat-val">
                {fmtNum(concurrency.peak_block_concurrency)}x
                {peakStart && (
                  <span class="heatmap-stat-note" title={peakStart.long}>
                    {" "}
                    · {peakStart.short}
                  </span>
                )}
              </strong>
            </div>
            <div class="heatmap-stat">
              <span class="heatmap-stat-label">Avg 5h block</span>
              <strong class="heatmap-stat-val">
                {fmtNum(concurrency.avg_block_concurrency, 2)}x
              </strong>
            </div>
          </div>

          <div class="heatmap-readout-row" aria-live="polite">
            {activeCell ? (
              <span class="chart-readout">
                <strong>
                  {WEEKDAYS[activeCell.weekday]} {fmtHourRange(activeCell.hour)} UTC
                </strong>{" "}
                ·{" "}
                {activeCell.cost_usd > 0 || activeCell.turns > 0 ? (
                  <>
                    <strong>{fmtUsd(activeCell.cost_usd)}</strong> ·{" "}
                    {fmtNum(activeCell.sessions)}{" "}
                    {activeCell.sessions === 1 ? "session" : "sessions"} ·{" "}
                    {fmtNum(activeCell.turns)} {activeCell.turns === 1 ? "turn" : "turns"}
                  </>
                ) : (
                  "No activity"
                )}
              </span>
            ) : (
              <span class="chart-readout">
                {peakCell ? (
                  <>
                    Peak hour{" "}
                    <strong>
                      {WEEKDAYS[peakCell.weekday]} {String(peakCell.hour).padStart(2, "0")}:00 UTC
                    </strong>{" "}
                    (
                    {peakCell.cost_usd > 0
                      ? fmtUsd(peakCell.cost_usd)
                      : `${fmtNum(peakCell.turns)} ${peakCell.turns === 1 ? "turn" : "turns"}`}
                    ) · {activeCells} active hrs
                  </>
                ) : (
                  "No activity"
                )}
              </span>
            )}
          </div>

          <div ref={plotRef} class="heatmap-wrap">
            <svg
              viewBox={`0 0 ${W} ${H}`}
              class="heatmap-svg"
              role="group"
              aria-label="Activity by UTC weekday and hour. Use the arrow keys to move."
              onMouseLeave={() => setHoveredIdx(null)}
            >
              {WEEKDAYS.map((day, wd) => (
                <text
                  key={day}
                  x={padL - 7}
                  y={padT + wd * step + cellSize / 2 + 3.5}
                  text-anchor="end"
                  class="heatmap-axis"
                >
                  {day}
                </text>
              ))}

              {grid.map((cell, idx) => {
                const lvl = levelOf(cell, maxCost, maxTurns);
                const x = padL + cell.hour * step;
                const y = padT + cell.weekday * step;
                const isActive = hoveredIdx === idx;
                const aria =
                  cell.cost_usd > 0 || cell.turns > 0
                    ? `${WEEKDAYS[cell.weekday]} ${fmtHourRange(cell.hour)} UTC: ${fmtUsd(cell.cost_usd)}, ${fmtNum(cell.sessions)} sessions, ${fmtNum(cell.turns)} turns`
                    : `${WEEKDAYS[cell.weekday]} ${fmtHourRange(cell.hour)} UTC: No activity`;
                return (
                  <rect
                    key={idx}
                    x={x}
                    y={y}
                    width={cellSize}
                    height={cellSize}
                    rx={Math.min(3, cellSize / 4)}
                    class={`heatmap-cell heat-lvl-${lvl}${isActive ? " active" : ""}`}
                    role="img"
                    tabIndex={idx === focusIdx ? 0 : -1}
                    aria-label={aria}
                    onKeyDown={(e) => {
                      // Cells are ordered by weekday, then hour.
                      const move = { ArrowLeft: -1, ArrowRight: 1, ArrowUp: -24, ArrowDown: 24 }[e.key];
                      if (move === undefined) return;
                      e.preventDefault();
                      const next = Math.min(grid.length - 1, Math.max(0, idx + move));
                      setFocusIdx(next);
                      const cells = e.currentTarget.parentElement?.querySelectorAll<SVGRectElement>(".heatmap-cell");
                      cells?.[next]?.focus();
                    }}
                    onMouseEnter={() => setHoveredIdx(idx)}
                    onFocus={() => setHoveredIdx(idx)}
                    onBlur={() => setHoveredIdx((prev) => (prev === idx ? null : prev))}
                  />
                );
              })}

              {HOUR_TICKS.map((hr) => {
                const x = padL + hr * step + cellSize / 2;
                const anchor = hr === 0 ? "start" : hr === 23 ? "end" : "middle";
                const textX = hr === 0 ? padL : hr === 23 ? padL + gridW : x;
                return (
                  <text
                    key={hr}
                    x={textX}
                    y={padT + gridH + 14}
                    text-anchor={anchor}
                    class="heatmap-axis"
                  >
                    {String(hr).padStart(2, "0")}
                  </text>
                );
              })}
            </svg>
          </div>

          <div class="heatmap-footer">
            <span class="heatmap-tz">Times in UTC</span>
            <div class="heatmap-legend" aria-hidden="true">
              <span>Less</span>
              {[0, 1, 2, 3, 4].map((lvl) => (
                <span key={lvl} class={`heatmap-swatch heat-lvl-${lvl}`} />
              ))}
              <span>More</span>
            </div>
          </div>
        </>
      )}
    </div>
  );
}
