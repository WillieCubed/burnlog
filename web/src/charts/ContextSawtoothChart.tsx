import { useEffect, useMemo, useRef, useState } from "preact/hooks";
import { fmtNum, fmtTok, fmtUsd } from "../api";
import { useElementSize } from "../hooks/useElementSize";
import { RichTooltip } from "../ui";
import { niceTokCeiling } from "./math";

export interface SawtoothEntry {
  idx: number;
  turnId: string;
  model: string;
  ctx: number;
  costUsd: number;
  compacted: boolean;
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
  const [plotRef, { w: W }] = useElementSize<HTMLDivElement>(
    { w: 760, h: height },
    { w: 240, h: 1 },
  );
  const [hoverIdx, setHoverIdx] = useState<number | null>(null);

  useEffect(() => {
    setHoverIdx(null);
  }, [entries]);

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
  }, [sampled, maxTurn, ceiling, plotW, plotH]);

  const areaPath = useMemo(() => {
    if (sampled.length === 0) return "";
    const first = sampled[0];
    const last = sampled[sampled.length - 1];
    return `${linePath} L ${xOf(last.idx).toFixed(1)} ${(padT + plotH).toFixed(1)} L ${xOf(first.idx).toFixed(1)} ${(padT + plotH).toFixed(1)} Z`;
  }, [linePath, sampled, maxTurn, plotW, plotH]);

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

  const xTickValues = (W < 480 ? [0, 0.5, 1] : [0, 0.25, 0.5, 0.75, 1]).map((f) =>
    Math.round(maxTurn * f),
  );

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
      <div ref={plotRef}>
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
    </div>
  );
}
