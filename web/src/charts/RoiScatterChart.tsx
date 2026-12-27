import { useId, useMemo } from "preact/hooks";
import { fmtNum, fmtUsd } from "../api";
import { useElementSize } from "../hooks/useElementSize";
import { RichTooltip, splitScopedLabel } from "../ui";
import {
  LabelBox,
  LabelPlacement,
  chooseLabelPlacement,
  fmtCompactCount,
  fmtCompactUsd,
  logTicks,
  sanitizeSvgId,
} from "./math";

export interface ScatterRow {
  repo_label: string;
  is_git_repo: boolean;
  spend_usd: number;
  active_hours: number;
  messages?: number;
  commits: number;
  merged_prs: number;
  deliverables?: number;
  cost_per_commit: number | null;
  cost_per_merged_pr: number | null;
  cost_per_hour: number | null;
  cost_per_message?: number | null;
  cost_per_deliverable?: number | null;
  net_loc: number;
}

export type RoiMetric = "commits" | "prs" | "hours" | "messages" | "outcomes";

const ISO_RATE_CANDIDATES = [0.05, 0.2, 1, 5, 20, 100, 500, 2000];

const H = 268;
const padL = 56;
const padR = 54;
const padT = 26;
const padB = 34;
const plotH = H - padT - padB;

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

