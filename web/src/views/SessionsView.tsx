import { useEffect, useRef, useState } from "preact/hooks";
import { InsightsResp, SessionDetailResp, SessionRow, fmtNum, fmtUsd } from "../api";
import { fmtShortDate } from "../charts";
import { SortDir, SortHeader, toggleSort } from "../components/TableControls";
import type { SessionSortKey } from "../hooks/useTabData";
import { IconArrowLeft, IconPanelRight } from "../icons";
import { RichTooltip, formatAgent, formatSlugName } from "../ui";
import { SessionDetailPane } from "./SessionDetailPane";

function fmtSessionDate(ms: number): string {
  if (!(ms > 0)) return "";
  const d = new Date(ms);
  const y = d.getUTCFullYear();
  const m = String(d.getUTCMonth() + 1).padStart(2, "0");
  const day = String(d.getUTCDate()).padStart(2, "0");
  return fmtShortDate(`${y}-${m}-${day}`);
}

/** The line under a session's name. The product moves here once a title takes the first line. */
function projectLabel(s: SessionRow, orgLabels: Map<string, string>): string {
  const org = orgLabels.get(s.org) ?? formatSlugName(s.org);
  return s.title && s.product !== s.org ? `${org} / ${formatSlugName(s.product)}` : org;
}

function SessionDistributionStrip({
  distribution,
  inCard,
}: {
  distribution: InsightsResp["distribution"];
  inCard?: boolean;
}) {
  return (
    <div
      class={inCard ? "session-dist-strip in-card" : "session-dist-strip"}
      aria-label="Session cost distribution"
    >
      <span class="session-dist-label">
        <span>Session spend</span>
        <RichTooltip
          title="Session cost distribution"
          body={`The most expensive 1% of sessions made up ${distribution.top_1pct_share_pct.toFixed(1)}% of your spend.`}
        />
      </span>
      <span class="session-dist-item">
        <span>Median</span>
        <strong>{fmtUsd(distribution.p50_usd)}</strong>
      </span>
      <span class="session-dist-item">
        <span>P90</span>
        <strong>{fmtUsd(distribution.p90_usd)}</strong>
      </span>
      <span class="session-dist-item">
        <span>P99</span>
        <strong>{fmtUsd(distribution.p99_usd)}</strong>
      </span>
      <span class="session-dist-item">
        <span>Top 5%</span>
        <strong>{distribution.top_5pct_share_pct.toFixed(1)}%</strong>
      </span>
      {distribution.avg_cost_per_user_prompt !== null && (
        <span class="session-dist-item">
          <span>Avg / prompt</span>
          <strong>{fmtUsd(distribution.avg_cost_per_user_prompt)}</strong>
        </span>
      )}
    </div>
  );
}

