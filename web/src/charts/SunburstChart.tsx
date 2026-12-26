import { useMemo, useState } from "preact/hooks";
import { fmtUsd } from "../api";
import { CHART_COLORS, arcPath, shortLabel } from "./math";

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
        <svg
          viewBox="0 0 264 264"
          class="sunburst-svg"
          role="img"
          aria-label="Spend map by org and product"
        >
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
