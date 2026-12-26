import { render } from "preact-render-to-string";
import { describe, expect, it } from "vitest";
import type { InsightsResp } from "../api";
import { ModelBreakdown } from "../charts/ModelBreakdown";

function insightsWith(count: number): InsightsResp {
  const rows = Array.from({ length: count }, (_, i) => ({
    model: `model-${i + 1}`,
    cost_usd: 100 - i,
    share_pct: 100 / count,
    turns: 10,
    tokens: 2_000_000,
    is_local: false,
  }));
  return {
    models: { rows, local_offload_share_pct: 0, local_turns: 0, total_turns: count * 10 },
  } as unknown as InsightsResp;
}

describe("ModelBreakdown", () => {
  it("shows spend, tokens, and turns for each model", () => {
    const html = render(<ModelBreakdown insights={insightsWith(2)} />);
    expect(html).toContain("$100.00");
    expect(html).toContain("2.0M");
    expect(html).not.toContain("Show all");
  });

  it("lists nine models in full instead of combining one", () => {
    const html = render(<ModelBreakdown insights={insightsWith(9)} />);
    expect(html).toContain("model-9");
    expect(html).not.toContain("Other");
  });

  it("combines the rest and offers the full list", () => {
    const html = render(<ModelBreakdown insights={insightsWith(12)} />);
    expect(html).toContain("4 models");
    expect(html).not.toContain("model-9");
    expect(html).toContain("Show all 12");
  });
});
