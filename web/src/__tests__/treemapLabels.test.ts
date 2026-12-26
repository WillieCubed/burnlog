import { describe, expect, it } from "vitest";
import { fitBoxLabel, layoutLabeled } from "../charts/math";

describe("fitBoxLabel", () => {
  it("writes across a wide box with the longest second line that fits", () => {
    expect(fitBoxLabel("repo-a", ["$1,200 · 4.0%", "$1,200"], 200, 80)).toEqual({
      direction: "across",
      lines: ["repo-a"],
      sub: "$1,200 · 4.0%",
    });
    expect(fitBoxLabel("repo-a", ["$1,200 · 4.0%", "$1,200"], 70, 50)).toMatchObject({
      sub: "$1,200",
    });
  });

  it("turns the label down a tall, narrow box", () => {
    expect(fitBoxLabel("repo-long-name", [], 28, 200)).toEqual({
      direction: "down",
      text: "repo-long-name",
      sub: null,
    });
    expect(fitBoxLabel("16 more", [], 57, 91)).toMatchObject({ direction: "down" });
  });

  it("shortens a name by its measured width", () => {
    const wide = (text: string) => text.length * 12;
    expect(fitBoxLabel("unmapped", [], 90, 40, wide)).toBeNull();
    expect(fitBoxLabel("unmapped-folder", [], 120, 30, wide)).toMatchObject({
      lines: ["unmappe…"],
    });
  });

  it("wraps a long name without losing characters", () => {
    expect(fitBoxLabel("example-service", [], 80, 70)).toMatchObject({
      lines: ["example-", "service"],
    });
  });

  it("returns null when nothing readable fits", () => {
    expect(fitBoxLabel("repo-long-name", [], 14, 200)).toBeNull();
    expect(fitBoxLabel("repo-long-name", [], 40, 30)).toBeNull();
    expect(fitBoxLabel("repo-a", [], 200, 12)).toBeNull();
  });
});

describe("layoutLabeled", () => {
  const combine = (smallest: { name: string; value: number }[]) => ({
    name: `${smallest.length} more`,
    value: smallest.reduce((sum, i) => sum + i.value, 0),
  });
  const layout = (values: number[], minWidth: number, maxBoxes?: number) =>
    layoutLabeled(
      values.map((value, i) => ({ name: `repo-${i}`, value })),
      0,
      0,
      400,
      200,
      combine,
      (r) => r.w >= minWidth && r.h >= 20,
      maxBoxes,
    );

  it("keeps every box when all of them can be labeled", () => {
    expect(layout([5, 4, 3], 20).map((r) => r.item.name)).toEqual(["repo-0", "repo-1", "repo-2"]);
  });

  it("combines the smallest boxes and keeps the total", () => {
    const rects = layout([100, 60, 30, 2, 1, 1, 1], 20);
    expect(rects.some((r) => r.item.name.endsWith(" more"))).toBe(true);
    expect(rects.reduce((sum, r) => sum + r.item.value, 0)).toBe(195);
    expect(rects.reduce((sum, r) => sum + r.w * r.h, 0)).toBeCloseTo(400 * 200);
  });

  it("never replaces a single box with '1 more'", () => {
    expect(layout([1000, 1], 20).map((r) => r.item.name)).not.toContain("1 more");
  });

  it("stays within the box limit without dropping spend", () => {
    const rects = layout(Array(40).fill(1), 1, 24);
    expect(rects.length).toBeLessThanOrEqual(24);
    expect(rects.reduce((sum, r) => sum + r.item.value, 0)).toBe(40);
  });
});
