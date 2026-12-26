import { options } from "preact";
import renderToString from "preact-render-to-string";
import { describe, expect, it } from "vitest";
import { RoiMetric, RoiScatterChart, ScatterRow } from "../charts/RoiScatterChart";

const SAMPLE_ROWS: ScatterRow[] = [
  {
    repo_label: "acme/alpha",
    is_git_repo: true,
    spend_usd: 25.5,
    active_hours: 3.2,
    commits: 10,
    merged_prs: 2,
    deliverables: 12,
    cost_per_commit: 2.55,
    cost_per_merged_pr: 12.75,
    cost_per_hour: 7.97,
    cost_per_deliverable: 2.125,
    net_loc: 420,
  },
  {
    repo_label: "acme/beta",
    is_git_repo: true,
    spend_usd: 14.0,
    active_hours: 1.5,
    commits: 5,
    merged_prs: 1,
    deliverables: 6,
    cost_per_commit: 2.8,
    cost_per_merged_pr: 14.0,
    cost_per_hour: 9.33,
    cost_per_deliverable: 2.33,
    net_loc: 180,
  },
];

function renderWithHookTrace(rows: ScatterRow[], metric: RoiMetric) {
  const internalOptions = options as typeof options & {
    __h?: (
      component: { __v?: { type?: unknown } } | null,
      index: number,
      type: number,
    ) => void;
  };
  const prevHook = internalOptions.__h;
  const hookTypes: number[] = [];
  internalOptions.__h = (component, _index, type) => {
    if (component?.__v?.type === RoiScatterChart) {
      hookTypes.push(type);
    }
  };
  try {
    const html = renderToString(
      <RoiScatterChart
        rows={rows}
        metric={metric}
        medianRate={metric === "outcomes" ? 2.2 : 2.6}
        note="Unit test note"
        hoveredRepo={null}
        onHover={() => {}}
        onSelect={() => {}}
      />,
    );
    return { html, hookTypes };
  } finally {
    internalOptions.__h = prevHook;
  }
}

describe("RoiScatterChart hook stability", () => {
  it("calls the same hook sequence when transitioning from empty to populated rows (commits)", () => {
    const empty = renderWithHookTrace([], "commits");
    const populated = renderWithHookTrace(SAMPLE_ROWS, "commits");

    expect(empty.html).toBe("");
    expect(populated.html).toContain("<svg");
    expect(populated.html).toContain("Spend vs. commits");
    expect(empty.hookTypes.length).toBeGreaterThan(0);
    expect(empty.hookTypes).toEqual(populated.hookTypes);
  });

  it("calls the same hook sequence when transitioning from empty to populated rows (outcomes)", () => {
    const empty = renderWithHookTrace([], "outcomes");
    const populated = renderWithHookTrace(SAMPLE_ROWS, "outcomes");

    expect(empty.html).toBe("");
    expect(populated.html).toContain("<svg");
    expect(populated.html).toContain("Spend vs. deliverables");
    expect(empty.hookTypes.length).toBeGreaterThan(0);
    expect(empty.hookTypes).toEqual(populated.hookTypes);
  });

  it("calls the same hook sequence across metrics even when rows lack positive x values", () => {
    const zeroXRows = SAMPLE_ROWS.map((r) => ({ ...r, deliverables: 0, merged_prs: 0 }));
    const emptyOutcomes = renderWithHookTrace(zeroXRows, "outcomes");
    const populatedOutcomes = renderWithHookTrace(SAMPLE_ROWS, "outcomes");

    expect(emptyOutcomes.html).toBe("");
    expect(populatedOutcomes.html).toContain("<svg");
    expect(emptyOutcomes.hookTypes).toEqual(populatedOutcomes.hookTypes);
  });
});
