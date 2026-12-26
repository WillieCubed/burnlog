import { describe, expect, it } from "vitest";
import { efficiencyPct, medianOf } from "../views/RoiView";

describe("efficiencyPct", () => {
  it("returns 0 for null, negative, or non-finite costs", () => {
    expect(efficiencyPct(null, 10)).toBe(0);
    expect(efficiencyPct(-1, 10)).toBe(0);
    expect(efficiencyPct(Number.NaN, 10)).toBe(0);
    expect(efficiencyPct(Number.POSITIVE_INFINITY, 10)).toBe(0);
  });

  it("returns 100 for zero cost", () => {
    expect(efficiencyPct(0, 10)).toBe(100);
    expect(efficiencyPct(0, null)).toBe(100);
  });

  it("returns 50 when median is missing or equals cost", () => {
    expect(efficiencyPct(12, null)).toBe(50);
    expect(efficiencyPct(12, 0)).toBe(50);
    expect(efficiencyPct(12, -5)).toBe(50);
    expect(efficiencyPct(12, Number.NaN)).toBe(50);
    expect(efficiencyPct(12, 12)).toBeCloseTo(50);
  });

  it("scales smoothly around the median benchmark", () => {
    expect(efficiencyPct(5, 10)).toBeCloseTo((10 / 15) * 100);
    expect(efficiencyPct(20, 10)).toBeCloseTo((10 / 30) * 100);
    expect(efficiencyPct(2, 10)).toBeGreaterThan(efficiencyPct(10, 10));
    expect(efficiencyPct(20, 10)).toBeLessThan(efficiencyPct(10, 10));
  });
});

describe("medianOf", () => {
  it("returns null when no positive finite values exist", () => {
    expect(medianOf([])).toBeNull();
    expect(medianOf([0, -3, Number.NaN, Number.POSITIVE_INFINITY])).toBeNull();
  });

  it("computes median for odd and even counts", () => {
    expect(medianOf([10])).toBe(10);
    expect(medianOf([30, 10, 20])).toBe(20);
    expect(medianOf([40, 10, 30, 20])).toBe(25);
  });

  it("ignores non-positive and non-finite entries", () => {
    expect(medianOf([0, -1, Number.NaN, 10, 30])).toBe(20);
    expect(medianOf([0, Number.POSITIVE_INFINITY, 5, 15, 25])).toBe(15);
  });
});
