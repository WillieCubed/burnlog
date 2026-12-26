import { useEffect, useId, useMemo, useRef, useState } from "preact/hooks";
import { fmtNum, fmtUsd } from "../api";
import {
  CHART_COLORS,
  LayoutRect,
  fmtWholeUsd,
  layoutSquarified,
  sanitizeSvgId,
  shortLabel,
} from "./math";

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

interface ClipDef {
  id: string;
  x: number;
  y: number;
  w: number;
  h: number;
}

interface LaidOutGroup {
  type: "group";
  node: TreemapNode;
  color: string;
  depth: number;
  rx: number;
  ry: number;
  rw: number;
  rh: number;
  headerH: number;
  radius: number;
  fillPct: string;
  strokePct: string;
  title: string;
  valText: string;
  headerClip: string;
  children: LaidOutItem[];
}

interface LaidOutLeaf {
  type: "leaf";
  node: TreemapNode;
  color: string;
  depth: number;
  rx: number;
  ry: number;
  rw: number;
  rh: number;
  leafRadius: number;
  fillOpacity: number;
  showFull: boolean;
  showCompact: boolean;
  displayLabel: string;
  subLabel: string;
  leafClip: string | null;
}

type LaidOutItem = LaidOutGroup | LaidOutLeaf;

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
  const clipPrefix = `tm-${sanitizeSvgId(useId())}`;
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

  // Layout is decoupled from hoveredKey so hover transitions never recompute squarified geometry.
  const { items, clips } = useMemo(() => {
    const clipDefs: ClipDef[] = [];
    let clipSeq = 0;

    const nextClip = (x: number, y: number, w: number, h: number): string => {
      const id = `${clipPrefix}-c${clipSeq++}`;
      clipDefs.push({ id, x, y, w: Math.max(0, w), h: Math.max(0, h) });
      return id;
    };

    const buildItem = (
      rect: LayoutRect<TreemapNode>,
      color: string,
      depth: number,
      siblingRank: number,
    ): LaidOutItem | null => {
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
        const laidOutChildren: LaidOutItem[] = [];
        innerRects.forEach((childRect, ci) => {
          const built = buildItem(childRect, color, depth + 1, ci);
          if (built) laidOutChildren.push(built);
        });
        return {
          type: "group",
          node,
          color,
          depth,
          rx,
          ry,
          rw,
          rh,
          headerH,
          radius,
          fillPct,
          strokePct,
          title: shortLabel(node.label, titleChars),
          valText,
          headerClip,
          children: laidOutChildren,
        };
      }

      const leafRadius = depth === 0 ? 10 : depth === 1 ? 7 : 5;
      const fillOpacity = siblingRank === 0 ? 1 : siblingRank === 1 ? 0.9 : 0.82;
      const showFull = immersive ? rw >= 92 && rh >= 40 : rw >= 104 && rh >= 44;
      const showCompact = !showFull && rw >= 54 && rh >= 24;
      const maxChars = Math.max(4, Math.floor((rw - 16) / 6.7));
      const leafClip = showFull || showCompact ? nextClip(rx + 4, ry + 2, rw - 8, rh - 4) : null;
      return {
        type: "leaf",
        node,
        color,
        depth,
        rx,
        ry,
        rw,
        rh,
        leafRadius,
        fillOpacity,
        showFull,
        showCompact,
        displayLabel: shortLabel(node.label, maxChars),
        subLabel: `${fmtWholeUsd(node.value)} · ${node.sharePct.toFixed(1)}%`,
        leafClip,
      };
    };

    const topRects = layoutSquarified(nodes.slice(0, 24), 0, 0, W, H);
    const out: LaidOutItem[] = [];
    topRects.forEach((rect, i) => {
      const color = rect.item.key.startsWith("unmapped")
        ? "var(--wc-chart-6)"
        : CHART_COLORS[i % CHART_COLORS.length];
      const built = buildItem(rect, color, 0, 0);
      if (built) out.push(built);
    });
    return { items: out, clips: clipDefs };
  }, [nodes, W, H, immersive, clipPrefix]);

  if (nodes.length === 0) return null;

  const isExactActive = (key: string) => hoveredKey !== null && hoveredKey === key;
  const isInHoveredBranch = (key: string) =>
    hoveredKey !== null &&
    (hoveredKey === key || hoveredKey.startsWith(`${key}/`) || key.startsWith(`${hoveredKey}/`));

  const renderItem = (item: LaidOutItem) => {
    const { node, color, depth, rx, ry, rw, rh } = item;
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

    if (item.type === "group") {
      const groupCls = `treemap-group depth-${depth}${exact ? " active" : ""}${dim && depth === 0 ? " treemap-dim" : ""}`;
      return (
        <g key={node.key} class={groupCls} data-kind={node.kind} data-key={node.key}>
          <rect
            x={rx}
            y={ry}
            width={rw}
            height={rh}
            rx={item.radius}
            class="treemap-group-bg"
            fill={`color-mix(in srgb, ${color} ${item.fillPct}, var(--wc-card))`}
            stroke={`color-mix(in srgb, ${color} ${item.strokePct}, transparent)`}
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
            <rect x={rx} y={ry} width={rw} height={item.headerH} rx={item.radius} fill="transparent" />
            <g clip-path={`url(#${item.headerClip})`}>
              <text
                x={rx + 9}
                y={ry + (depth === 0 ? 17 : 15)}
                class={depth === 0 ? "treemap-group-title" : "treemap-group-title sub"}
              >
                {item.title}
              </text>
              {item.valText && (
                <text
                  x={rx + rw - 9}
                  y={ry + (depth === 0 ? 17 : 15)}
                  text-anchor="end"
                  class={depth === 0 ? "treemap-group-val" : "treemap-group-val sub"}
                >
                  {item.valText}
                </text>
              )}
            </g>
          </g>
          {item.children.map(renderItem)}
        </g>
      );
    }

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
          rx={item.leafRadius}
          fill={color}
          fill-opacity={item.fillOpacity}
          stroke="var(--wc-card)"
          stroke-width="1.25"
        />
        {item.showFull && item.leafClip && (
          <g clip-path={`url(#${item.leafClip})`}>
            <text x={rx + 10} y={ry + 21} class="treemap-text treemap-title">
              {item.displayLabel}
            </text>
            <text x={rx + 10} y={ry + 38} class="treemap-text treemap-sub">
              {item.subLabel}
            </text>
          </g>
        )}
        {item.showCompact && item.leafClip && (
          <g clip-path={`url(#${item.leafClip})`}>
            <text x={rx + 8} y={ry + rh / 2 + 4} class="treemap-text treemap-compact">
              {item.displayLabel}
            </text>
          </g>
        )}
      </g>
    );
  };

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
          {items.map(renderItem)}
        </g>
      </svg>
    </div>
  );
}
