import { useEffect, useId, useMemo, useRef, useState } from "preact/hooks";
import { fmtNum, fmtUsd } from "../api";
import {
  CHART_COLORS,
  LayoutRect,
  fmtWholeUsd,
  sanitizeSvgId,
  shortLabel,
  BoxLabel,
  fitBoxLabel,
  layoutLabeled,
  MeasureLabel,
} from "./math";
import { IconArrowLeft } from "../icons";

// Each level is one group padding tighter than its parent, so nested corners stay parallel.
const GROUP_PAD = 4;
const BOX_RADII = [12, 8, 4];

export interface TreemapNode {
  key: string;
  /** "more" stands for several boxes too small to label. */
  kind: "org" | "product" | "repo" | "more";
  label: string;
  pathLabel: string;
  value: number;
  sharePct: number;
  sessions: number;
  tokens: number;
  drillable: boolean;
  children?: TreemapNode[];
}

export type SelectableNode = TreemapNode & { kind: "org" | "product" | "repo" };

interface OpenedBoxes {
  /** The chart data these boxes came from. New data closes them. */
  source: TreemapNode[];
  title: string;
  color: string | null;
  nodes: TreemapNode[];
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
  label: BoxLabel | null;
  leafClip: string | null;
}

type LaidOutItem = LaidOutGroup | LaidOutLeaf;

function boxGap(depth: number): number {
  return depth === 0 ? 4 : depth === 1 ? 3 : 2.5;
}

const LABEL_FONTS = { name: "600 13px", sub: "500 11.5px" };
let labelCanvas: CanvasRenderingContext2D | null = null;
const labelWidths = new Map<string, number>();

/** Measure in the chart's own typeface, because an average width clips names such as "Unmapped". */
const measureLabel: MeasureLabel = (text, line) => {
  const key = `${line}:${text}`;
  const known = labelWidths.get(key);
  if (known !== undefined) return known;
  labelCanvas ??= document.createElement("canvas").getContext("2d");
  if (!labelCanvas) return text.length * 7;
  labelCanvas.font = `${LABEL_FONTS[line]} "Atkinson Hyperlegible Next", sans-serif`;
  const width = labelCanvas.measureText(text).width;
  if (document.fonts.status === "loaded") labelWidths.set(key, width);
  return width;
};

function labelFor(node: TreemapNode, width: number, height: number): BoxLabel | null {
  const usd = fmtWholeUsd(node.value);
  return fitBoxLabel(node.label, [`${usd} · ${node.sharePct.toFixed(1)}%`, usd], width, height, measureLabel);
}

function combineNodes(parent: TreemapNode | null, nodes: TreemapNode[]): TreemapNode {
  const total = (pick: (n: TreemapNode) => number) => nodes.reduce((sum, n) => sum + pick(n), 0);
  const label = `${nodes.length} more`;
  return {
    key: `${parent ? `${parent.key}/` : ""}(more)`,
    kind: "more",
    label,
    pathLabel: parent ? `${parent.pathLabel} › ${label}` : label,
    value: total((n) => n.value),
    sharePct: total((n) => n.sharePct),
    sessions: total((n) => n.sessions),
    tokens: total((n) => n.tokens),
    drillable: true,
    children: nodes,
  };
}

