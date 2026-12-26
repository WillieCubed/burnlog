import { Fragment } from "preact";
import { useMemo, useState } from "preact/hooks";
import { InsightsResp, ProjectsResp, fmtNum, fmtTok, fmtUsd } from "../api";
import { TreemapChart, TreemapNode } from "../charts";
import { SortDir, SortHeader, TableSearch, toggleSort } from "../components/TableControls";
import { RANGE_PRESETS } from "../hooks/useTabData";
import {
  IconArrowLeft,
  IconCheck,
  IconChevronRight,
  IconCopy,
  IconMaximize,
  IconMinimize,
} from "../icons";
import { RichTooltip, formatSlugName, splitScopedLabel } from "../ui";

type ProjectSortKey = "label" | "sessions" | "tokens" | "cost_usd";

function slugOf(key: string): string {
  const parts = key.split("/");
  return parts[parts.length - 1] ?? key;
}

const WORK_MODE_META: Record<string, { label: string; color: string }> = {
  code: { label: "Code", color: "var(--wc-chart-1)" },
  writing: { label: "Writing", color: "var(--wc-chart-2)" },
  research: { label: "Research", color: "var(--wc-chart-3)" },
  design: { label: "Design", color: "var(--wc-chart-4)" },
  ops: { label: "Planning & ops", color: "var(--wc-chart-5)" },
  general: { label: "General", color: "var(--wc-chart-6)" },
};

function workModeLabel(mode: string): string {
  const key = mode.trim().toLowerCase();
  if (WORK_MODE_META[key]) return WORK_MODE_META[key].label;
  const spaced = mode.replace(/_/g, " ").trim();
  return spaced ? spaced[0].toUpperCase() + spaced.slice(1) : mode;
}

function workModeColor(mode: string): string {
  const key = mode.trim().toLowerCase();
  return WORK_MODE_META[key]?.color ?? "var(--wc-chart-6)";
}

