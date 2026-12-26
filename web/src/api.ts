export interface SourceSummary {
  sessions: number;
  turns: number;
  tokens: number;
  cost_usd: number;
}

export interface HoursReport {
  gap_minutes: number;
  wall_clock_hours: number;
  session_hours: number;
  avg_concurrency: number;
  total_cost_usd: number;
  usd_per_wall_hour: number;
  usd_per_session_hour: number;
}

export interface TokenCounts {
  input: number;
  output: number;
  cache_read: number;
  cache_write_5m: number;
  cache_write_1h: number;
  reasoning: number;
}

export interface DailyRow {
  key: string;
  sessions: number;
  turns: number;
  total_tokens: number;
  cost_usd: number;
  sources: string[];
  tokens?: TokenCounts;
}

export interface SummaryResp {
  total_cost_usd: number;
  total_sessions: number;
  total_turns: number;
  total_tokens: number;
  by_source: Record<string, SourceSummary>;
  hours: HoursReport;
  daily: DailyRow[];
}

export interface AttributionRow {
  key: string;
  label: string;
  sessions: number;
  turns: number;
  tokens: number;
  cost_usd: number;
  share_pct: number;
}

export interface ProjectsResp {
  level: string;
  total_cost_usd: number;
  reconciliation_delta_usd: number;
  total_sessions: number;
  duplicate_sessions_dropped: number;
  rows: AttributionRow[];
  unmapped_paths: [string, number][];
}

export interface SessionRow {
  session_key: string;
  source: string;
  device_id: string;
  org: string;
  product: string;
  repo: string;
  cwd: string | null;
  started_at_ms: number;
  duration_active_ms: number;
  cost_usd: number;
}

export interface SessionsPageResp {
  total: number;
  offset: number;
  limit: number;
  has_more: boolean;
  rows: SessionRow[];
}

export interface SessionDetailResp {
  session_key: string;
  turns: {
    turn_id: string;
    model: string;
    timestamp_ms: number;
    cost_usd: number;
    tokens: {
      input: number;
      output: number;
      cache_read: number;
      cache_write_5m: number;
      cache_write_1h: number;
      reasoning: number;
    };
  }[];
  tool_calls: {
    call_id: string;
    turn_id: string;
    tool_name: string;
    category: string;
    output_bytes: number;
    image_bytes: number;
    duration_ms: number | null;
    is_error: boolean;
  }[];
}

export interface ToolsResp {
  total_cost_usd: number;
  ci_waste_usd: number;
  ci_waste_share_pct: number;
  ci_plus_build_usd: number;
  ci_plus_build_share_pct: number;
  categories: {
    category: string;
    cost_usd: number;
    share_pct: number;
    calls: number;
    error_rate_pct: number;
    duration_hours: number;
    output_mb: number;
    image_mb: number;
  }[];
}

export interface BloatResp {
  sessions_analyzed: number;
  total_cost_usd: number;
  direct_gen_usd: number;
  baseline_ctx_usd: number;
  attributed_tool_bloat_usd: number;
  conservation_delta_usd: number;
  by_category: {
    category: string;
    attributed_bloat_usd: number;
    share_of_total_pct: number;
    calls: number;
    injected_mb: number;
    avg_bloat_per_call_usd: number;
  }[];
}

export interface RoiResp {
  repos_scanned: number;
  projects_total: number;
  total_spend_usd: number;
  total_all_spend_usd: number;
  total_active_hours: number;
  total_commits: number;
  total_merged_prs: number;
  rows: {
    repo_label: string;
    is_git_repo: boolean;
    sessions: number;
    spend_usd: number;
    active_hours: number;
    commits: number;
    merged_prs: number;
    net_loc: number;
    cost_per_commit: number | null;
    cost_per_100_loc: number | null;
    cost_per_merged_pr: number | null;
    cost_per_hour: number | null;
  }[];
}

export interface AuditResp {
  findings: { severity: string; kind: string; summary: string; detail: string }[];
}

export interface DevicesResp {
  local_device: string;
  peers: {
    device_id: string;
    transport: string;
    endpoint: string;
    last_cursor: number;
    last_sync_ms: number;
    schema_version: number;
  }[];
}

export async function getJson<T>(path: string, signal?: AbortSignal): Promise<T> {
  const res = await fetch(path, signal ? { signal } : undefined);
  if (!res.ok) {
    throw new Error(`HTTP ${res.status}: ${await res.text()}`);
  }
  return res.json() as Promise<T>;
}

export function isAbortError(err: unknown): boolean {
  return (
    (err instanceof DOMException && err.name === "AbortError") ||
    (typeof err === "object" && err !== null && "name" in err && err.name === "AbortError")
  );
}

export const fmtUsd = (n: number) =>
  "$" + n.toLocaleString("en-US", { minimumFractionDigits: 2, maximumFractionDigits: 2 });

export const fmtNum = (n: number, decimals = 0) =>
  n.toLocaleString("en-US", {
    minimumFractionDigits: decimals,
    maximumFractionDigits: decimals,
  });

export const fmtBytes = (bytes: number) => {
  if (bytes >= 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  if (bytes >= 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${Math.round(bytes)} B`;
};

export const fmtMs = (ms: number | null) => {
  if (ms === null || ms === undefined) return "—";
  if (ms >= 60_000) return `${(ms / 60_000).toFixed(1)}m`;
  if (ms >= 1000) return `${(ms / 1000).toFixed(1)}s`;
  return `${Math.round(ms)}ms`;
};

export const fmtTok = (n: number) => {
  if (n >= 1e9) return `${(n / 1e9).toFixed(2)}B`;
  if (n >= 1e6) return `${(n / 1e6).toFixed(1)}M`;
  if (n >= 1e3) return `${(n / 1e3).toFixed(1)}K`;
  return String(Math.round(n));
};