export function SessionsView({
  rows,
  total,
  hasMore,
  loadingMore,
  insights,
  sortKey,
  sortDir,
  orgLabels,
  selectedKey,
  selectedRow,
  detail,
  detailLoading,
  detailError,
  expanded,
  paneDismissed,
  onChangeSort,
  onLoadMore,
  onSelect,
  onExpand,
  onDock,
  onDismissPane,
  onFilterSource,
}: {
  rows: SessionRow[];
  total: number;
  hasMore: boolean;
  loadingMore: boolean;
  insights?: InsightsResp | null;
  sortKey: SessionSortKey;
  sortDir: SortDir;
  orgLabels: Map<string, string>;
  selectedKey: string | null;
  selectedRow: SessionRow | null;
  detail: SessionDetailResp | null;
  detailLoading: boolean;
  detailError: string | null;
  expanded: boolean;
  paneDismissed: boolean;
  onChangeSort: (key: SessionSortKey, dir: SortDir) => void;
  onLoadMore: () => void;
  onSelect: (k: string) => void;
  onExpand: (k: string) => void;
  onDock: () => void;
  onDismissPane: () => void;
  onFilterSource: (source: string) => void;
}) {
  const listRef = useRef<HTMLDivElement | null>(null);
  const sentinelRef = useRef<HTMLDivElement | null>(null);
  const [showBackTop, setShowBackTop] = useState(false);

  const handleSort = (col: SessionSortKey) => {
    const [k, d] = toggleSort(
      sortKey,
      sortDir,
      col,
      col === "project" || col === "agent" ? "asc" : "desc",
    );
    onChangeSort(k, d);
  };

  useEffect(() => {
    if (paneDismissed || expanded || !hasMore) return;
    const sentinel = sentinelRef.current;
    if (!sentinel || typeof IntersectionObserver === "undefined") return;
    const obs = new IntersectionObserver(
      (entries) => {
        if (entries.some((e) => e.isIntersecting)) onLoadMore();
      },
      { rootMargin: "160px" },
    );
    obs.observe(sentinel);
    return () => obs.disconnect();
  }, [paneDismissed, expanded, hasMore, rows.length, onLoadMore]);

  const handleListKeyDown = (e: KeyboardEvent) => {
    if (e.key !== "ArrowDown" && e.key !== "ArrowUp") return;
    if (rows.length === 0) return;
    const idx = rows.findIndex((r) => r.session_key === selectedKey);
    const nextIdx =
      e.key === "ArrowDown"
        ? Math.min(rows.length - 1, idx < 0 ? 0 : idx + 1)
        : Math.max(0, idx < 0 ? 0 : idx - 1);
    if (nextIdx !== idx) {
      e.preventDefault();
      const target = rows[nextIdx];
      onSelect(target.session_key);
      const btn = listRef.current?.querySelectorAll<HTMLButtonElement>(".session-item-select")[
        nextIdx
      ];
      btn?.scrollIntoView({ block: "nearest" });
    }
  };

  if (expanded && (detail || detailLoading || detailError)) {
    return (
      <div class="session-full-page">
        <div class="session-full-bar">
          <button type="button" class="btn" onClick={onDock}>
            <IconArrowLeft size={15} />
            <span>Back to Sessions</span>
          </button>
          <button type="button" class="btn" onClick={onDock}>
            <IconPanelRight size={15} />
            <span>Dock side panel</span>
          </button>
        </div>
        {detailError ? (
          <div class="card card-error">
            <span class="badge critical">error</span> {detailError}
          </div>
        ) : detailLoading && !detail ? (
          <div class="card empty-state">Loading session waterfall…</div>
        ) : detail ? (
          <SessionDetailPane
            detail={detail}
            sessionRow={selectedRow}
            orgLabels={orgLabels}
            loading={detailLoading}
            expanded={true}
            onExpand={() => {}}
            onClose={onDock}
          />
        ) : null}
      </div>
    );
  }

  if (rows.length === 0) {
    return <div class="card empty-state">No sessions match this filter.</div>;
  }

  const remaining = Math.max(0, total - rows.length);
  const distribution =
    insights && insights.distribution.session_count > 0 ? insights.distribution : null;

  if (paneDismissed) {
    return (
      <div class="card">
        <div class="panel-head">
          <h2 class="panel-title">Sessions</h2>
          <span class="panel-meta">{fmtNum(total)} total</span>
        </div>
        {distribution && <SessionDistributionStrip distribution={distribution} inCard />}
        <div class="table-wrap" role="region" aria-label="Sessions table" tabIndex={0}>
          <table>
            <thead>
              <tr>
                <SortHeader
                  label="Project"
                  col="project"
                  sortKey={sortKey}
                  sortDir={sortDir}
                  onSort={handleSort}
                />
                <SortHeader
                  label="Harness"
                  col="agent"
                  sortKey={sortKey}
                  sortDir={sortDir}
                  onSort={handleSort}
                />
                <th>Device</th>
                <SortHeader
                  label="Date"
                  col="recent"
                  sortKey={sortKey}
                  sortDir={sortDir}
                  onSort={handleSort}
                />
                <SortHeader
                  label="Active"
                  col="active"
                  sortKey={sortKey}
                  sortDir={sortDir}
                  align="num"
                  onSort={handleSort}
                />
                <SortHeader
                  label="Spend"
                  col="cost"
                  sortKey={sortKey}
                  sortDir={sortDir}
                  align="num"
                  onSort={handleSort}
                />
              </tr>
            </thead>
            <tbody>
              {rows.map((s) => (
                <tr
                  class="clickable"
                  key={s.session_key}
                  tabIndex={0}
                  onClick={() => onSelect(s.session_key)}
                  onKeyDown={(e) => {
                    if (e.key === "Enter" || e.key === " ") {
                      e.preventDefault();
                      onSelect(s.session_key);
                    }
                  }}
                >
                  <td>
                    <span class="cell-stack">
                      <span class="cell-primary">{s.title ?? formatSlugName(s.product)}</span>
                      <span class="cell-secondary">{projectLabel(s, orgLabels)}</span>
                    </span>
                  </td>
                  <td>
                    <button
                      type="button"
                      class="badge"
                      onClick={(e) => {
                        e.stopPropagation();
                        onFilterSource(s.source);
                      }}
                    >
                      {formatAgent(s.source)}
                    </button>
                  </td>
                  <td class="muted">{s.device_id}</td>
                  <td class="muted">{fmtSessionDate(s.started_at_ms)}</td>
                  <td class="num">{fmtNum(s.duration_active_ms / 3_600_000, 1)}h</td>
                  <td class="num">{fmtUsd(s.cost_usd)}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
        {hasMore && (
          <div class="table-footer">
            <span>
              Showing {fmtNum(rows.length)} of {fmtNum(total)}
            </span>
            <button
              type="button"
              class="btn btn-compact"
              disabled={loadingMore}
              onClick={onLoadMore}
            >
              {loadingMore ? "Loading…" : `Load more (${fmtNum(remaining)} remaining)`}
            </button>
          </div>
        )}
      </div>
    );
  }

  return (
    <div class="sessions-view">
      {distribution ? (
        <SessionDistributionStrip distribution={distribution} />
      ) : (
        // Holds the strip's height, so the list does not jump when the figures arrive.
        !insights && <div class="session-dist-strip" aria-hidden="true">&nbsp;</div>
      )}
      <div class="list-detail">
      <aside class="session-list-pane" aria-label="Session list">
        <div class="pane-list-head">
          <span class="pane-count">
            {fmtNum(total)} {total === 1 ? "session" : "sessions"}
          </span>
          <select
            class="pane-sort"
            aria-label="Sort sessions"
            value={sortKey}
            onChange={(e) => {
              const next = (e.target as HTMLSelectElement).value as SessionSortKey;
              onChangeSort(next, next === "project" || next === "agent" ? "asc" : "desc");
            }}
          >
            <option value="cost">Sort: Spend</option>
            <option value="recent">Sort: Recent</option>
            <option value="active">Sort: Active</option>
            <option value="agent">Sort: Harness</option>
            <option value="project">Sort: Project</option>
          </select>
        </div>
        <div
          ref={listRef}
          class="session-list-items"
          onScroll={(e) => setShowBackTop((e.currentTarget as HTMLDivElement).scrollTop > 320)}
          onKeyDown={handleListKeyDown}
        >
          {rows.map((s) => {
            const active = selectedKey === s.session_key;
            const dateLabel = fmtSessionDate(s.started_at_ms);
            return (
              <div
                key={s.session_key}
                class={active ? "session-item active" : "session-item"}
              >
                <button
                  type="button"
                  class="session-item-select"
                  aria-current={active ? "true" : undefined}
                  onClick={() => onSelect(s.session_key)}
                >
                  <div class="session-item-top">
                    <span class="session-item-title" title={s.title ?? undefined}>
                      {s.title ?? formatSlugName(s.product)}
                    </span>
                    <span class="session-item-cost">{fmtUsd(s.cost_usd)}</span>
                  </div>
                  <div class="session-item-path">{projectLabel(s, orgLabels)}</div>
                </button>
                <div class="session-item-meta">
                  <button
                    type="button"
                    class="badge"
                    onClick={() => onFilterSource(s.source)}
                  >
                    {formatAgent(s.source)}
                  </button>
                  <span>
                    {s.device_id}
                    {dateLabel ? ` · ${dateLabel}` : ""} ·{" "}
                    {fmtNum(s.duration_active_ms / 3_600_000, 1)}h
                  </span>
                </div>
              </div>
            );
          })}
          {hasMore && (
            <div class="list-footer">
              <div ref={sentinelRef} class="scroll-sentinel" aria-hidden="true" />
              <div class="list-footer-row">
                <span>
                  Showing {fmtNum(rows.length)} of {fmtNum(total)}
                </span>
                {showBackTop && (
                  <button
                    type="button"
                    class="chip"
                    onClick={() => listRef.current?.scrollTo({ top: 0, behavior: "smooth" })}
                  >
                    Top
                  </button>
                )}
              </div>
              <button
                type="button"
                class="btn list-load-more"
                disabled={loadingMore}
                onClick={onLoadMore}
              >
                {loadingMore ? "Loading…" : `Load more (${fmtNum(remaining)} remaining)`}
              </button>
            </div>
          )}
          {!hasMore && rows.length > 15 && showBackTop && (
            <div class="list-footer">
              <div class="list-footer-row">
                <span>All {fmtNum(total)} loaded</span>
                <button
                  type="button"
                  class="chip"
                  onClick={() => listRef.current?.scrollTo({ top: 0, behavior: "smooth" })}
                >
                  Top
                </button>
              </div>
            </div>
          )}
        </div>
      </aside>

      <section class="session-detail-pane" aria-label="Session detail">
        {detailError ? (
          <div class="card card-error">
            <span class="badge critical">error</span> {detailError}
          </div>
        ) : detailLoading && !detail ? (
          <div class="card empty-state">Loading session waterfall…</div>
        ) : detail ? (
          <SessionDetailPane
            detail={detail}
            sessionRow={selectedRow}
            orgLabels={orgLabels}
            loading={detailLoading}
            expanded={false}
            onExpand={() => onExpand(detail.session_key)}
            onClose={onDismissPane}
          />
        ) : (
          <div class="card empty-state">Select a session from the list to inspect its turns.</div>
        )}
      </section>
      </div>
    </div>
  );
}
