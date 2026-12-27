import renderToString from "preact-render-to-string";
import { describe, expect, it } from "vitest";
import { OverviewView } from "../views/OverviewView";
import { BloatView } from "../views/BloatView";
import { SessionDetailPane } from "../views/SessionDetailPane";

describe("rules and labels UI", () => {
  it("renders skipped_notice on OverviewView only when present", () => {
    const base = {
      total_cost_usd: 10,
      total_sessions: 1,
      total_turns: 2,
      total_tokens: 1000,
      by_source: { claude: { sessions: 1, turns: 2, tokens: 1000, cost_usd: 10 } },
      hours: {
        gap_minutes: 15,
        wall_clock_hours: 1,
        session_hours: 1,
        avg_concurrency: 1,
        total_cost_usd: 10,
        usd_per_wall_hour: 10,
        usd_per_session_hour: 10,
      },
      daily: [],
    };
    const without = renderToString(
      <OverviewView
        data={base}
        orgs={null}
        products={null}
        activeSource=""
        globalSince=""
        onToggleSource={() => {}}
        onOpenDay={() => {}}
        onExpandSpendMap={() => {}}
        onDrillProject={() => {}}
      />,
    );
    expect(without).not.toContain("Skipped by rules.toml");

    const withNotice = renderToString(
      <OverviewView
        data={{ ...base, skipped_notice: "Skipped by rules.toml (harnesses: lmstudio)" }}
        orgs={null}
        products={null}
        activeSource=""
        globalSince=""
        onToggleSource={() => {}}
        onOpenDay={() => {}}
        onExpandSpendMap={() => {}}
        onDrillProject={() => {}}
      />,
    );
    expect(withNotice).toContain("Skipped by rules.toml (harnesses: lmstudio)");
  });

  it("renders user rule provenance and unnamed shell programs in BloatView", () => {
    const html = renderToString(
      <BloatView
        tools={{
          total_cost_usd: 20,
          sleep_wait_usd: 1,
          sleep_wait_share_pct: 5,
          error_usd: 0,
          error_share_pct: 0,
          ci_waste_usd: 0,
          ci_waste_share_pct: 0,
          ci_calls: 0,
          ci_plus_build_usd: 0,
          ci_plus_build_share_pct: 0,
          categories: [
            {
              category: "Drafting",
              rule_name: "user:Drafting",
              is_user_rule: true,
              is_waste: false,
              cost_usd: 12,
              share_pct: 60,
              calls: 4,
              error_rate_pct: 0,
              duration_hours: 0.2,
              output_mb: 0.1,
              image_mb: 0,
            },
          ],
          other_programs: [{ program: "pandoc", cost_usd: 8, share_pct: 40, calls: 3 }],
        }}
        bloat={{
          sessions_analyzed: 1,
          total_cost_usd: 20,
          direct_gen_usd: 10,
          baseline_ctx_usd: 5,
          attributed_tool_bloat_usd: 5,
          conservation_delta_usd: 0,
          by_category: [
            {
              category: "Drafting",
              rule_name: "user:Drafting",
              is_user_rule: true,
              is_waste: false,
              attributed_bloat_usd: 5,
              share_of_total_pct: 25,
              calls: 4,
              injected_mb: 0.1,
              avg_bloat_per_call_usd: 1.25,
            },
          ],
        }}
        audit={null}
      />,
    );
    expect(html).toContain("Drafting");
    expect(html).toContain("custom");
    expect(html).toContain("Unnamed shell programs");
    expect(html).toContain("pandoc");
    expect(html).not.toContain("CI waits");
  });

  it("renders session labels in SessionDetailPane header", () => {
    const html = renderToString(
      <SessionDetailPane
        detail={{
          session_key: "dev-a:claude:abc12345",
          title: "Sample session",
          labels: ["Manuscript"],
          message_costs: null,
          turns: [],
          tool_calls: [],
        }}
        sessionRow={null}
        orgLabels={new Map()}
        loading={false}
        expanded={false}
        onExpand={() => {}}
        onClose={() => {}}
      />,
    );
    expect(html).toContain("Manuscript");
  });
});
