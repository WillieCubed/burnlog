import { Fragment } from "preact";
import { useMemo, useState } from "preact/hooks";
import { AuditResp, BloatResp, InsightsResp, ToolsResp, fmtNum, fmtUsd } from "../api";
import { SortDir, SortHeader, TableSearch, toggleSort } from "../components/TableControls";
import { IconAlertTriangle, IconCheck, IconChevronRight, IconInfo } from "../icons";
import { RichTooltip, formatCategory, formatSeverity } from "../ui";

type BloatSegment = "gen" | "base" | "tool";
type BloatSortKey = "category" | "calls" | "injected_mb" | "attributed_bloat_usd";

export function BloatView({
  tools,
  bloat,
  audit,
  insights,
}: {
  tools: ToolsResp;
  bloat: BloatResp;
  audit: AuditResp | null;
  insights?: InsightsResp | null;
}) {
  const [hoveredSeg, setHoveredSeg] = useState<BloatSegment | null>(null);
  const [pinnedSeg, setPinnedSeg] = useState<BloatSegment | null>(null);
  const [sortKey, setSortKey] = useState<BloatSortKey>("attributed_bloat_usd");
  const [sortDir, setSortDir] = useState<SortDir>("desc");
  const [expandedCat, setExpandedCat] = useState<string | null>(null);
  const [tableQuery, setTableQuery] = useState("");

  const denom = Math.max(bloat.total_cost_usd, 1e-9);
  const gPct = (bloat.direct_gen_usd / denom) * 100;
  const bPct = (bloat.baseline_ctx_usd / denom) * 100;
  const tPct = (bloat.attributed_tool_bloat_usd / denom) * 100;
  const activeSeg = hoveredSeg ?? pinnedSeg;

  const toolByCat = useMemo(() => {
    const map = new Map<string, ToolsResp["categories"][number]>();
    for (const c of tools.categories) map.set(c.category, c);
    return map;
  }, [tools.categories]);

  const maxBloat = useMemo(
    () => Math.max(...bloat.by_category.map((x) => x.attributed_bloat_usd), 1),
    [bloat.by_category],
  );

  const handleSort = (col: BloatSortKey) => {
    const [k, d] = toggleSort(sortKey, sortDir, col, col === "category" ? "asc" : "desc");
    setSortKey(k);
    setSortDir(d);
  };

  const categories = useMemo(() => {
    const q = tableQuery.trim().toLowerCase();
    const filtered = q
      ? bloat.by_category.filter(
          (c) =>
            c.category.toLowerCase().includes(q) ||
            formatCategory(c.category).toLowerCase().includes(q),
        )
      : bloat.by_category;
    const mul = sortDir === "asc" ? 1 : -1;
    return [...filtered].sort((a, b) => {
      if (sortKey === "category") return a.category.localeCompare(b.category) * mul;
      return (a[sortKey] - b[sortKey]) * mul;
    });
  }, [bloat.by_category, tableQuery, sortKey, sortDir]);

  const segments: { id: BloatSegment; label: string; usd: number; pct: number; color: string }[] = [
    {
      id: "gen",
      label: "Generation",
      usd: bloat.direct_gen_usd,
      pct: gPct,
      color: "var(--wc-chart-1)",
    },
    {
      id: "base",
      label: "Baseline context",
      usd: bloat.baseline_ctx_usd,
      pct: bPct,
      color: "var(--wc-chart-3)",
    },
    {
      id: "tool",
      label: "Tool output",
      usd: bloat.attributed_tool_bloat_usd,
      pct: tPct,
      color: "var(--wc-chart-2)",
    },
  ];

  return (
    <div class="section-stack">
      <div class="card">
        <div class="panel-head">
          <span class="panel-title-wrap">
            <h2 class="panel-title">Context cost</h2>
            <RichTooltip
              title="Context cost"
              body="What goes into the cost of your conversations."
            />
          </span>
          <div class="panel-head-actions">
            <span class="badge ok">
              <IconCheck size={12} />
              <span>Reconciled</span>
            </span>
            <RichTooltip
              title="Totals match"
              body="These parts add up to your total spend."
            />
          </div>
        </div>
        <div
          class={activeSeg ? "stack-bar has-active" : "stack-bar"}
          onMouseLeave={() => setHoveredSeg(null)}
        >
          {segments.map((seg) => (
            <button
              type="button"
              key={seg.id}
              class={activeSeg === seg.id ? "stack-seg active" : "stack-seg"}
              style={`width:${seg.pct}%; background:${seg.color};`}
              aria-label={`${seg.label}: ${fmtUsd(seg.usd)} (${seg.pct.toFixed(1)}%)`}
              onMouseEnter={() => setHoveredSeg(seg.id)}
              onClick={() => setPinnedSeg((prev) => (prev === seg.id ? null : seg.id))}
            />
          ))}
        </div>
        <div class="stack-axis" aria-hidden="true">
          <span>0%</span>
          <span>25%</span>
          <span>50%</span>
          <span>75%</span>
          <span>100%</span>
        </div>
        <div class="legend" onMouseLeave={() => setHoveredSeg(null)}>
          {segments.map((seg) => (
            <button
              type="button"
              key={seg.id}
              class={activeSeg === seg.id ? "legend-btn active" : "legend-btn"}
              aria-pressed={pinnedSeg === seg.id}
              onMouseEnter={() => setHoveredSeg(seg.id)}
              onClick={() => setPinnedSeg((prev) => (prev === seg.id ? null : seg.id))}
            >
              <span class="swatch" style={`background:${seg.color};`} />
              {seg.label}: <strong>{fmtUsd(seg.usd)}</strong>
              <span class="legend-pct">({seg.pct.toFixed(1)}%)</span>
            </button>
          ))}
        </div>
        <div class="muted" style="font-size:13px; margin-top:12px;">
          Waiting: <strong>{fmtUsd(tools.sleep_wait_usd)}</strong> (
          {tools.sleep_wait_share_pct.toFixed(1)}%) · Errors:{" "}
          <strong>{fmtUsd(tools.error_usd)}</strong> ({tools.error_share_pct.toFixed(1)}%)
          {tools.ci_calls > 0 && (
            <>
              {" "}
              · CI waits &amp; logs: <strong>{fmtUsd(tools.ci_waste_usd)}</strong> (
              {tools.ci_waste_share_pct.toFixed(1)}%)
            </>
          )}
        </div>
        {insights && (
          <div class="bloat-insights-strip" aria-label="Context and waste metrics">
            <div class="bloat-insight-item">
              <span class="bloat-insight-head">
                <span>&gt;200K context</span>
                <RichTooltip
                  title="Long-context turns (>200K)"
                  body="Long conversations make every turn more expensive."
                />
              </span>
              <strong class="bloat-insight-val">
                {fmtUsd(insights.context_tax.long_context_cost_usd)}
              </strong>
              <span class="bloat-insight-sub">
                {insights.context_tax.long_context_share_pct.toFixed(1)}% of spend ·{" "}
                {fmtNum(insights.context_tax.long_context_turns)}{" "}
                {insights.context_tax.long_context_turns === 1 ? "turn" : "turns"}
              </span>
            </div>
            <div class="bloat-insight-item">
              <span class="bloat-insight-head">
                <span>Post-compaction</span>
                <RichTooltip
                  title="Post-compaction spend"
                  body="What it costs to get going again after a conversation is compacted."
                />
              </span>
              <strong class="bloat-insight-val">
                {fmtUsd(insights.context_tax.post_compaction_cost_usd)}
              </strong>
              <span class="bloat-insight-sub">
                {insights.context_tax.post_compaction_share_pct.toFixed(1)}% of spend ·{" "}
                {fmtNum(insights.context_tax.compactions)}{" "}
                {insights.context_tax.compactions === 1 ? "compaction" : "compactions"}
              </span>
            </div>
            <div class="bloat-insight-item">
              <span class="bloat-insight-head">
                <span>Error loops &amp; waits</span>
                <RichTooltip
                  title="Error loops & sleep waits"
                  body={`${fmtUsd(insights.waste.error_cost_usd)} went to failed tool calls and ${fmtUsd(insights.waste.sleep_wait_cost_usd)} to waiting.`}
                />
              </span>
              <strong class="bloat-insight-val">
                {fmtUsd(insights.waste.error_cost_usd + insights.waste.sleep_wait_cost_usd)}
              </strong>
              <span class="bloat-insight-sub">
                {fmtNum(insights.waste.error_calls)}{" "}
                {insights.waste.error_calls === 1 ? "error" : "errors"} ·{" "}
                {fmtNum(insights.waste.sleep_wait_calls)}{" "}
                {insights.waste.sleep_wait_calls === 1 ? "sleep" : "sleeps"} ·{" "}
                {fmtNum(insights.waste.error_loop_sessions)} loop{" "}
                {insights.waste.error_loop_sessions === 1 ? "session" : "sessions"}
              </span>
            </div>
          </div>
        )}
      </div>

      <div class="two-col">
        <div class="card">
          <div class="panel-head">
            <h2 class="panel-title">Cost by tool</h2>
            <div class="panel-head-actions">
              <TableSearch
                value={tableQuery}
                onChange={setTableQuery}
                placeholder="Search categories…"
                ariaLabel="Filter tool categories"
                shown={categories.length}
                total={bloat.by_category.length}
              />
            </div>
          </div>
          <div class="table-wrap" role="region" aria-label="Tool categories table" tabIndex={0}>
            <table>
              <thead>
                <tr>
                  <SortHeader
                    label="Category"
                    col="category"
                    sortKey={sortKey}
                    sortDir={sortDir}
                    onSort={handleSort}
                  />
                  <th class="meter-col">Share</th>
                  <SortHeader
                    label="Cost"
                    col="attributed_bloat_usd"
                    sortKey={sortKey}
                    sortDir={sortDir}
                    align="num"
                    tooltip={{
                      title: "Tool output cost",
                      body: "What it costs to keep sending this output back to the model.",
                    }}
                    onSort={handleSort}
                  />
                  <SortHeader
                    label="Calls"
                    col="calls"
                    sortKey={sortKey}
                    sortDir={sortDir}
                    align="num"
                    onSort={handleSort}
                  />
                  <SortHeader
                    label="Payload"
                    col="injected_mb"
                    sortKey={sortKey}
                    sortDir={sortDir}
                    align="num"
                    className="narrow-hide"
                    onSort={handleSort}
                  />
                </tr>
              </thead>
              <tbody>
                {categories.length === 0 ? (
                  <tr>
                    <td colSpan={5} class="empty-state" style="padding:18px;">
                      No tool categories match &ldquo;{tableQuery.trim()}&rdquo;.
                    </td>
                  </tr>
                ) : (
                  categories.map((c) => {
                    const open = expandedCat === c.category;
                    const meta = toolByCat.get(c.category);
                    const barPct = (c.attributed_bloat_usd / maxBloat) * 100;
                    return (
                      <Fragment key={c.category}>
                        <tr
                          class={open ? "clickable row-expanded" : "clickable"}
                          onClick={() =>
                            setExpandedCat((prev) => (prev === c.category ? null : c.category))
                          }
                        >
                          <td>
                            <span class="cell-with-icon">
                              <button
                                type="button"
                                class="chev-slot chev-btn"
                                aria-expanded={open}
                                aria-label={`Details for ${formatCategory(c.category)}`}
                              >
                                <IconChevronRight size={14} class={open ? "chev open" : "chev"} />
                              </button>
                              <span class="cell-primary">{formatCategory(c.category)}</span>
                              {c.is_user_rule && <span class="badge ok">custom</span>}
                            </span>
                          </td>
                          <td class="pareto-bar-cell meter-col">
                            <div class="meter">
                              <div
                                class="meter-fill chart-2"
                                style={`width: ${c.attributed_bloat_usd > 0 ? Math.max(1.5, barPct) : 0}%`}
                              />
                            </div>
                          </td>
                          <td class="num">{fmtUsd(c.attributed_bloat_usd)}</td>
                          <td class="num">{fmtNum(c.calls)}</td>
                          <td class="num narrow-hide">{fmtNum(c.injected_mb, 1)} MB</td>
                        </tr>
                        {open && (
                          <tr class="detail-row">
                            <td colSpan={5}>
                              <div class="detail-strip">
                                <div class="detail-kv">
                                  <span>Avg cost / call</span>
                                  <strong>{fmtUsd(c.avg_bloat_per_call_usd)}</strong>
                                </div>
                                <div class="detail-kv">
                                  <span>Direct turn share</span>
                                  <strong>
                                    {meta
                                      ? `${fmtUsd(meta.cost_usd)} (${meta.share_pct.toFixed(1)}%)`
                                      : "—"}
                                  </strong>
                                </div>
                                <div class="detail-kv">
                                  <span>Error rate</span>
                                  <strong>{meta ? `${meta.error_rate_pct.toFixed(1)}%` : "—"}</strong>
                                </div>
                                <div class="detail-kv">
                                  <span>Duration</span>
                                  <strong>{meta ? `${fmtNum(meta.duration_hours, 1)}h` : "—"}</strong>
                                </div>
                                <div class="detail-kv">
                                  <span>Image payload</span>
                                  <strong>{meta ? `${fmtNum(meta.image_mb, 1)} MB` : "—"}</strong>
                                </div>
                                <div class="detail-kv">
                                  <span>Payload</span>
                                  <strong>{fmtNum(c.injected_mb, 1)} MB</strong>
                                </div>
                                {c.rule_name && (
                                  <div class="detail-kv">
                                    <span>Rule</span>
                                    <strong class="mono">{c.rule_name}</strong>
                                  </div>
                                )}
                              </div>
                            </td>
                          </tr>
                        )}
                      </Fragment>
                    );
                  })
                )}
              </tbody>
            </table>
          </div>
        </div>
        <div class="card">
          <h2 class="panel-title">Audit findings</h2>
          {!audit ? (
            <div class="empty-state">Checking your logs…</div>
          ) : audit.findings.length === 0 ? (
            <div class="empty-state">No waste or retention issues flagged.</div>
          ) : (
            audit.findings.map((f) => {
              const cls =
                f.severity === "critical"
                  ? "critical"
                  : f.severity === "warning"
                    ? "warning"
                    : "info";
              return (
                <div class="audit-item" key={f.kind}>
                  <span class={`badge ${cls}`}>
                    {cls === "info" ? <IconInfo size={12} /> : <IconAlertTriangle size={12} />}
                    <span>{formatSeverity(f.severity)}</span>
                  </span>{" "}
                  <strong>{f.summary}</strong>
                  <div class="muted" style="font-size:13px; margin-top:4px;">
                    {f.detail}
                  </div>
                </div>
              );
            })
          )}
        </div>
      </div>

      {tools.other_programs && tools.other_programs.length > 0 && (
        <div class="card">
          <div class="panel-head">
            <span class="panel-title-wrap">
              <h2 class="panel-title">Unnamed shell programs</h2>
              <RichTooltip
                title="Unnamed shell programs"
                body="Programs in Other shell that no rule matches yet. Add a rule in rules.toml to group them."
              />
            </span>
          </div>
          <div
            class="table-wrap"
            role="region"
            aria-label="Unnamed shell programs table"
            tabIndex={0}
          >
            <table>
              <thead>
                <tr>
                  <th>Program</th>
                  <th class="num">Spend</th>
                  <th class="num">Share</th>
                  <th class="num">Calls</th>
                </tr>
              </thead>
              <tbody>
                {tools.other_programs.slice(0, 15).map((p) => (
                  <tr key={p.program}>
                    <td class="mono">{p.program}</td>
                    <td class="num">{fmtUsd(p.cost_usd)}</td>
                    <td class="num">{p.share_pct.toFixed(1)}%</td>
                    <td class="num">{fmtNum(p.calls)}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        </div>
      )}
    </div>
  );
}