function layoutNodes(
  nodes: TreemapNode[],
  parent: TreemapNode | null,
  depth: number,
  x: number,
  y: number,
  w: number,
  h: number,
): LayoutRect<TreemapNode>[] {
  const gap = boxGap(depth);
  return layoutLabeled(
    nodes,
    x,
    y,
    w,
    h,
    (smallest) => combineNodes(parent, smallest),
    (rect) => labelFor(rect.item, rect.w - gap, rect.h - gap) !== null,
  );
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
  onSelect: (node: SelectableNode) => void;
}) {
  const wrapRef = useRef<HTMLDivElement | null>(null);
  const clipPrefix = `tm-${sanitizeSvgId(useId())}`;
  const [size, setSize] = useState<{ w: number; h: number }>({ w: 1000, h: 560 });

  const [openedStack, setOpenedStack] = useState<OpenedBoxes[]>([]);
  const openedBoxes = openedStack.filter((o) => o.source === nodes);
  const opened = openedBoxes[openedBoxes.length - 1] ?? null;

  useEffect(() => {
    const el = wrapRef.current;
    if (!el) return;
    const update = () => {
      const rect = el.getBoundingClientRect();
      if (rect.width > 0 && rect.height > 0) {
        setSize({
          w: Math.max(240, Math.round(rect.width)),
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
  }, []);

  const { w: W, h: H } = size;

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
      const gap = boxGap(depth);
      const rx = rect.x + gap / 2;
      const ry = rect.y + gap / 2;
      const rw = Math.max(0, rect.w - gap);
      const rh = Math.max(0, rect.h - gap);
      if (rw < 3 || rh < 3) return null;

      const children = node.children ?? [];
      const canNest =
        node.kind !== "more" &&
        children.length > 0 &&
        ((depth === 0 && rw >= 96 && rh >= 64) ||
          (depth === 1 && rw >= 112 && rh >= 72 && children.length >= 2));

      if (canNest) {
        const headerH = depth === 0 ? 26 : 22;
        const pad = GROUP_PAD;
        const radius = BOX_RADII[depth] ?? 4;
        const fillPct = depth === 0 ? "15%" : "26%";
        const strokePct = depth === 0 ? "45%" : "58%";
        const valText = rw >= 165 ? fmtWholeUsd(node.value) : "";
        const valReserve = valText ? valText.length * 6.6 + 14 : 0;
        const availTitleW = rw - 16 - valReserve;
        const charW = depth === 0 ? 7.0 : 6.4;
        const titleChars = Math.max(4, Math.floor(availTitleW / charW));
        const headerClip = nextClip(rx + 6, ry, rw - 12, headerH);
        const innerRects = layoutNodes(
          children,
          node,
          depth + 1,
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

      const leafRadius = BOX_RADII[depth] ?? 4;
      const fillOpacity = siblingRank === 0 ? 1 : siblingRank === 1 ? 0.9 : 0.82;
      const label = labelFor(node, rw, rh);
      const leafClip = label ? nextClip(rx + 4, ry + 2, rw - 8, rh - 4) : null;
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
        label,
        leafClip,
      };
    };

    const colors = new Map(
      nodes.map((n, i) => [
        n.key,
        n.key.startsWith("unmapped") ? "var(--wc-chart-6)" : CHART_COLORS[i % CHART_COLORS.length],
      ]),
    );
    const topRects = layoutNodes(opened?.nodes ?? nodes, null, 0, 0, 0, W, H);
    const out: LaidOutItem[] = [];
    topRects.forEach((rect, i) => {
      const color = opened?.color ?? colors.get(rect.item.key) ?? "var(--wc-chart-6)";
      const built = buildItem(rect, color, 0, opened?.color ? i : 0);
      if (built) out.push(built);
    });
    return { items: out, clips: clipDefs };
  }, [nodes, opened, W, H, clipPrefix]);

  if (nodes.length === 0) return null;

  const isExactActive = (key: string) => hoveredKey !== null && hoveredKey === key;
  const isInHoveredBranch = (key: string) =>
    hoveredKey !== null &&
    (hoveredKey === key || hoveredKey.startsWith(`${key}/`) || key.startsWith(`${hoveredKey}/`));

  const renderLabel = ({ rx, ry, rw, rh }: LaidOutLeaf, label: BoxLabel) => {
    if (label.direction === "down") {
      return (
        <text transform={`translate(${rx + rw / 2 - 4} ${ry + 9}) rotate(90)`} class="treemap-text">
          <tspan class="treemap-title">{label.text}</tspan>
          {label.sub && (
            <tspan class="treemap-sub" dx="8">
              {label.sub}
            </tspan>
          )}
        </text>
      );
    }
    const top = label.lines.length === 1 && rh < 40 ? ry + rh / 2 + 4.5 : ry + 21;
    return (
      <>
        {label.lines.map((line, i) => (
          <text key={i} x={rx + 9} y={top + i * 16} class="treemap-text treemap-title">
            {line}
          </text>
        ))}
        {label.sub && (
          <text x={rx + 9} y={top + label.lines.length * 17} class="treemap-text treemap-sub">
            {label.sub}
          </text>
        )}
      </>
    );
  };

  const renderItem = (item: LaidOutItem) => {
    const { node, color, depth, rx, ry, rw, rh } = item;
    const exact = isExactActive(node.key);
    const inBranch = isInHoveredBranch(node.key);
    const dim = hoveredKey !== null && !inBranch;

    const handleEnter = (e: Event) => {
      e.stopPropagation();
      onHover(node);
    };
    const select = () => {
      if (node.kind === "more") {
        onHover(null);
        const more: OpenedBoxes = {
          source: nodes,
          title: node.pathLabel,
          color: depth === 0 ? opened?.color ?? null : color,
          nodes: node.children ?? [],
        };
        setOpenedStack([...openedBoxes, more]);
      } else if (node.drillable) {
        onSelect(node as SelectableNode);
      }
    };
    const handleSelect = (e: Event) => {
      e.stopPropagation();
      select();
    };
    const handleKeyDown = (e: KeyboardEvent) => {
      if (!node.drillable) return;
      if (e.key === "Enter" || e.key === " ") {
        e.preventDefault();
        e.stopPropagation();
        select();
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

    const isMore = node.kind === "more";
    const leafCls = `treemap-leaf${isMore ? " treemap-more" : ""}${exact ? " active" : ""}${dim && depth === 0 ? " treemap-dim" : dim ? " treemap-leaf-dim" : ""}`;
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
          fill={isMore ? `color-mix(in srgb, ${color} 26%, var(--wc-card))` : color}
          fill-opacity={isMore ? 1 : item.fillOpacity}
          stroke="var(--wc-card)"
          stroke-width="1.25"
        />
        {item.label && item.leafClip && (
          <g clip-path={`url(#${item.leafClip})`}>{renderLabel(item, item.label)}</g>
        )}
      </g>
    );
  };

  return (
    <div class={immersive ? "treemap immersive" : "treemap"} onMouseLeave={() => onHover(null)}>
      {opened && (
        <div class="treemap-opened">
          <button
            type="button"
            class="btn btn-compact"
            onClick={() => setOpenedStack(openedBoxes.slice(0, -1))}
          >
            <IconArrowLeft size={14} />
            <span>Back</span>
          </button>
          <span class="treemap-opened-title">{opened.title}</span>
        </div>
      )}
      <div ref={wrapRef} class="treemap-wrap">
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
        <g key={`${zoomKey ?? "root"}:${openedBoxes.length}`} class="treemap-stage">
          {items.map(renderItem)}
        </g>
      </svg>
      </div>
    </div>
  );
}
