import { describe, expect, it } from "vitest";
import {
  formatAgent,
  formatCategory,
  formatSlugName,
  shortSessionId,
  splitScopedLabel,
} from "../ui";

describe("formatAgent", () => {
  it("maps known agent identifiers case-insensitively", () => {
    expect(formatAgent("claude")).toBe("Claude");
    expect(formatAgent(" CODEX ")).toBe("Codex");
    expect(formatAgent("lmstudio")).toBe("LM Studio");
    expect(formatAgent("opencode")).toBe("OpenCode");
  });

  it("capitalizes unknown agent names and preserves empty strings", () => {
    expect(formatAgent("custom")).toBe("Custom");
    expect(formatAgent("")).toBe("");
  });
});

describe("formatCategory", () => {
  it("maps known tool categories", () => {
    expect(formatCategory("file_read_search")).toBe("File reads & search");
    expect(formatCategory("ci_polling")).toBe("CI polling");
    expect(formatCategory("mcp_tools")).toBe("MCP tools");
    expect(formatCategory("web_research")).toBe("Web research");
    expect(formatCategory("mcp:docs")).toBe("MCP: docs");
  });

  it("humanizes unknown snake_case categories", () => {
    expect(formatCategory("my_custom_cat")).toBe("My custom cat");
    expect(formatCategory("")).toBe("");
  });
});

describe("formatSlugName", () => {
  it("capitalizes reserved unmapped and unattributed slugs", () => {
    expect(formatSlugName("unmapped")).toBe("Unmapped");
    expect(formatSlugName("UNATTRIBUTED")).toBe("Unattributed");
    expect(formatSlugName("burnlog")).toBe("burnlog");
  });
});

describe("splitScopedLabel", () => {
  const orgLabels = new Map([["acme", "Acme Corp"]]);

  it("handles empty and unmapped labels", () => {
    expect(splitScopedLabel("")).toEqual({ primary: "", secondary: null });
    expect(splitScopedLabel("unmapped/unmapped")).toEqual({
      primary: "Unmapped",
      secondary: null,
    });
  });

  it("splits org, product, and repo segments using orgLabels", () => {
    expect(splitScopedLabel("acme", orgLabels)).toEqual({
      primary: "Acme Corp",
      secondary: null,
    });
    expect(splitScopedLabel("acme/burnlog", orgLabels)).toEqual({
      primary: "burnlog",
      secondary: "Acme Corp",
    });
    expect(splitScopedLabel("acme/suite/burnlog", orgLabels)).toEqual({
      primary: "burnlog",
      secondary: "Acme Corp › suite",
    });
  });

  it("deduplicates middle segment when it matches the leaf label", () => {
    expect(splitScopedLabel("acme/burnlog/burnlog")).toEqual({
      primary: "burnlog",
      secondary: "acme",
    });
  });
});

describe("shortSessionId", () => {
  it("returns up to 8 characters after the last colon", () => {
    expect(shortSessionId("claude:1234567890abcdef")).toBe("12345678");
    expect(shortSessionId("codex:abc")).toBe("abc");
    expect(shortSessionId("raw-session-identifier")).toBe("raw-sess");
  });
});
