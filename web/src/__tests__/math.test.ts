import { describe, expect, it } from "vitest";
import { fmtLongDate, fmtShortDate, logTicks, niceUsdScale } from "../charts/math";

describe("fmtShortDate", () => {
  it("formats valid ISO dates as Mon D", () => {
    expect(fmtShortDate("2026-12-25")).toBe("Dec 25");
    expect(fmtShortDate("2026-01-04")).toBe("Jan 4");
  });

  it("returns input unchanged for malformed dates", () => {
    expect(fmtShortDate("invalid")).toBe("invalid");
    expect(fmtShortDate("2026-13-01")).toBe("2026-13-01");
    expect(fmtShortDate("2026-00-10")).toBe("2026-00-10");
  });
});

describe("fmtLongDate", () => {
  it("formats valid ISO dates as Mon D, YYYY", () => {
    expect(fmtLongDate("2026-12-25")).toBe("Dec 25, 2026");
    expect(fmtLongDate("2026-01-04")).toBe("Jan 4, 2026");
  });

  it("returns input unchanged for malformed dates", () => {
    expect(fmtLongDate("2026-05")).toBe("2026-05");
    expect(fmtLongDate("2026-13-01")).toBe("2026-13-01");
  });
});

describe("niceUsdScale", () => {
  it("provides a default scale for zero or negative maxima", () => {
    expect(niceUsdScale(0)).toEqual({ ceiling: 100, ticks: [100, 50, 0] });
    expect(niceUsdScale(-25)).toEqual({ ceiling: 100, ticks: [100, 50, 0] });
  });

  it("picks descending nice ticks ending in zero", () => {
    expect(niceUsdScale(120)).toEqual({ ceiling: 150, ticks: [150, 100, 50, 0] });
    expect(niceUsdScale(10)).toEqual({ ceiling: 10, ticks: [10, 5, 0] });
    const small = niceUsdScale(0.7);
    expect(small.ceiling).toBeGreaterThanOrEqual(0.7);
    expect(small.ticks[0]).toBe(small.ceiling);
    expect(small.ticks[small.ticks.length - 1]).toBe(0);
  });
});

describe("logTicks", () => {
  it("spans powers of ten covering min and max values", () => {
    expect(logTicks(1, 100)).toEqual({ minPow: 0, maxPow: 2, ticks: [1, 10, 100] });
    expect(logTicks(0.05, 50)).toEqual({
      minPow: -2,
      maxPow: 2,
      ticks: [0.01, 0.1, 1, 10, 100],
    });
  });

  it("clamps non-positive inputs and equal bounds to at least one decade", () => {
    expect(logTicks(0, 0)).toEqual({ minPow: -2, maxPow: -1, ticks: [0.01, 0.1] });
    expect(logTicks(5, 5)).toEqual({ minPow: 0, maxPow: 2, ticks: [1, 10, 100] });
  });
});