export function ProjectsView({
  data,
  tree,
  insights,
  scopePrefix,
  copiedPath,
  immersive,
  activePreset,
  onToggleImmersive,
  onSelectPreset,
  onCopy,
  onSelectNode,
  onDrill,
  onJumpLevel,
  onClearScope,
}: {
  data: ProjectsResp;
  tree: { org: ProjectsResp; product: ProjectsResp; repo: ProjectsResp } | null;
  insights?: InsightsResp | null;
  scopePrefix: string | null;
  copiedPath: string | null;
  immersive: boolean;
  activePreset: string | null;
  onToggleImmersive: () => void;
  onSelectPreset: (days: number | null) => void;
  onCopy: (p: string) => void;
  onSelectNode: (kind: "org" | "product" | "repo", key: string) => void;
  onDrill: (rowKey: string) => void;
  onJumpLevel: (nextLevel: "org" | "product" | "repo", nextScope: string | null) => void;
  onClearScope: () => void;
}) {
  const [sortKey, setSortKey] = useState<ProjectSortKey>("cost_usd");
  const [sortDir, setSortDir] = useState<SortDir>("desc");
  const [hoveredNode, setHoveredNode] = useState<TreemapNode | null>(null);
  const [hoveredRowKey, setHoveredRowKey] = useState<string | null>(null);
  const [tableQuery, setTableQuery] = useState("");

  const handleSort = (col: ProjectSortKey) => {
    const [k, d] = toggleSort(sortKey, sortDir, col, col === "label" ? "asc" : "desc");
    setSortKey(k);
    setSortDir(d);
  };

  const rows = useMemo(() => {
    const filtered = scopePrefix
      ? data.rows.filter((r) => r.key.startsWith(scopePrefix))
      : data.rows;
    const mul = sortDir === "asc" ? 1 : -1;
    return [...filtered].sort((a, b) => {
      if (sortKey === "label") return a.label.localeCompare(b.label) * mul;
      return (a[sortKey] - b[sortKey]) * mul;
    });
  }, [data.rows, scopePrefix, sortKey, sortDir]);

  const treemapNodes = useMemo((): TreemapNode[] => {
    const buildRepoNodes = (prodKey: string, prodPathLabel: string): TreemapNode[] => {
      if (!tree) return [];
      return tree.repo.rows
        .filter((repo) => repo.key.startsWith(`${prodKey}/`))
        .map((repo) => {
          const slug = slugOf(repo.key);
          return {
            key: repo.key,
            kind: "repo" as const,
            label: slug,
            pathLabel: `${prodPathLabel} › ${slug}`,
            value: repo.cost_usd,
            sharePct: repo.share_pct,
            sessions: repo.sessions,
            tokens: repo.tokens,
            drillable: !repo.key.startsWith("unmapped"),
          };
        });
    };

    const buildProductNodes = (
      prodRows: ProjectsResp["rows"],
      orgLabelFor?: (orgKey: string) => string,
    ): TreemapNode[] =>
      prodRows.map((prod) => {
        const slug = slugOf(prod.key);
        const orgKey = prod.key.split("/")[0] ?? prod.key;
        const orgPrefix = orgLabelFor ? `${orgLabelFor(orgKey)} › ` : "";
        const pathLabel = `${orgPrefix}${slug}`;
        const repos = buildRepoNodes(prod.key, pathLabel);
        const redundantSingleRepo = repos.length === 1 && repos[0].label === slug;
        const children = !prod.key.startsWith("unmapped") && !redundantSingleRepo ? repos : undefined;
        return {
          key: prod.key,
          kind: "product" as const,
          label: slug,
          pathLabel,
          value: prod.cost_usd,
          sharePct: prod.share_pct,
          sessions: prod.sessions,
          tokens: prod.tokens,
          drillable: !prod.key.startsWith("unmapped"),
          children,
        };
      });

    if (data.level === "org" && !scopePrefix) {
      const orgLabelMap = new Map(rows.map((r) => [r.key, r.label]));
      return rows.map((org) => {
        const prodChildren = tree
          ? buildProductNodes(
              tree.product.rows.filter((p) => p.key.startsWith(`${org.key}/`)),
              (k) => orgLabelMap.get(k) ?? k,
            )
          : [];
        const redundantSingleProd =
          prodChildren.length === 1 &&
          (prodChildren[0].label === "unmapped" || org.key.startsWith("unmapped"));
        return {
          key: org.key,
          kind: "org" as const,
          label: formatSlugName(org.label),
          pathLabel: formatSlugName(org.label),
          value: org.cost_usd,
          sharePct: org.share_pct,
          sessions: org.sessions,
          tokens: org.tokens,
          drillable: !org.key.startsWith("unmapped"),
          children:
            !org.key.startsWith("unmapped") && !redundantSingleProd && prodChildren.length > 0
              ? prodChildren
              : undefined,
        };
      });
    }

    if (data.level === "product") {
      const orgLabelMap = new Map((tree?.org.rows ?? []).map((r) => [r.key, r.label]));
      return buildProductNodes(rows, (k) => orgLabelMap.get(k) ?? k);
    }

    return rows.map((r) => ({
      key: r.key,
      kind: "repo" as const,
      label: slugOf(r.key),
      pathLabel: r.label,
      value: r.cost_usd,
      sharePct: r.share_pct,
      sessions: r.sessions,
      tokens: r.tokens,
      drillable: !r.key.startsWith("unmapped"),
    }));
  }, [rows, tree, data.level, scopePrefix]);

  const activeHoverKey = hoveredNode?.key ?? hoveredRowKey;
  const hoveredRow = hoveredRowKey ? rows.find((r) => r.key === hoveredRowKey) ?? null : null;
  const scopeParts = scopePrefix ? scopePrefix.slice(0, -1).split("/") : [];
  const orgLabelMap = useMemo(() => {
    const map = new Map<string, string>();
    for (const o of tree?.org.rows ?? []) map.set(o.key, formatSlugName(o.label));
    return map;
  }, [tree]);
  const rootLabel = "Spend map";
  const tableTitle =
    data.level === "org"
      ? "Organizations"
      : data.level === "product"
        ? "Products"
        : "Repositories";

  const scopedTotal = useMemo(() => rows.reduce((acc, r) => acc + r.cost_usd, 0), [rows]);
  const scopedSessions = useMemo(() => rows.reduce((acc, r) => acc + r.sessions, 0), [rows]);
  const workModes = useMemo(
    () =>
      insights?.work_mode_breakdown
        ? insights.work_mode_breakdown.filter((wm) => wm.sessions > 0 || wm.cost_usd > 0)
        : [],
    [insights?.work_mode_breakdown],
  );
  const unmappedModeBreakdown = useMemo(() => {
    const raw = insights?.unmapped_by_work_mode;
    if (!raw) return null;
    const entries = Object.entries(raw)
      .filter(([, usd]) => usd > 0)
      .sort((a, b) => b[1] - a[1]);
    if (entries.length === 0) return null;
    const totalUsd = entries.reduce((acc, [, usd]) => acc + usd, 0);
    const preview = entries
      .slice(0, 3)
      .map(([mode, usd]) => `${workModeLabel(mode)} ${fmtUsd(usd)}`)
      .join(" · ");
    const subtitle = entries.length > 3 ? `${preview} · +${entries.length - 3} more` : preview;
    const detail = entries
      .map(([mode, usd]) => {
        const share = totalUsd > 0 ? ((usd / totalUsd) * 100).toFixed(1) : "0.0";
        return `${workModeLabel(mode)}: ${fmtUsd(usd)} (${share}%)`;
      })
      .join(" · ");
    return { subtitle, detail };
  }, [insights?.unmapped_by_work_mode]);

  const breadcrumbs = (
    <div class="breadcrumbs" aria-label="Project hierarchy">
      <button
        type="button"
        class={data.level === "org" && !scopePrefix ? "crumb-btn current" : "crumb-btn"}
        onClick={onClearScope}
      >
        {rootLabel}
      </button>
      {scopeParts.map((part, idx) => {
        const isLast = idx === scopeParts.length - 1;
        const prefix = `${scopeParts.slice(0, idx + 1).join("/")}/`;
        const displayPart =
          idx === 0 ? (orgLabelMap.get(part) ?? formatSlugName(part)) : formatSlugName(part);
        return (
          <Fragment key={prefix}>
            <span class="crumb-sep" aria-hidden="true">›</span>
            <button
              type="button"
              class={isLast ? "crumb-btn current" : "crumb-btn"}
              onClick={isLast ? undefined : () => onJumpLevel("product", prefix)}
            >
              {displayPart}
            </button>
          </Fragment>
        );
      })}
    </div>
  );

  const tableRows = useMemo(() => {
    const q = tableQuery.trim().toLowerCase();
    if (!q) return rows;
    return rows.filter((r) => {
      const display =
        data.level === "org"
          ? { primary: formatSlugName(r.label), secondary: "" }
          : scopePrefix
            ? { primary: formatSlugName(slugOf(r.key)), secondary: "" }
            : splitScopedLabel(r.label, orgLabelMap);
      return (
        r.label.toLowerCase().includes(q) ||
        r.key.toLowerCase().includes(q) ||
        display.primary.toLowerCase().includes(q) ||
        (display.secondary ?? "").toLowerCase().includes(q)
      );
    });
  }, [rows, tableQuery, data.level, scopePrefix, orgLabelMap]);

  const readoutText = hoveredNode ? (
    <span class="chart-readout">
      <strong>{hoveredNode.pathLabel}</strong> · {fmtUsd(hoveredNode.value)} (
      {hoveredNode.sharePct.toFixed(1)}%) · {fmtNum(hoveredNode.sessions)} sessions
      {immersive ? ` · ${fmtTok(hoveredNode.tokens)} tokens` : ""}
    </span>
  ) : hoveredRow ? (
    <span class="chart-readout">
      <strong>{splitScopedLabel(hoveredRow.label, orgLabelMap).primary}</strong> ·{" "}
      {fmtUsd(hoveredRow.cost_usd)} ({hoveredRow.share_pct.toFixed(1)}%) ·{" "}
      {fmtNum(hoveredRow.sessions)} sessions
    </span>
  ) : immersive ? (
    <span class="chart-readout">
      <strong>{fmtUsd(scopedTotal)}</strong> · {fmtNum(rows.length)}{" "}
      {tableTitle.toLowerCase()} · {fmtNum(scopedSessions)} sessions
    </span>
  ) : null;

  return (
    <div class={immersive ? "section-stack is-immersive" : "section-stack"}>
      <div class={immersive ? "card spend-map-card immersive" : "card spend-map-card"}>
        {immersive ? (
          <div class="spend-map-bar">
            <div class="spend-map-bar-left">
              <button
                type="button"
                class="btn btn-compact"
                aria-label="Exit"
                onClick={onToggleImmersive}
              >
                <IconArrowLeft size={14} />
                <span class="btn-label">Exit</span>
              </button>
              {breadcrumbs}
            </div>
            <div class="spend-map-bar-right">
              {readoutText}
              <div class="segmented" role="group" aria-label="Date range">
                {RANGE_PRESETS.map((p) => (
                  <button
                    key={p.label}
                    type="button"
                    aria-pressed={activePreset === p.label}
                    class={activePreset === p.label ? "active" : ""}
                    onClick={() => onSelectPreset(p.days)}
                  >
                    {p.label}
                  </button>
                ))}
              </div>
              <button
                type="button"
                class="icon-btn icon-btn-sm spend-map-minimize"
                aria-label="Exit immersive spend map"
                title="Exit full screen (Esc)"
                onClick={onToggleImmersive}
              >
                <IconMinimize size={15} />
              </button>
            </div>
          </div>
        ) : (
          <div class="panel-head">
            {breadcrumbs}
            <div class="panel-head-actions">
              {readoutText}
              <button
                type="button"
                class="icon-btn icon-btn-sm"
                aria-label="Expand spend map"
                title="Expand spend map"
                onClick={onToggleImmersive}
              >
                <IconMaximize size={15} />
              </button>
            </div>
          </div>
        )}

        <TreemapChart
          nodes={treemapNodes}
          hoveredKey={activeHoverKey}
          immersive={immersive}
          zoomKey={`${data.level}:${scopePrefix ?? "root"}`}
          onHover={setHoveredNode}
          onSelect={(node) => onSelectNode(node.kind, node.key)}
        />
      </div>

      <div
        class={immersive ? "projects-secondary is-hidden" : "projects-secondary"}
        aria-hidden={immersive || undefined}
        inert={immersive || undefined}
      >
        {!immersive && workModes.length > 0 && (
          <div class="card work-modes-card" aria-label="Work modes summary">
            <div class="work-modes-head">
              <h2 class="work-modes-title">
                <span>Work modes</span>
                <RichTooltip
                  title="Work mode classification"
                  body="Spend grouped by the dominant tool-call pattern in each session across code, writing, research, design, planning & ops, and general work."
                />
              </h2>
            </div>
            <div class="work-modes-bar" aria-hidden="true">
              {workModes.map((wm) => (
                <div
                  key={wm.work_mode}
                  class="work-modes-seg"
                  style={`width:${Math.max(0, wm.share_pct)}%; background:${workModeColor(wm.work_mode)};`}
                />
              ))}
            </div>
            <div class="work-modes-list">
              {workModes.map((wm) => (
                <span class="work-mode-item" key={wm.work_mode}>
                  <span
                    class="swatch"
                    style={`background:${workModeColor(wm.work_mode)};`}
                    aria-hidden="true"
                  />
                  <span>{workModeLabel(wm.work_mode)}</span>
                  <strong>{fmtUsd(wm.cost_usd)}</strong>
                  <span>({wm.share_pct.toFixed(1)}%)</span>
                </span>
              ))}
            </div>
          </div>
        )}
        <div class="card">
          <div class="panel-head">
            <h2 class="panel-title">{tableTitle}</h2>
            <div class="panel-head-actions">
              <TableSearch
                value={tableQuery}
                onChange={setTableQuery}
                placeholder={`Search ${tableTitle.toLowerCase()}…`}
                ariaLabel={`Filter ${tableTitle.toLowerCase()}`}
                shown={tableRows.length}
                total={rows.length}
              />
              <span class="badge ok">
                <IconCheck size={12} />
                <span>Reconciled</span>
              </span>
              <RichTooltip
                title="Reconciliation check"
                body={`Org, product, and repository totals match the session total within ${fmtUsd(Math.abs(data.reconciliation_delta_usd))}.`}
              />
            </div>
          </div>
          <div class="table-wrap">
            <table>
              <thead>
                <tr>
                  <SortHeader
                    label="Name"
                    col="label"
                    sortKey={sortKey}
                    sortDir={sortDir}
                    onSort={handleSort}
                  />
                  <th class="meter-col">Share</th>
                  <SortHeader
                    label="Spend"
                    col="cost_usd"
                    sortKey={sortKey}
                    sortDir={sortDir}
                    align="num"
                    tooltip={{
                      title: "Attributed spend",
                      body: "API-equivalent token spend summed across sessions attributed to this group.",
                    }}
                    onSort={handleSort}
                  />
                  <SortHeader
                    label="Sessions"
                    col="sessions"
                    sortKey={sortKey}
                    sortDir={sortDir}
                    align="num"
                    onSort={handleSort}
                  />
                  <SortHeader
                    label="Tokens"
                    col="tokens"
                    sortKey={sortKey}
                    sortDir={sortDir}
                    align="num"
                    onSort={handleSort}
                  />
                  <th class="row-chev-cell" aria-hidden="true" />
                </tr>
              </thead>
              <tbody>
                {tableRows.length === 0 ? (
                  <tr>
                    <td colSpan={6} class="empty-state" style="padding:18px;">
                      No {tableTitle.toLowerCase()} match &ldquo;{tableQuery.trim()}&rdquo;.
                    </td>
                  </tr>
                ) : (
                  tableRows.map((r) => {
                    const drillable = !r.key.startsWith("unmapped");
                    const isCross =
                      activeHoverKey !== null &&
                      (activeHoverKey === r.key || activeHoverKey.startsWith(`${r.key}/`));
                    const cls = `${drillable ? "clickable" : ""}${isCross ? " row-cross-hover" : ""}`.trim();
                    const display =
                      data.level === "org"
                        ? { primary: formatSlugName(r.label), secondary: null }
                        : scopePrefix
                          ? { primary: formatSlugName(slugOf(r.key)), secondary: null }
                          : splitScopedLabel(r.label, orgLabelMap);
                    return (
                      <tr
                        key={r.key}
                        class={cls || undefined}
                        tabIndex={drillable ? 0 : undefined}
                        onMouseEnter={() => setHoveredRowKey(r.key)}
                        onMouseLeave={() => setHoveredRowKey(null)}
                        onClick={drillable ? () => onDrill(r.key) : undefined}
                        onKeyDown={
                          drillable
                            ? (e) => {
                                if (e.key === "Enter" || e.key === " ") {
                                  e.preventDefault();
                                  onDrill(r.key);
                                }
                              }
                            : undefined
                        }
                      >
                        <td>
                          <span class="cell-stack">
                            {!drillable && unmappedModeBreakdown ? (
                              <>
                                <span class="unmapped-label-row">
                                  <span class="cell-primary">{display.primary}</span>
                                  <RichTooltip
                                    title="Unmapped spend by work mode"
                                    body={unmappedModeBreakdown.detail}
                                  />
                                </span>
                                <span class="cell-secondary">{unmappedModeBreakdown.subtitle}</span>
                              </>
                            ) : (
                              <>
                                <span class="cell-primary">{display.primary}</span>
                                {display.secondary && (
                                  <span class="cell-secondary">{display.secondary}</span>
                                )}
                              </>
                            )}
                          </span>
                        </td>
                        <td class="inline-bar-cell meter-col">
                          <div class="meter">
                            <div
                              class="meter-fill chart-1"
                              style={`width: ${Math.max(1, r.share_pct)}%`}
                            />
                          </div>
                        </td>
                        <td class="num">
                          {fmtUsd(r.cost_usd)}
                          <span class="meter-col"> ({r.share_pct.toFixed(1)}%)</span>
                        </td>
                        <td class="num">{fmtNum(r.sessions)}</td>
                        <td class="num">{fmtTok(r.tokens)}</td>
                        <td class="row-chev-cell">
                          {drillable ? <IconChevronRight size={14} class="row-chev" /> : null}
                        </td>
                      </tr>
                    );
                  })
                )}
              </tbody>
            </table>
          </div>
        </div>

        {data.unmapped_paths.length > 0 && (
          <div class="card">
            <div class="panel-head">
              <span class="panel-title-wrap">
                <h2 class="panel-title">Unmapped folders</h2>
                <RichTooltip
                  title="Unmapped folders"
                  body="Add a folder to projects.toml to attribute its spend to a project."
                />
              </span>
            </div>
            <table class="unmapped-paths">
              <tbody>
                {data.unmapped_paths.slice(0, 10).map(([p, usd]) => (
                  <tr key={p}>
                    <td class="mono">{p}</td>
                    <td class="num">{fmtUsd(usd)}</td>
                    <td class="num">
                      <button
                        class={copiedPath === p ? "btn btn-copied" : "btn"}
                        aria-label={`Copy TOML for ${p}`}
                        type="button"
                        onClick={() => onCopy(p)}
                      >
                        {copiedPath === p ? <IconCheck size={14} /> : <IconCopy size={14} />}
                        <span class="btn-label">{copiedPath === p ? "Copied" : "Copy TOML"}</span>
                      </button>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </div>
    </div>
  );
}
