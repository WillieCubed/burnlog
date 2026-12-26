import { useMemo } from "preact/hooks";
import { InsightsResp, fmtNum, fmtTok, fmtUsd } from "../api";
import { RichTooltip } from "../ui";

const MAX_VISIBLE_MODELS = 8;

interface DisplayModelRow {
  key: string;
  model: string;
  subtitle?: string;
  cost_usd: number;
  share_pct: number;
  turns: number;
  tokens: number;
  is_local: boolean;
  is_other: boolean;
}

export function ModelBreakdown({ insights }: { insights?: InsightsResp | null }) {
  const modelData = insights?.models ?? null;

  const rows = useMemo<DisplayModelRow[]>(() => {
    if (!modelData || modelData.rows.length === 0) return [];
    const sorted = [...modelData.rows].sort(
      (a, b) =>
        b.cost_usd - a.cost_usd ||
        b.turns - a.turns ||
        a.model.localeCompare(b.model),
    );
    const visible = sorted.slice(0, MAX_VISIBLE_MODELS).map<DisplayModelRow>((r) => ({
      key: r.model,
      model: r.model,
      cost_usd: r.cost_usd,
      share_pct: r.share_pct,
      turns: r.turns,
      tokens: r.tokens,
      is_local: r.is_local,
      is_other: false,
    }));
    const remainder = sorted.slice(MAX_VISIBLE_MODELS);
    if (remainder.length > 0) {
      const otherCost = remainder.reduce((sum, r) => sum + r.cost_usd, 0);
      const otherShare = remainder.reduce((sum, r) => sum + r.share_pct, 0);
      const otherTurns = remainder.reduce((sum, r) => sum + r.turns, 0);
      const otherTokens = remainder.reduce((sum, r) => sum + r.tokens, 0);
      const allLocal = remainder.every((r) => r.is_local);
      visible.push({
        key: "__other__",
        model: "Other",
        subtitle: `${remainder.length} ${remainder.length === 1 ? "model" : "models"}`,
        cost_usd: otherCost,
        share_pct: otherShare,
        turns: otherTurns,
        tokens: otherTokens,
        is_local: allLocal,
        is_other: true,
      });
    }
    return visible;
  }, [modelData]);

  const localPct = modelData?.local_offload_share_pct ?? 0;

  return (
    <div class="card model-card">
      <div class="panel-head">
        <span class="panel-title-wrap">
          <h2 class="panel-title">By model</h2>
          <RichTooltip
            title="Model spend breakdown"
            body="Estimated spend, turn volume, and share grouped by normalized model ID. Shows the top 8 models and collapses the remainder into Other."
          />
        </span>
        {modelData && localPct > 0 && (
          <div class="panel-head-actions">
            <span class="badge ok">
              {localPct.toFixed(1)}% local offload
            </span>
            <RichTooltip
              title="Local offload share"
              body={`${fmtNum(modelData.local_turns)} of ${fmtNum(modelData.total_turns)} turns ran on local models with zero provider API spend.`}
            />
          </div>
        )}
      </div>

      {rows.length === 0 ? (
        <div class="empty-state">
          {insights ? "No model usage recorded for this filter." : "Model breakdown unavailable."}
        </div>
      ) : (
        <div class="table-wrap">
          <table class="model-table">
            <thead>
              <tr>
                <th>Model</th>
                <th>Share</th>
                <th class="num">Turns</th>
                <th class="num">Spend</th>
              </tr>
            </thead>
            <tbody>
              {rows.map((row) => {
                const clampedShare = Math.max(0, Math.min(100, row.share_pct));
                const fillWidth =
                  row.share_pct > 0 ? Math.max(1.5, clampedShare) : 0;
                const fillColor = row.is_other
                  ? "var(--wc-chart-6)"
                  : row.is_local
                    ? "var(--wc-chart-3)"
                    : "var(--wc-chart-1)";
                return (
                  <tr
                    key={row.key}
                    title={`${row.model}: ${fmtUsd(row.cost_usd)} · ${fmtNum(row.turns)} turns · ${fmtTok(row.tokens)} tokens`}
                  >
                    <td class="model-name-cell">
                      <div class="model-name-wrap">
                        <span class={row.is_other ? "model-name is-other" : "model-name"}>
                          {row.model}
                        </span>
                        {row.subtitle && <span class="model-sub">{row.subtitle}</span>}
                        {row.is_local && <span class="badge ok model-local-badge">Local</span>}
                      </div>
                    </td>
                    <td class="model-share-cell">
                      <div class="model-share-wrap">
                        <div class="meter">
                          <div
                            class="meter-fill"
                            style={`width:${fillWidth}%; background:${fillColor};`}
                          />
                        </div>
                        <span class="model-share-pct">{row.share_pct.toFixed(1)}%</span>
                      </div>
                    </td>
                    <td class="num">{fmtNum(row.turns)}</td>
                    <td class="num">{fmtUsd(row.cost_usd)}</td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        </div>
      )}
    </div>
  );
}