/** One project on the chart. Shape as well as color separates the two kinds, so neither needs color vision. */
function ScatterMark(props: { cx: number; cy: number; r: number; expensive: boolean; active?: boolean }) {
  const { cx, cy, r, expensive, active = false } = props;
  const stroke = { stroke: "var(--wc-card)", "stroke-width": active ? "2.5" : "1.5" };
  if (!expensive) return <circle cx={cx} cy={cy} r={r} fill="var(--wc-chart-1)" {...stroke} />;
  const side = r * 1.8;
  return (
    <rect
      x={cx - side / 2}
      y={cy - side / 2}
      width={side}
      height={side}
      rx="1.5"
      transform={`rotate(45 ${cx} ${cy})`}
      fill="var(--wc-chart-2)"
      {...stroke}
    />
  );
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
  if (metric === "messages") {
    return {
      title: "Spend vs. messages",
      xLabel: "Messages",
      unit: "msg",
      isoSuffix: "/msg",
      xVal: (r: ScatterRow) => r.messages ?? 0,
      rateVal: (r: ScatterRow) => r.cost_per_message ?? null,
    };
  }
  if (metric === "outcomes") {
    return {
      title: "Spend vs. deliverables",
      xLabel: "Deliverables",
      unit: "deliverable",
      isoSuffix: "/d",
      xVal: (r: ScatterRow) => r.deliverables ?? 0,
      rateVal: (r: ScatterRow) => r.cost_per_deliverable ?? null,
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
  const clipId = `roi-plot-${sanitizeSvgId(useId())}`;
  const cfg = roiMetricConfig(metric);
  const [plotRef, { w: W }] = useElementSize<HTMLDivElement>({ w: 1000, h: H }, { w: 240, h: 1 });
  const plotW = W - padL - padR;
  const labelBounds = {
    left: padL + 4,
    right: W - padR - 4,
    top: padT + 4,
    bottom: padT + plotH - 4,
  };

  const pts = useMemo(() => {
    const positive = rows.filter((r) => r.spend_usd > 0 && cfg.xVal(r) > 0);
    const mapped = positive.filter((r) => !r.repo_label.startsWith("unmapped") && r.spend_usd >= 1);
    if (mapped.length > 0) {
      return mapped;
    }
    return positive;
  }, [rows, metric]);

  const { xAxis, yAxis } = useMemo(() => {
    if (pts.length === 0) {
      return {
        xAxis: logTicks(1, 10),
        yAxis: logTicks(1, 10),
      };
    }
    const minX = Math.min(...pts.map((p) => cfg.xVal(p)));
    const maxX = Math.max(...pts.map((p) => cfg.xVal(p)));
    const minS = Math.min(...pts.map((p) => p.spend_usd));
    const maxS = Math.max(...pts.map((p) => p.spend_usd));
    return {
      xAxis: logTicks(minX, maxX),
      yAxis: logTicks(minS, maxS),
    };
  }, [pts, metric]);

  const xOf = (v: number) =>
    padL + ((Math.log10(v) - xAxis.minPow) / (xAxis.maxPow - xAxis.minPow)) * plotW;
  const yOf = (s: number) =>
    padT + plotH - ((Math.log10(s) - yAxis.minPow) / (yAxis.maxPow - yAxis.minPow)) * plotH;

  // Pick up to 5 key points to label without overlapping each other or dots.
  const placements = useMemo(() => {
    const out = new Map<string, LabelPlacement>();
    if (pts.length === 0) return out;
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
    for (const c of candidates) {
      if (out.has(c.repo_label) || out.size >= 5) continue;
      const short = c.repo_label.split("/").pop() ?? c.repo_label;
      const ownDots = dotBoxes.filter((_, i) => pts[i].repo_label !== c.repo_label);
      const choice = chooseLabelPlacement(
        xOf(cfg.xVal(c)),
        yOf(c.spend_usd),
        short,
        labelBounds,
        placed,
        ownDots,
      );
      if (choice) {
        placed.push(choice.box);
        out.set(c.repo_label, choice);
      }
    }
    return out;
  }, [pts, metric, W, xAxis.minPow, xAxis.maxPow, yAxis.minPow, yAxis.maxPow]);

  const isoRates = useMemo(
    () => (pts.length === 0 ? [] : chooseIsoRates(pts.map((p) => cfg.rateVal(p) ?? 0))),
    [pts, metric],
  );

  if (pts.length === 0) return null;

  const activeRow = hoveredRepo ? pts.find((p) => p.repo_label === hoveredRepo) ?? null : null;
  const activeScoped = activeRow ? splitScopedLabel(activeRow.repo_label) : null;
  const activeRate = activeRow ? cfg.rateVal(activeRow) : null;
  const activeX = activeRow ? cfg.xVal(activeRow) : 0;

  return (
    <div class="card scatter-wrap" onMouseLeave={() => onHover(null)}>
      <div class="panel-head">
        <span class="panel-title-wrap">
          <h2 class="panel-title">{cfg.title}</h2>
          <RichTooltip title={cfg.title} body={note} />
        </span>
        {activeRow && activeScoped && (
          <span class="chart-readout">
            <strong>{activeScoped.primary}</strong>
            {activeScoped.secondary ? ` (${activeScoped.secondary})` : ""} ·{" "}
            <strong>{fmtUsd(activeRow.spend_usd)}</strong> ·{" "}
            {metric === "hours" ? fmtNum(activeX, 1) : fmtNum(activeX)}{" "}
            {metric === "hours" ? "hrs" : cfg.xLabel.toLowerCase()} ·{" "}
            <strong>{activeRate !== null ? `${fmtUsd(activeRate)}/${cfg.unit}` : "—"}</strong>
          </span>
        )}
      </div>
      <div class="scatter-legend">
        {[false, true].map((expensive) => (
          <span key={String(expensive)}>
            <svg width="16" height="16" aria-hidden="true">
              <ScatterMark cx={8} cy={8} r={5.5} expensive={expensive} />
            </svg>
            {expensive ? "Expensive" : "Typical"}
          </span>
        ))}
      </div>
      <div ref={plotRef}>
        <svg viewBox={`0 0 ${W} ${H}`} class="scatter-svg" role="img" aria-label={`${cfg.title} scatter plot`}>
          <defs>
            <clipPath id={clipId}>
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
                <line x1={x} x2={x} y1={padT} y2={padT + plotH} class="svg-grid" />
                <text x={x} y={padT + plotH + 16} text-anchor="middle" class="svg-axis">
                  {metric === "hours" && t < 1 ? t.toString() : fmtCompactCount(t)}
                </text>
              </g>
            );
          })}

          <g clip-path={`url(#${clipId})`}>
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
            const outlier =
              rate !== null && medianRate !== null && medianRate > 0 && rate >= medianRate * 2;
            const isActive = hoveredRepo === p.repo_label;
            const isDim = hoveredRepo !== null && !isActive;
            const r = isActive ? 8.5 : 6.2;
            const short = p.repo_label.split("/").pop() ?? p.repo_label;
            const placement =
              placements.get(p.repo_label) ??
              (isActive ? chooseLabelPlacement(cx, cy, short, labelBounds, [], [], false) : null);
            return (
              <g
                key={p.repo_label}
                class={isDim ? "scatter-pt dim" : "scatter-pt"}
                tabIndex={0}
                role="button"
                aria-label={`${p.repo_label}: ${fmtUsd(p.spend_usd)}, ${metric === "hours" ? fmtNum(xv, 1) : fmtNum(xv)} ${cfg.xLabel.toLowerCase()}${outlier ? ", expensive" : ""}`}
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
                <ScatterMark cx={cx} cy={cy} r={r} expensive={outlier} active={isActive} />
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
    </div>
  );
}
