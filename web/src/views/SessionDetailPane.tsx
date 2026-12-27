import { Fragment } from "preact";
import { useEffect, useMemo, useState } from "preact/hooks";
import { SessionDetailResp, SessionRow, fmtBytes, fmtMs, fmtNum, fmtTok, fmtUsd } from "../api";
import { ContextSawtoothChart, SawtoothEntry } from "../charts";
import { IconChevronRight, IconMaximize, IconX } from "../icons";
import { MessageCostsCard } from "./MessageCostsCard";
import { RichTooltip, formatAgent, formatCategory, formatSlugName, shortSessionId } from "../ui";

type DrawerMode = "timeline" | "peak" | "first";

interface TurnEntry {
  idx: number;
  turn: SessionDetailResp["turns"][number];
  ctx: number;
  compacted: boolean;
}

export function SessionDetailPane({
  detail,
  sessionRow,
  orgLabels,
  loading,
  expanded,
  onExpand,
  onClose,
}: {
  detail: SessionDetailResp;
  sessionRow: SessionRow | null;
  orgLabels: Map<string, string>;
  loading: boolean;
  expanded: boolean;
  onExpand: () => void;
  onClose: () => void;
}) {
  const [mode, setMode] = useState<DrawerMode>("timeline");
  const [expandedTurnId, setExpandedTurnId] = useState<string | null>(null);
  const [selectedTurnIdx, setSelectedTurnIdx] = useState<number | null>(null);

  useEffect(() => {
    setExpandedTurnId(null);
    setSelectedTurnIdx(null);
  }, [detail.session_key]);

  const toolsByTurn = useMemo(() => {
    const map = new Map<string, SessionDetailResp["tool_calls"]>();
    for (const tc of detail.tool_calls) {
      const list = map.get(tc.turn_id);
      if (list) list.push(tc);
      else map.set(tc.turn_id, [tc]);
    }
    return map;
  }, [detail.tool_calls]);

  const analysis = useMemo(() => {
    const entries: TurnEntry[] = [];
    let prevCtx = 0;
    let peakCtx = 0;
    let peakIdx = 0;
    let compactions = 0;
    for (let i = 0; i < detail.turns.length; i++) {
      const turn = detail.turns[i];
      const ctx =
        turn.tokens.input +
        turn.tokens.cache_read +
        turn.tokens.cache_write_5m +
        turn.tokens.cache_write_1h;
      const compacted = prevCtx > 0 && ctx < prevCtx * 0.6;
      if (compacted) compactions++;
      if (ctx > peakCtx) {
        peakCtx = ctx;
        peakIdx = i;
      }
      entries.push({ idx: i, turn, ctx, compacted });
      prevCtx = ctx;
    }
    return { entries, peakCtx, peakIdx, compactions };
  }, [detail.turns]);

  const sawtoothEntries = useMemo<SawtoothEntry[]>(
    () =>
      analysis.entries.map((e) => ({
        idx: e.idx,
        turnId: e.turn.turn_id,
        model: e.turn.model,
        ctx: e.ctx,
        costUsd: e.turn.cost_usd,
        compacted: e.compacted,
      })),
    [analysis.entries],
  );

  const displayed = useMemo(() => {
    const { entries, peakIdx } = analysis;
    if (mode === "first") {
      return entries.slice(0, 100);
    }
    if (mode === "peak") {
      return [...entries].sort((a, b) => b.ctx - a.ctx).slice(0, 100);
    }
    if (entries.length <= 120) {
      return entries;
    }
    const chosen = new Set<number>();
    const samples = 100;
    for (let i = 0; i < samples; i++) {
      chosen.add(Math.round((i * (entries.length - 1)) / (samples - 1)));
    }
    chosen.add(peakIdx);
    const compactionIndices = entries.filter((e) => e.compacted).map((e) => e.idx);
    const maxExtra = 120 - chosen.size;
    if (compactionIndices.length <= maxExtra) {
      for (const idx of compactionIndices) chosen.add(idx);
    } else if (maxExtra > 0) {
      for (let i = 0; i < maxExtra; i++) {
        const pick = Math.round((i * (compactionIndices.length - 1)) / Math.max(maxExtra - 1, 1));
        chosen.add(compactionIndices[pick]);
      }
    }
    if (selectedTurnIdx !== null && !chosen.has(selectedTurnIdx) && selectedTurnIdx < entries.length) {
      chosen.add(selectedTurnIdx);
    }
    return Array.from(chosen)
      .sort((a, b) => a - b)
      .slice(0, 121)
      .map((idx) => entries[idx]);
  }, [analysis, mode, selectedTurnIdx]);

  const visibleMaxCtx = useMemo(() => Math.max(...displayed.map((d) => d.ctx), 1), [displayed]);

  return (
    <div
      class="detail-stack"
      style={loading ? "opacity:0.65; transition:opacity 160ms;" : undefined}
    >
      <div class="card">
        <div class="detail-header">
          <div class="detail-header-main">
            <h2 class="panel-title">
              {detail.title ?? (sessionRow ? formatSlugName(sessionRow.product) : "Session")}
            </h2>
          </div>
          {!expanded && (
            <div class="detail-header-actions">
              <button
                class="icon-btn"
                type="button"
                aria-label="Expand session"
                title="Expand to full view"
                onClick={onExpand}
              >
                <IconMaximize size={16} />
              </button>
              <button
                class="icon-btn"
                type="button"
                aria-label="Close panel"
                title="Hide detail panel"
                onClick={onClose}
              >
                <IconX size={16} />
              </button>
            </div>
          )}
        </div>
        <div class="session-meta-row">
          {sessionRow && (
            <span class="session-meta-group">
              {[
                orgLabels.get(sessionRow.org) ?? formatSlugName(sessionRow.org),
                detail.title ? formatSlugName(sessionRow.product) : null,
              ]
                .filter(Boolean)
                .join(" / ")}
            </span>
          )}
          <span class="session-meta-group">
            {sessionRow && <span class="badge">{formatAgent(sessionRow.source)}</span>}
            {sessionRow && <span>{sessionRow.device_id}</span>}
            <span class="badge mono" title={detail.session_key}>
              {shortSessionId(detail.session_key)}
            </span>
            {detail.labels &&
              detail.labels.map((label) => (
                <span class="badge ok" key={label}>
                  {label}
                </span>
              ))}
          </span>
        </div>

        <div class="detail-metrics-row">
          <div>
            <div class="detail-stat-label">Turns</div>
            <div class="detail-stat-value">{fmtNum(detail.turns.length)}</div>
          </div>
          <div>
            <div class="detail-stat-label">Peak context</div>
            <div class="detail-stat-value">{fmtTok(analysis.peakCtx)}</div>
          </div>
          <div>
            <div class="detail-stat-label">Compactions</div>
            <div class="detail-stat-value">{fmtNum(analysis.compactions)}</div>
          </div>
          <div>
            <div class="detail-stat-label">Tool calls</div>
            <div class="detail-stat-value">{fmtNum(detail.tool_calls.length)}</div>
          </div>
        </div>
      </div>

      {detail.message_costs && detail.message_costs.messages.length > 0 && (
        <MessageCostsCard key={detail.session_key} costs={detail.message_costs} />
      )}

      <ContextSawtoothChart
        entries={sawtoothEntries}
        height={expanded ? 185 : 150}
        onSelectTurn={(idx) => {
          setMode("timeline");
          setSelectedTurnIdx(idx);
          const turn = analysis.entries[idx]?.turn;
          if (turn && (toolsByTurn.get(turn.turn_id)?.length ?? 0) > 0) {
            setExpandedTurnId(turn.turn_id);
          }
        }}
      />

      <div class="card">
        <div class="panel-head">
          <div class="panel-head-actions">
            <h2 class="panel-title">Turns</h2>
            <div class="segmented" role="tablist" aria-label="Turn display mode">
              {(
                [
                  ["timeline", "Timeline"],
                  ["peak", "Peak turns"],
                  ["first", "First 100"],
                ] as [DrawerMode, string][]
              ).map(([id, label]) => (
                <button
                  key={id}
                  type="button"
                  role="tab"
                  aria-selected={mode === id}
                  class={mode === id ? "active" : ""}
                  onClick={() => setMode(id)}
                >
                  {label}
                </button>
              ))}
            </div>
          </div>
          <span class="panel-meta">
            {fmtNum(displayed.length)} of {fmtNum(detail.turns.length)}
          </span>
        </div>

        <div class="table-wrap" role="region" aria-label="Turns table" tabIndex={0}>
          <table>
            <thead>
              <tr>
                <th class="num">#</th>
                <th>Model</th>
                <th>
                  <span class="th-inner">
                    <span>Context</span>
                    <RichTooltip
                      title="Context window"
                      body="How much the model had to reread on each turn."
                    />
                  </span>
                </th>
                <th class="num">Spend</th>
              </tr>
            </thead>
            <tbody>
              {displayed.map(({ idx, turn, ctx, compacted }) => {
                const calls = toolsByTurn.get(turn.turn_id) ?? [];
                const expandable = calls.length > 0;
                const open = expandable && expandedTurnId === turn.turn_id;
                const rowClass = `${compacted ? "row-compact" : ""}${expandable ? " clickable" : ""}${open ? " row-expanded" : ""}${selectedTurnIdx === idx ? " row-selected-turn" : ""}`.trim();
                const rowKey = `${turn.turn_id}-${idx}`;
                return (
                  <Fragment key={rowKey}>
                    <tr
                      class={rowClass || undefined}
                      onClick={
                        expandable
                          ? () =>
                              setExpandedTurnId((prev) =>
                                prev === turn.turn_id ? null : turn.turn_id,
                              )
                          : undefined
                      }
                    >
                      <td class="num muted">{fmtNum(idx + 1)}</td>
                      <td class="mono">
                        <span class="cell-with-icon">
                          {expandable ? (
                            <button
                              type="button"
                              class="chev-slot chev-btn"
                              aria-expanded={open}
                              aria-label={`Tools used in turn ${idx + 1}`}
                            >
                              <IconChevronRight size={14} class={open ? "chev open" : "chev"} />
                            </button>
                          ) : (
                            <span class="chev-slot" />
                          )}
                          <span>
                            {turn.model}{" "}
                            {compacted && <span class="badge warning">compact</span>}{" "}
                            {expandable && (
                              <span class="badge">
                                {calls.length} {calls.length === 1 ? "tool" : "tools"}
                              </span>
                            )}
                          </span>
                        </span>
                      </td>
                      <td>
                        <div class="ctx-cell">
                          <div class="meter">
                            <div
                              class={`meter-fill ${compacted ? "chart-2" : "chart-6"}`}
                              style={`width:${ctx > 0 ? Math.max(3, (ctx / visibleMaxCtx) * 100) : 0}%`}
                            />
                          </div>
                          <span class="ctx-tok">{fmtTok(ctx)}</span>
                        </div>
                      </td>
                      <td class="num">{fmtUsd(turn.cost_usd)}</td>
                    </tr>
                    {open && (
                      <tr class="detail-row">
                        <td colSpan={4}>
                          <div class="tool-call-list">
                            {calls.map((tc) => (
                              <div class="tool-call-item" key={tc.call_id}>
                                <span class="mono">
                                  <strong>{tc.tool_name}</strong>
                                  {tc.program ? <span class="muted"> {tc.program}</span> : null}{" "}
                                  <span
                                    class="muted"
                                    title={tc.rule_name ? `Rule: ${tc.rule_name}` : undefined}
                                  >
                                    · {formatCategory(tc.category)}
                                  </span>
                                  {tc.is_user_rule && (
                                    <>
                                      {" "}
                                      <span class="badge ok" title={tc.rule_name}>
                                        custom
                                      </span>
                                    </>
                                  )}
                                </span>
                                <span class="muted">
                                  {fmtBytes(tc.output_bytes)}
                                  {tc.image_bytes > 0 ? ` + ${fmtBytes(tc.image_bytes)} img` : ""}
                                </span>
                                <span class="muted">{fmtMs(tc.duration_ms)}</span>
                                <span>
                                  {tc.is_error && <span class="badge critical">error</span>}
                                </span>
                              </div>
                            ))}
                          </div>
                        </td>
                      </tr>
                    )}
                  </Fragment>
                );
              })}
            </tbody>
          </table>
        </div>
      </div>
    </div>
  );
}
