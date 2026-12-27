import type { ComponentChildren } from "preact";
import { useMemo, useState } from "preact/hooks";
import { DevicesResp, InsightsResp, OutcomesResp, RoiResp, fmtNum, fmtUsd } from "../api";
import { RoiMetric, RoiScatterChart, ScatterRow } from "../charts";
import { SortDir, SortHeader, TableSearch, toggleSort } from "../components/TableControls";
import {
  IconCheck,
  IconChevronRight,
  IconClock,
  IconDollar,
  IconGauge,
  IconGitCommit,
  IconGitPullRequest,
  IconLaptop,
  IconMessageSquare,
  IconRefresh,
} from "../icons";
import { RichTooltip, splitScopedLabel } from "../ui";

export function efficiencyPct(cost: number | null, medianCost: number | null): number {
  if (cost === null || !Number.isFinite(cost) || cost < 0) return 0;
  if (cost === 0) return 100;
  if (medianCost === null || !Number.isFinite(medianCost) || medianCost <= 0) return 50;
  return (medianCost / (medianCost + cost)) * 100;
}

export function medianOf(values: number[]): number | null {
  const valid = values.filter((v) => Number.isFinite(v) && v > 0).sort((a, b) => a - b);
  if (valid.length === 0) return null;
  const mid = Math.floor(valid.length / 2);
  return valid.length % 2 === 1 ? valid[mid] : (valid[mid - 1] + valid[mid]) / 2;
}

interface ViewRow extends ScatterRow {
  sessions: number;
  cost_per_100_loc: number | null;
  tracked_outcomes_count: number;
  inferred_artifact_count: number;
}

type RoiSortKey = "repo_label" | "efficiency" | "spend_usd" | "volume" | "rate" | "extra";

function defaultRoiMetric(roi: RoiResp): RoiMetric {
  const nonGitSpend = Math.max(0, roi.total_all_spend_usd - roi.total_spend_usd);
  const nonGitMajority =
    roi.total_all_spend_usd > 0 && nonGitSpend > roi.total_all_spend_usd * 0.5;
  return nonGitMajority || (roi.repos_scanned === 0 && roi.projects_total > 0)
    ? "hours"
    : "commits";
}

function metricRateOf(row: ViewRow, metric: RoiMetric): number | null {
  if (metric === "prs") return row.cost_per_merged_pr;
  if (metric === "hours") return row.cost_per_hour;
  if (metric === "messages") return row.cost_per_message ?? null;
  if (metric === "outcomes") return row.cost_per_deliverable ?? null;
  return row.cost_per_commit;
}

function metricVolumeOf(row: ViewRow, metric: RoiMetric): number {
  if (metric === "prs") return row.merged_prs;
  if (metric === "hours") return row.active_hours;
  if (metric === "messages") return row.messages ?? 0;
  if (metric === "outcomes") return row.deliverables ?? 0;
  return row.commits;
}

function metricExtraOf(row: ViewRow, metric: RoiMetric): number | null {
  if (metric === "prs") return row.commits;
  if (metric === "hours" || metric === "messages") return row.sessions;
  if (metric === "outcomes") return row.active_hours;
  return row.cost_per_100_loc;
}

