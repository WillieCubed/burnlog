import { useMemo } from "preact/hooks";
import { InsightsResp, ProjectsResp, SummaryResp, fmtNum, fmtTok, fmtUsd } from "../api";
import {
  CHART_COLORS,
  DailySpendChart,
  SunburstChart,
  SunburstNode,
} from "../charts";
import { ActivityHeatmap } from "../charts/ActivityHeatmap";
import { ModelBreakdown } from "../charts/ModelBreakdown";
import {
  IconClock,
  IconDollar,
  IconGauge,
  IconMaximize,
  IconZap,
} from "../icons";
import { RichTooltip, formatAgent, formatSlugName } from "../ui";

export function OverviewView({
  data,
  orgs,
  products,
  insights,
  activeSource,
  globalSince,
  onToggleSource,
  onOpenDay,
  onExpandSpendMap,
  onDrillProject,
}: {
  data: SummaryResp;
  orgs: ProjectsResp | null;
  products: ProjectsResp | null;
  insights?: InsightsResp | null;
  activeSource: string;
  globalSince: string;
  onToggleSource: (name: string) => void;
  onOpenDay: (since: string, until: string) => void;
  onExpandSpendMap: () => void;
  onDrillProject: (orgKey: string, productKey?: string) => void;
}) {
  const orgLabels = useMemo(() => {
    const map = new Map<string, string>();
    for (const o of orgs?.rows ?? []) map.set(o.key, formatSlugName(o.label));
    return map;
  }, [orgs]);

  const sunburstOrgs = useMemo<SunburstNode[]>(() => {
    if (!products) return [];
    const byOrg = new Map<string, SunburstNode>();
    for (const r of products.rows) {
      const slash = r.key.indexOf("/");
      const orgKey = slash >= 0 ? r.key.slice(0, slash) : r.key;
      const prodLabel =
        slash >= 0
          ? formatSlugName(r.label.slice(r.label.indexOf("/") + 1))
          : formatSlugName(r.label);
      let node = byOrg.get(orgKey);
      if (!node) {
        node = {
          key: orgKey,
          label: orgLabels.get(orgKey) ?? formatSlugName(orgKey),
          value: 0,
          children: [],
        };
        byOrg.set(orgKey, node);
      }
      node.value += r.cost_usd;
      if (orgKey !== "unmapped") {
        node.children.push({ key: r.key, label: prodLabel, value: r.cost_usd });
      }
    }
    const list = Array.from(byOrg.values()).sort((a, b) => b.value - a.value);
    for (const n of list) n.children.sort((a, b) => b.value - a.value);
    return list;
  }, [products, orgLabels]);

  const tokenMix = useMemo(() => {
    let cacheRead = 0;
    let cacheWrite = 0;
    let input = 0;
    let output = 0;
    let reasoning = 0;
    for (const d of data.daily) {
      if (!d.tokens) continue;
      cacheRead += d.tokens.cache_read;
      cacheWrite += d.tokens.cache_write_5m + d.tokens.cache_write_1h;
      input += d.tokens.input;
      output += d.tokens.output;
      reasoning += d.tokens.reasoning;
    }
    const total = cacheRead + cacheWrite + input + output + reasoning;
    return {
      total,
      buckets: [
        { label: "Cache read", value: cacheRead, color: CHART_COLORS[0] },
        { label: "Cache write", value: cacheWrite, color: CHART_COLORS[2] },
        { label: "Input", value: input, color: CHART_COLORS[1] },
        { label: "Output", value: output, color: CHART_COLORS[3] },
        { label: "Reasoning", value: reasoning, color: CHART_COLORS[4] },
      ].filter((b) => b.value > 0),
    };
  }, [data.daily]);

  if (data.total_sessions === 0) {
    return (
      <div class="card empty-state">
        No indexed sessions match this filter. Click <strong>Refresh index</strong> to scan local
        harness logs.
      </div>
    );
  }
  const sources = Object.entries(data.by_source).sort((a, b) => b[1].cost_usd - a[1].cost_usd);
  const maxSrc = Math.max(...sources.map((s) => s[1].cost_usd), 1);

  return (
    <>
      <div class="grid-kpi">
        <div class="card">
          <div class="kpi-label">
            <IconDollar size={14} />
            <span>Estimated spend</span>
            <RichTooltip
              title="API-equivalent spend"
              body="Token usage priced at bundled provider API rates, including input, output, reasoning, and cache tiers."
            />
          </div>
          <div class="kpi-value">{fmtUsd(data.total_cost_usd)}</div>
          <div class="kpi-sub">
            {fmtNum(data.total_sessions)} sessions · {fmtTok(data.total_tokens)} tokens
          </div>
        </div>
        <div class="card">
          <div class="kpi-label">
            <IconClock size={14} />
            <span>Wall-clock time</span>
            <RichTooltip
              title="Active wall-clock hours"
              body="Merged calendar time with at least one active session, bridging idle gaps up to 15 minutes."
            />
          </div>
          <div class="kpi-value">{fmtNum(data.hours.wall_clock_hours, 1)}h</div>
          <div class="kpi-sub">{fmtNum(data.hours.session_hours, 1)} session-hrs</div>
        </div>
        <div class="card">
          <div class="kpi-label">
            <IconZap size={14} />
            <span>Parallel sessions</span>
            <RichTooltip
              title="Average concurrency"
              body="Total session-hours divided by wall-clock hours. Shows how many sessions ran side by side on average."
            />
          </div>
          <div class="kpi-value">{fmtNum(data.hours.avg_concurrency, 2)}x</div>
          <div class="kpi-sub">Avg concurrent</div>
        </div>
        <div class="card">
          <div class="kpi-label">
            <IconGauge size={14} />
            <span>Hourly rate</span>
            <RichTooltip
              title="Spend per wall hour"
              body="Estimated spend divided by active wall-clock hours. Session rate divides by total session-hours instead."
            />
          </div>
          <div class="kpi-value">{fmtUsd(data.hours.usd_per_wall_hour)}</div>
          <div class="kpi-sub">{fmtUsd(data.hours.usd_per_session_hour)} / session-hr</div>
        </div>
      </div>

      <div class="two-col">
        <DailySpendChart daily={data.daily} globalSince={globalSince} onOpenDay={onOpenDay} />
        <div class="card">
          <h2 class="panel-title">By harness</h2>
          <div class="source-list">
            {sources.map(([name, s]) => (
              <button
                type="button"
                class={activeSource === name ? "source-row active" : "source-row"}
                key={name}
                aria-pressed={activeSource === name}
                onClick={() => onToggleSource(name)}
              >
                <strong>{formatAgent(name)}</strong>
                <div class="meter">
                  <div class="meter-fill chart-1" style={`width: ${(s.cost_usd / maxSrc) * 100}%`} />
                </div>
                <span class="num">{fmtUsd(s.cost_usd)}</span>
              </button>
            ))}
          </div>
        </div>
      </div>

      {(sunburstOrgs.length > 0 || tokenMix.total > 0) && (
        <div class="two-col-even">
          <div class="card">
            <div class="panel-head">
              <h2 class="panel-title">Spend map</h2>
              <button
                type="button"
                class="icon-btn icon-btn-sm"
                aria-label="Expand spend map"
                title="Expand spend map"
                onClick={onExpandSpendMap}
              >
                <IconMaximize size={15} />
              </button>
            </div>
            {sunburstOrgs.length > 0 ? (
              <SunburstChart
                orgs={sunburstOrgs}
                total={data.total_cost_usd}
                onSelect={onDrillProject}
              />
            ) : (
              <div class="empty-state">No attributed project spend yet.</div>
            )}
          </div>
          <div class="card">
            <h2 class="panel-title">Token mix</h2>
            {tokenMix.total > 0 ? (
              <>
                <div class="token-mix-hero">
                  <span class="token-mix-total">{fmtTok(tokenMix.total)}</span>
                  <span class="token-mix-unit">tokens</span>
                </div>
                <div class="stack-bar">
                  {tokenMix.buckets.map((b) => (
                    <div
                      key={b.label}
                      style={`width:${Math.max(0.6, (b.value / tokenMix.total) * 100)}%; background:${b.color};`}
                      title={`${b.label}: ${fmtTok(b.value)} (${((b.value / tokenMix.total) * 100).toFixed(1)}%)`}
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
                <div class="token-mix-rows">
                  {tokenMix.buckets.map((b) => {
                    const pct = (b.value / tokenMix.total) * 100;
                    return (
                      <div class="token-mix-row" key={b.label}>
                        <span class="swatch" style={`background:${b.color};`} />
                        <span class="token-mix-label">{b.label}</span>
                        <div class="meter">
                          <div
                            class="meter-fill"
                            style={`width:${Math.max(1, pct)}%; background:${b.color};`}
                          />
                        </div>
                        <span class="token-mix-val">{fmtTok(b.value)}</span>
                        <span class="token-mix-pct">{pct.toFixed(1)}%</span>
                      </div>
                    );
                  })}
                </div>
                {insights && (() => {
                  const cache = insights.cache;
                  const sub = insights.subagent;
                  const promptTokens =
                    cache.input_tokens +
                    cache.cache_read_tokens +
                    cache.cache_write_5m_tokens +
                    cache.cache_write_1h_tokens;
                  const savingsBody =
                    cache.est_cache_write_penalty_usd > 0
                      ? `Difference between uncached input rates and cached read pricing. Cache writes added roughly ${fmtUsd(cache.est_cache_write_penalty_usd)}.`
                      : "Difference between uncached input rates and cached read pricing across prompt tokens.";
                  return (
                    <div class="token-mix-metrics">
                      <div class="token-mix-metric">
                        <span class="token-mix-metric-label">
                          <span>Cache hit rate</span>
                          <RichTooltip
                            title="Cache hit rate"
                            body={
                              promptTokens > 0
                                ? `Share of prompt tokens served from cache (${fmtTok(cache.cache_read_tokens)} read out of ${fmtTok(promptTokens)} prompt tokens).`
                                : "No prompt tokens recorded in this filter."
                            }
                          />
                        </span>
                        <strong class="token-mix-metric-value">
                          {cache.cache_hit_rate_pct.toFixed(1)}%
                        </strong>
                      </div>
                      <div class="token-mix-metric">
                        <span class="token-mix-metric-label">
                          <span>Est. cache savings</span>
                          <RichTooltip title="Estimated cache savings" body={savingsBody} />
                        </span>
                        <strong class="token-mix-metric-value">
                          {fmtUsd(cache.est_cache_savings_usd)}
                        </strong>
                      </div>
                      {sub.subagent_share_pct > 0 && (
                        <div class="token-mix-metric">
                          <span class="token-mix-metric-label">
                            <span>Subagent share</span>
                            <RichTooltip
                              title="Subagent spend share"
                              body={`Portion of estimated spend from subagent sessions (${fmtUsd(sub.subagent_cost_usd)} across ${fmtNum(sub.subagent_turns)} turns in ${fmtNum(sub.subagent_sessions)} sessions).`}
                            />
                          </span>
                          <strong class="token-mix-metric-value">
                            {sub.subagent_share_pct.toFixed(1)}%
                          </strong>
                        </div>
                      )}
                    </div>
                  );
                })()}
              </>
            ) : (
              <div class="empty-state">No token breakdown available.</div>
            )}
          </div>
        </div>
      )}

      <div class="overview-insights-grid">
        <ModelBreakdown insights={insights} />
        <ActivityHeatmap insights={insights} />
      </div>
    </>
  );
}
