import renderToString from "preact-render-to-string";
import { describe, expect, it } from "vitest";
import { MessageCosts } from "../api";
import { MessageCostsCard } from "../views/MessageCostsCard";

function costs(spends: number[], beforeFirst = 0): MessageCosts {
  return {
    messages: spends.map((cost_usd, i) => ({
      text: `message ${i}`,
      timestamp_ms: i,
      last_turn_ms: i,
      turns: 1,
      cost_usd,
    })),
    turns_before_first: beforeFirst > 0 ? 1 : 0,
    cost_before_first_usd: beforeFirst,
  };
}

describe("MessageCostsCard", () => {
  it("lists the most expensive message first", () => {
    const html = renderToString(<MessageCostsCard costs={costs([1, 9, 4])} />);
    const at = [1, 2, 0].map((i) => html.indexOf(`message ${i}`));
    expect(at).toEqual([...at].sort((a, b) => a - b));
    expect(at[0]).toBeGreaterThan(-1);
    expect(html).not.toContain("Show all");
  });

  it("folds long sessions and reports spend that no message explains", () => {
    const html = renderToString(<MessageCostsCard costs={costs(Array(12).fill(1), 2.5)} />);
    expect(html.match(/class="message-text"/g)).toHaveLength(8);
    expect(html).toContain("Show all 12");
    expect(html).toMatch(/Before the first message.*\$2\.50/);
  });
});