export function RoiView({
  roi,
  devices,
  insights,
  outcomes,
  orgLabels,
  syncingPrs,
  onSyncPrs,
  onOpenRepo,
}: {
  roi: RoiResp;
  devices: DevicesResp;
  insights?: InsightsResp | null;
  outcomes?: OutcomesResp | null;
  orgLabels: Map<string, string>;
  syncingPrs: boolean;
  onSyncPrs: () => void;
  onOpenRepo: (repoLabel: string) => void;
}) {
  const [metric, setMetric] = useState<RoiMetric>(() => defaultRoiMetric(roi));
  const [sortKey, setSortKey] = useState<RoiSortKey>("spend_usd");
  const [sortDir, setSortDir] = useState<SortDir>("desc");
  const [hoveredRepo, setHoveredRepo] = useState<string | null>(null);
  const [tableQuery, setTableQuery] = useState("");

  const handleSort = (col: RoiSortKey) => {
    const [k, d] = toggleSort(sortKey, sortDir, col, col === "repo_label" ? "asc" : "desc");
    setSortKey(k);
    setSortDir(d);
  };

  const roiViewRows: ViewRow[] = useMemo(
    () =>
      roi.rows.map((r) => ({
        ...r,
        deliverables: 0,
        cost_per_deliverable: null,
        tracked_outcomes_count: 0,
        inferred_artifact_count: 0,
      })),
    [roi.rows],
  );

  const outcomeRows: ViewRow[] = useMemo(() => {
    if (!outcomes) return [];
    return outcomes.projects.map((p) => {
      const deliverables = p.tracked_outcomes_count + p.inferred_artifact_count;
      return {
        repo_label: p.project_key,
        is_git_repo: false,
        sessions: p.sessions,
        spend_usd: p.spend_usd,
        active_hours: p.active_hours,
        commits: 0,
        merged_prs: 0,
        deliverables,
        cost_per_commit: null,
        cost_per_100_loc: null,
        cost_per_merged_pr: null,
        cost_per_hour: p.active_hours > 0 ? p.spend_usd / p.active_hours : null,
        cost_per_deliverable: deliverables > 0 ? p.spend_usd / deliverables : null,
        net_loc: 0,
        tracked_outcomes_count: p.tracked_outcomes_count,
        inferred_artifact_count: p.inferred_artifact_count,
      };
    });
  }, [outcomes]);

  const baseRows = useMemo(() => {
    if (metric === "outcomes") return outcomeRows;
    if (metric === "hours" || metric === "messages") return roiViewRows;
    return roiViewRows.filter((r) => r.is_git_repo);
  }, [roiViewRows, outcomeRows, metric]);

  const { medianRate, avgRate, kpiCount, kpiVolumeText, kpiSpend, kpiSpendSub } = useMemo(() => {
    const rates = baseRows
      .map((r) => metricRateOf(r, metric))
      .filter((v): v is number => v !== null && v > 0);
    const med = medianOf(rates);
    if (metric === "outcomes") {
      const tracked = outcomes?.total_tracked_outcomes ?? 0;
      const inferred = outcomes?.total_inferred_artifacts ?? 0;
      const totalDeliverables = tracked + inferred;
      const totalSpend = outcomes?.total_spend_usd ?? 0;
      return {
        medianRate: med,
        avgRate: totalDeliverables > 0 ? totalSpend / totalDeliverables : null,
        kpiCount: outcomeRows.length,
        kpiVolumeText:
          tracked > 0
            ? `${fmtNum(totalDeliverables)} total (${fmtNum(tracked)} tracked)`
            : `${fmtNum(totalDeliverables)} inferred deliverables`,
        kpiSpend: totalSpend,
        kpiSpendSub: "Coding and non-coding projects",
      };
    }
    if (metric === "prs") {
      const prRows = baseRows.filter((r) => r.merged_prs > 0);
      const prSpend = prRows.reduce((acc, r) => acc + r.spend_usd, 0);
      const prTotal = prRows.reduce((acc, r) => acc + r.merged_prs, 0);
      return {
        medianRate: med,
        avgRate: prTotal > 0 ? prSpend / prTotal : null,
        kpiCount: prRows.length,
        kpiVolumeText: `${fmtNum(prTotal)} merged PRs`,
        kpiSpend: prSpend,
        kpiSpendSub: "Repos with merged PRs",
      };
    }
    if (metric === "hours") {
      const hrs = roi.total_active_hours;
      return {
        medianRate: med,
        avgRate: hrs > 0 ? roi.total_all_spend_usd / hrs : null,
        kpiCount: roi.projects_total,
        kpiVolumeText: `${fmtNum(hrs, 1)} active hours`,
        kpiSpend: roi.total_all_spend_usd,
        kpiSpendSub: "All projects",
      };
    }
    if (metric === "messages") {
      const msgs = roi.total_messages;
      return {
        medianRate: med,
        avgRate: msgs > 0 ? roi.total_all_spend_usd / msgs : null,
        kpiCount: roi.projects_total,
        kpiVolumeText: `${fmtNum(msgs)} messages`,
        kpiSpend: roi.total_all_spend_usd,
        kpiSpendSub: "All projects",
      };
    }
    return {
      medianRate: med,
      avgRate: roi.total_commits > 0 ? roi.total_spend_usd / roi.total_commits : null,
      kpiCount: roi.repos_scanned,
      kpiVolumeText: `${fmtNum(roi.total_commits)} commits`,
      kpiSpend: roi.total_spend_usd,
      kpiSpendSub: "Matched git repos",
    };
  }, [baseRows, metric, roi, outcomes, outcomeRows.length]);

  const sortedRows = useMemo(() => {
    const mul = sortDir === "asc" ? 1 : -1;
    return [...baseRows].sort((a, b) => {
      if (sortKey === "repo_label") return a.repo_label.localeCompare(b.repo_label) * mul;
      if (sortKey === "efficiency") {
        const ar = metricRateOf(a, metric);
        const br = metricRateOf(b, metric);
        if (ar === null && br === null) return 0;
        if (ar === null) return 1;
        if (br === null) return -1;
        return (efficiencyPct(ar, medianRate) - efficiencyPct(br, medianRate)) * mul;
      }
      if (sortKey === "spend_usd") return (a.spend_usd - b.spend_usd) * mul;
      if (sortKey === "volume") return (metricVolumeOf(a, metric) - metricVolumeOf(b, metric)) * mul;
      if (sortKey === "rate") {
        const av = metricRateOf(a, metric);
        const bv = metricRateOf(b, metric);
        if (av === null && bv === null) return 0;
        if (av === null) return 1;
        if (bv === null) return -1;
        return (av - bv) * mul;
      }
      const av = metricExtraOf(a, metric);
      const bv = metricExtraOf(b, metric);
      if (av === null && bv === null) return 0;
      if (av === null) return 1;
      if (bv === null) return -1;
      return (av - bv) * mul;
    });
  }, [baseRows, sortKey, sortDir, metric, medianRate]);

  const visibleRows = useMemo(() => {
    const q = tableQuery.trim().toLowerCase();
    if (!q) return sortedRows;
    return sortedRows.filter((r) => {
      const display = splitScopedLabel(r.repo_label, orgLabels);
      return (
        r.repo_label.toLowerCase().includes(q) ||
        display.primary.toLowerCase().includes(q) ||
        (display.secondary ?? "").toLowerCase().includes(q)
      );
    });
  }, [sortedRows, tableQuery, orgLabels]);

  const copy =
    metric === "prs"
      ? {
          entity: "Repository",
          tableTitle: "Repositories",
          countLabel: "Repos with PRs",
          spendLabel: "PR-tracked spend",
          medianLabel: "Median per PR",
          volumeCol: "Merged PRs",
          rateCol: "Per PR",
          extraCol: "Commits",
          unit: "PR",
          note: "Pull requests vary in size, so this is only a rough comparison.",
          emptyMsg: "No local git repositories matched indexed session paths.",
        }
      : metric === "hours"
        ? {
            entity: "Project",
            tableTitle: "Projects",
            countLabel: "Active projects",
            spendLabel: "Total spend",
            medianLabel: "Median per hour",
            volumeCol: "Active hrs",
            rateCol: "Per hour",
            extraCol: "Sessions",
            unit: "hr",
            note: "Sessions that run in parallel raise the spend per hour.",
            emptyMsg: "No projects matched indexed sessions in this window.",
          }
        : metric === "messages"
          ? {
              entity: "Project",
              tableTitle: "Projects",
              countLabel: "Active projects",
              spendLabel: "Total spend",
              medianLabel: "Median per message",
              volumeCol: "Messages",
              rateCol: "Per message",
              extraCol: "Sessions",
              unit: "msg",
              note: "Each message counts everything the agent did until your next message.",
              emptyMsg: "No projects matched indexed sessions in this window.",
            }
        : metric === "outcomes"
          ? {
              entity: "Project",
              tableTitle: "Projects",
              countLabel: "Active projects",
              spendLabel: "Total spend",
              medianLabel: "Median per deliverable",
              volumeCol: "Deliverables",
              rateCol: "Per deliverable",
              extraCol: "Active hrs",
              unit: "deliverable",
              note: "Counts file edits, commits, and anything you add with burnlog outcome add.",
              emptyMsg: "No deliverables or indexed projects matched this window.",
            }
          : {
              entity: "Repository",
              tableTitle: "Repositories",
              countLabel: "Code repos",
              spendLabel: "Code repo spend",
              medianLabel: "Median per commit",
              volumeCol: "Commits",
              rateCol: "Per commit",
              extraCol: "Per 100 LOC",
              unit: "commit",
              note: "Commits vary in size, so this is only a rough comparison.",
              emptyMsg: "No local git repositories matched indexed session paths.",
            };

  const deviceSpendRows = useMemo(
    () => (insights?.devices ? [...insights.devices].sort((a, b) => b.cost_usd - a.cost_usd) : []),
    [insights?.devices],
  );

  const unitWord = copy.unit === "hr" ? "hour" : copy.unit === "msg" ? "message" : copy.unit;
  const effTipBody = `How cheap each ${unitWord} is compared with your other ${copy.tableTitle.toLowerCase()}.`;

  const metricTabs: readonly (readonly [RoiMetric, string, ComponentChildren])[] = [
    ...(roi.repos_scanned > 0
      ? ([
          ["commits", "Commits", <IconGitCommit size={14} />],
          ["prs", "Merged PRs", <IconGitPullRequest size={14} />],
        ] as const)
      : []),
    ["hours", "Active hours", <IconClock size={14} />],
    ["messages", "Messages", <IconMessageSquare size={14} />],
    ["outcomes", "Deliverables", <IconCheck size={14} />],
  ] as const;

  return (
    <div class="section-stack">
      <div class="roi-toolbar">
        <div class="segmented" role="tablist" aria-label="Efficiency metric">
          {metricTabs.map(([id, label, icon]) => (
            <button
              key={id}
              type="button"
              role="tab"
              aria-selected={metric === id}
              class={metric === id ? "active" : ""}
              onClick={() => {
                setMetric(id);
                setHoveredRepo(null);
              }}
            >
              {icon}
              <span>{label}</span>
            </button>
          ))}
        </div>
        {metric === "prs" && (
          <div class="roi-toolbar-actions">
            <button
              type="button"
              class="btn btn-compact"
              disabled={syncingPrs}
              onClick={onSyncPrs}
            >
              <IconRefresh size={14} />
              <span>{syncingPrs ? "Syncing GitHub PRs…" : "Sync GitHub PRs"}</span>
            </button>
          </div>
        )}
      </div>

      <div class="grid-kpi-3">
        <div class="card">
          <div class="kpi-label">
            {metric === "prs" ? (
              <IconGitPullRequest size={14} />
            ) : metric === "hours" ? (
              <IconClock size={14} />
            ) : metric === "messages" ? (
              <IconMessageSquare size={14} />
            ) : metric === "outcomes" ? (
              <IconCheck size={14} />
            ) : (
              <IconGitCommit size={14} />
            )}
            <span>{copy.countLabel}</span>
          </div>
          <div class="kpi-value">{fmtNum(kpiCount)}</div>
          <div class="kpi-sub">{kpiVolumeText}</div>
        </div>
        <div class="card">
          <div class="kpi-label">
            <IconDollar size={14} />
            <span>{copy.spendLabel}</span>
            <RichTooltip
              title={copy.spendLabel}
              body={
                metric === "hours" || metric === "messages" || metric === "outcomes"
                  ? "What this work would cost at API prices."
                  : "What the work in your git repositories would cost at API prices."
              }
            />
          </div>
          <div class="kpi-value">{fmtUsd(kpiSpend)}</div>
          <div class="kpi-sub">{kpiSpendSub}</div>
        </div>
        <div class="card">
          <div class="kpi-label">
            <IconGauge size={14} />
            <span>{copy.medianLabel}</span>
            <RichTooltip
              title={copy.medianLabel}
              body={`What a typical ${unitWord} costs.`}
            />
          </div>
          <div class="kpi-value">{medianRate !== null ? fmtUsd(medianRate) : "—"}</div>
          <div class="kpi-sub">
            {avgRate !== null ? `Avg ${fmtUsd(avgRate)} / ${copy.unit}` : `No ${copy.unit} data`}
          </div>
        </div>
      </div>

      {baseRows.length === 0 ? (
        <div class="card empty-state">{copy.emptyMsg}</div>
      ) : (
        <>
          <RoiScatterChart
            rows={sortedRows}
            metric={metric}
            medianRate={medianRate}
            note={copy.note}
            hoveredRepo={hoveredRepo}
            onHover={setHoveredRepo}
            onSelect={onOpenRepo}
          />
          <div class="card">
            <div class="panel-head">
              <h2 class="panel-title">{copy.tableTitle}</h2>
              <div class="panel-head-actions">
                <TableSearch
                  value={tableQuery}
                  onChange={setTableQuery}
                  placeholder={`Search ${copy.tableTitle.toLowerCase()}…`}
                  ariaLabel={`Filter ${copy.tableTitle.toLowerCase()}`}
                  shown={visibleRows.length}
                  total={sortedRows.length}
                />
              </div>
            </div>
            <div class="table-wrap" role="region" aria-label="Efficiency by project table" tabIndex={0}>
              <table>
                <thead>
                  <tr>
                    <SortHeader
                      label={copy.entity}
                      col="repo_label"
                      sortKey={sortKey}
                      sortDir={sortDir}
                      onSort={handleSort}
                    />
                    <SortHeader
                      label="Spend"
                      col="spend_usd"
                      sortKey={sortKey}
                      sortDir={sortDir}
                      align="num"
                      tooltip={{
                        title: "Spend",
                        body: "What this work would cost at API prices.",
                      }}
                      onSort={handleSort}
                    />
                    <SortHeader
                      label="Efficiency"
                      col="efficiency"
                      sortKey={sortKey}
                      sortDir={sortDir}
                      tooltip={{
                        title: "Efficiency",
                        body: effTipBody,
                      }}
                      onSort={handleSort}
                    />
                    <SortHeader
                      label={copy.volumeCol}
                      col="volume"
                      sortKey={sortKey}
                      sortDir={sortDir}
                      align="num"
                      onSort={handleSort}
                    />
                    <SortHeader
                      label={copy.rateCol}
                      col="rate"
                      sortKey={sortKey}
                      sortDir={sortDir}
                      align="num"
                      tooltip={{
                        title: `Spend per ${unitWord}`,
                        body: `What each ${unitWord} costs on average.`,
                      }}
                      onSort={handleSort}
                    />
                    <SortHeader
                      label={copy.extraCol}
                      col="extra"
                      sortKey={sortKey}
                      sortDir={sortDir}
                      align="num"
                      tooltip={
                        metric === "commits"
                          ? {
                              title: "Spend per 100 net lines",
                              body: "What 100 new lines of code cost, less any lines deleted.",
                            }
                          : undefined
                      }
                      onSort={handleSort}
                    />
                    <th class="row-chev-cell" aria-hidden="true" />
                  </tr>
                </thead>
                <tbody>
                  {visibleRows.length === 0 ? (
                    <tr>
                      <td colSpan={7} class="empty-state" style="padding:18px;">
                        No {copy.tableTitle.toLowerCase()} match &ldquo;{tableQuery.trim()}&rdquo;.
                      </td>
                    </tr>
                  ) : (
                    visibleRows.slice(0, 40).map((r) => {
                      const isCross = hoveredRepo === r.repo_label;
                      const rate = metricRateOf(r, metric);
                      const effPct = efficiencyPct(rate, medianRate);
                      const isOutlier =
                        rate !== null &&
                        medianRate !== null &&
                        medianRate > 0 &&
                        rate >= medianRate * 2;
                      const display = splitScopedLabel(r.repo_label, orgLabels);
                      const volume = metricVolumeOf(r, metric);
                      const extra = metricExtraOf(r, metric);
                      return (
                        <tr
                          key={r.repo_label}
                          class={isCross ? "clickable row-cross-hover" : "clickable"}
                          tabIndex={0}
                          onMouseEnter={() => setHoveredRepo(r.repo_label)}
                          onMouseLeave={() => setHoveredRepo(null)}
                          onClick={() => onOpenRepo(r.repo_label)}
                          onKeyDown={(e) => {
                            if (e.key === "Enter" || e.key === " ") {
                              e.preventDefault();
                              onOpenRepo(r.repo_label);
                            }
                          }}
                        >
                          <td>
                            <span class="cell-stack">
                              <span class="cell-primary">{display.primary}</span>
                              {display.secondary && (
                                <span class="cell-secondary">{display.secondary}</span>
                              )}
                            </span>
                          </td>
                          <td class="num">{fmtUsd(r.spend_usd)}</td>
                          <td class="inline-bar-cell">
                            <div
                              class="efficiency-meter"
                              role="img"
                              title={
                                rate !== null
                                  ? `${fmtUsd(rate)} per ${unitWord}${medianRate !== null ? `, typical is ${fmtUsd(medianRate)}` : ""}`
                                  : `No ${copy.unit} data in range`
                              }
                              aria-label={
                                rate !== null
                                  ? `${isOutlier ? "Expensive" : "Typical"}, ${fmtUsd(rate)} per ${unitWord}`
                                  : `No ${copy.unit} data`
                              }
                            >
                              <div class="meter">
                                <div
                                  class={isOutlier ? "meter-fill chart-2" : "meter-fill chart-1"}
                                  style={`width: ${rate !== null ? Math.max(2, effPct) : 0}%`}
                                />
                              </div>
                              <span class="meter-benchmark" aria-hidden="true" />
                            </div>
                          </td>
                          <td
                            class="num"
                            title={
                              metric === "outcomes"
                                ? `${fmtNum(r.tracked_outcomes_count)} tracked · ${fmtNum(r.inferred_artifact_count)} inferred`
                                : undefined
                            }
                          >
                            {metric === "hours" ? fmtNum(volume, 1) : fmtNum(volume)}
                          </td>
                          <td class="num">{rate !== null ? fmtUsd(rate) : "—"}</td>
                          <td class="num">
                            {metric === "commits"
                              ? extra !== null
                                ? fmtUsd(extra)
                                : "—"
                              : metric === "outcomes"
                                ? fmtNum(extra ?? 0, 1)
                                : fmtNum(extra ?? 0)}
                          </td>
                          <td class="row-chev-cell">
                            <IconChevronRight size={14} class="row-chev" />
                          </td>
                        </tr>
                      );
                    })
                  )}
                </tbody>
              </table>
            </div>
          </div>
        </>
      )}

      <div class="card">
        <h2 class="panel-title">Devices</h2>
        <p class="muted device-line" style="font-size:14px;">
          <IconLaptop size={15} />
          <span>Local device:</span>
          <strong class="mono">{devices.local_device}</strong>
        </p>

        {deviceSpendRows.length > 0 && (
          <div style="margin:14px 0 20px;">
            <h3
              class="muted"
              style="margin:0 0 8px; font-size:var(--wc-text-label-medium); font-weight:600;"
            >
              Per-device spend
            </h3>
            <div class="table-wrap" role="region" aria-label="Spend per device table" tabIndex={0}>
              <table>
                <thead>
                  <tr>
                    <th>Device</th>
                    <th class="num">Share</th>
                    <th class="num">Sessions</th>
                    <th class="num">Active hrs</th>
                    <th class="num">Spend</th>
                  </tr>
                </thead>
                <tbody>
                  {deviceSpendRows.map((d) => (
                    <tr key={d.device_id}>
                      <td class="mono">{d.device_id}</td>
                      <td class="num">{fmtNum(d.share_pct, 1)}%</td>
                      <td class="num">{fmtNum(d.sessions)}</td>
                      <td class="num">{fmtNum(d.active_hours, 1)}</td>
                      <td class="num">{fmtUsd(d.cost_usd)}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          </div>
        )}

        <span class="panel-title-wrap" style="margin-bottom:8px;">
          <h3 class="muted" style="margin:0; font-size:var(--wc-text-label-medium); font-weight:600;">
            Sync peers
          </h3>
          <RichTooltip
            title="Sync peers"
            body="Add another device with burnlog sync pull --peer <host>, or sync through a shared folder or S3."
          />
        </span>
        {devices.peers.length === 0 ? (
          <div class="empty-state" style="padding:20px;">
            No sync peers.
          </div>
        ) : (
          <div class="table-wrap" role="region" aria-label="Sync peers table" tabIndex={0}>
            <table>
              <thead>
                <tr>
                  <th>Device</th>
                  <th>Transport</th>
                  <th>Endpoint</th>
                  <th class="num">Last sync</th>
                </tr>
              </thead>
              <tbody>
                {devices.peers.map((p) => (
                  <tr key={`${p.device_id}-${p.transport}`}>
                    <td class="mono">{p.device_id}</td>
                    <td>
                      <span class="badge">{p.transport}</span>
                    </td>
                    <td class="mono muted">{p.endpoint}</td>
                    <td class="num">
                      {p.last_sync_ms > 0 ? new Date(p.last_sync_ms).toLocaleString() : "—"}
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
