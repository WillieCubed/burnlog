import { useEffect, useMemo, useRef, useState } from "preact/hooks";
import {
  AuditResp,
  BloatResp,
  DevicesResp,
  ProjectsResp,
  RoiResp,
  SessionDetailResp,
  SessionRow,
  SummaryResp,
  ToolsResp,
  fmtNum,
  fmtTok,
  fmtUsd,
  getJson,
} from "./api";

type Tab = "overview" | "projects" | "sessions" | "bloat" | "roi";
type ThemePref = "auto" | "light" | "dark";
type DrawerMode = "timeline" | "peak" | "first";

const TAB_TITLES: Record<Tab, string> = {
  overview: "Overview",
  projects: "Projects",
  sessions: "Sessions",
  bloat: "Bloat & Tools",
  roi: "ROI & Devices",
};

const THEME_STORAGE_KEY = "burnlog-theme";

function readStoredTheme(): ThemePref {
  try {
    const val = localStorage.getItem(THEME_STORAGE_KEY);
    if (val === "light" || val === "dark" || val === "auto") return val;
  } catch {
    // Ignore storage access errors in restricted browser contexts.
  }
  return "auto";
}

function applyTheme(pref: ThemePref, animate: boolean) {
  const root = document.documentElement;
  const reduced = window.matchMedia?.("(prefers-reduced-motion: reduce)").matches ?? false;
  if (animate && !reduced) {
    root.setAttribute("data-theme-transition", "");
    window.setTimeout(() => root.removeAttribute("data-theme-transition"), 540);
  }
  if (pref === "auto") {
    root.removeAttribute("data-theme");
  } else {
    root.setAttribute("data-theme", pref);
  }
}

function nextTheme(current: ThemePref): ThemePref {
  if (current === "auto") return "light";
  if (current === "light") return "dark";
  return "auto";
}

function themeLabel(pref: ThemePref): string {
  if (pref === "light") return "Theme: Light";
  if (pref === "dark") return "Theme: Dark";
  return "Theme: Auto";
}

export function App() {
  const [tab, setTab] = useState<Tab>("overview");
  const [theme, setTheme] = useState<ThemePref>(() => readStoredTheme());
  const [source, setSource] = useState("");
  const [since, setSince] = useState("");
  const [level, setLevel] = useState<"org" | "product" | "repo">("org");
  const [search, setSearch] = useState("");
  const [refreshing, setRefreshing] = useState(false);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [copiedPath, setCopiedPath] = useState<string | null>(null);
  const reqIdRef = useRef(0);
  const hasMountedTheme = useRef(false);

  const [summary, setSummary] = useState<SummaryResp | null>(null);
  const [projects, setProjects] = useState<ProjectsResp | null>(null);
  const [sessions, setSessions] = useState<SessionRow[]>([]);
  const [detail, setDetail] = useState<SessionDetailResp | null>(null);
  const [tools, setTools] = useState<ToolsResp | null>(null);
  const [bloat, setBloat] = useState<BloatResp | null>(null);
  const [audit, setAudit] = useState<AuditResp | null>(null);
  const [roi, setRoi] = useState<RoiResp | null>(null);
  const [devices, setDevices] = useState<DevicesResp | null>(null);

  useEffect(() => {
    applyTheme(theme, hasMountedTheme.current);
    hasMountedTheme.current = true;
    try {
      localStorage.setItem(THEME_STORAGE_KEY, theme);
    } catch {
      // Ignore storage access errors in restricted browser contexts.
    }
  }, [theme]);

  const qs = useMemo(() => {
    const p = new URLSearchParams();
    if (source) p.set("source", source);
    if (since) p.set("since", since);
    const s = p.toString();
    return s ? `?${s}` : "";
  }, [source, since]);

  async function loadTab(active: Tab) {
    const reqId = ++reqIdRef.current;
    setLoading(true);
    setError(null);
    try {
      if (active === "overview") {
        const res = await getJson<SummaryResp>(`/api/v1/summary${qs}`);
        if (reqId === reqIdRef.current) setSummary(res);
      } else if (active === "projects") {
        const sep = qs ? "&" : "?";
        const res = await getJson<ProjectsResp>(`/api/v1/projects${qs}${sep}level=${level}`);
        if (reqId === reqIdRef.current) setProjects(res);
      } else if (active === "sessions") {
        const sep = qs ? "&" : "?";
        const res = await getJson<SessionRow[]>(`/api/v1/sessions${qs}${sep}limit=80`);
        if (reqId === reqIdRef.current) setSessions(res);
      } else if (active === "bloat") {
        const [t, b, a] = await Promise.all([
          getJson<ToolsResp>(`/api/v1/tools${qs}`),
          getJson<BloatResp>(`/api/v1/bloat${qs}`),
          getJson<AuditResp>("/api/v1/audit"),
        ]);
        if (reqId === reqIdRef.current) {
          setTools(t);
          setBloat(b);
          setAudit(a);
        }
      } else if (active === "roi") {
        const [r, d] = await Promise.all([
          getJson<RoiResp>(`/api/v1/roi${qs}`),
          getJson<DevicesResp>("/api/v1/devices"),
        ]);
        if (reqId === reqIdRef.current) {
          setRoi(r);
          setDevices(d);
        }
      }
    } catch (e) {
      if (reqId === reqIdRef.current) setError(e instanceof Error ? e.message : String(e));
    } finally {
      if (reqId === reqIdRef.current) setLoading(false);
    }
  }

  useEffect(() => {
    void loadTab(tab);
  }, [tab, qs, level]);

  async function handleRefresh() {
    setRefreshing(true);
    setError(null);
    try {
      const res = await fetch("/api/v1/refresh", { method: "POST" });
      if (!res.ok) throw new Error(`Refresh failed (${res.status})`);
      await loadTab(tab);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setRefreshing(false);
    }
  }

  async function openSession(key: string) {
    try {
      const d = await getJson<SessionDetailResp>(`/api/v1/sessions/${encodeURIComponent(key)}`);
      setDetail(d);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  }

  function copySnippet(path: string) {
    const snippet = `[[repos]]\norg = "your-org"\nproduct = "your-product"\nrepo = "your-repo"\npaths = ["${path}"]\n`;
    void navigator.clipboard?.writeText(snippet);
    setCopiedPath(path);
    setTimeout(() => setCopiedPath(null), 1800);
  }

  const filteredSessions = useMemo(() => {
    const needle = search.trim().toLowerCase();
    if (!needle) return sessions;
    return sessions.filter((s) =>
      `${s.org} ${s.product} ${s.repo} ${s.source} ${s.cwd ?? ""} ${s.session_key}`
        .toLowerCase()
        .includes(needle),
    );
  }, [sessions, search]);

  return (
    <>
      <header class="topbar">
        <div class="topbar-inner">
          <div class="brand">
            <h1>burnlog</h1>
          </div>
          <nav class="nav" aria-label="Primary">
            {(
              [
                ["overview", "Overview"],
                ["projects", "Projects"],
                ["sessions", "Sessions"],
                ["bloat", "Bloat & Tools"],
                ["roi", "ROI & Devices"],
              ] as [Tab, string][]
            ).map(([id, label]) => (
              <button key={id} class={tab === id ? "active" : ""} onClick={() => setTab(id)}>
                {label}
              </button>
            ))}
          </nav>
          <div class="actions">
            <button
              class="btn"
              type="button"
              aria-label={`Color theme: ${theme}. Click to cycle theme.`}
              onClick={() => setTheme((prev) => nextTheme(prev))}
            >
              {themeLabel(theme)}
            </button>
            <button
              class="btn"
              type="button"
              disabled={refreshing}
              onClick={handleRefresh}
            >
              {refreshing ? "Indexing…" : "Refresh index"}
            </button>
          </div>
        </div>
      </header>

      <main class="shell">
        <div class="view-head">
          <h2 class="view-title">{TAB_TITLES[tab]}</h2>
          <div class="filters">
          <select
            aria-label="Filter by agent"
            value={source}
            onChange={(e) => setSource((e.target as HTMLSelectElement).value)}
          >
            <option value="">All agents</option>
            <option value="claude">Claude</option>
            <option value="codex">Codex</option>
            <option value="antigravity">Antigravity</option>
            <option value="copilot">Copilot</option>
            <option value="gemini">Gemini</option>
            <option value="opencode">OpenCode</option>
            <option value="lmstudio">LM Studio</option>
          </select>
          <input
            type="date"
            aria-label="Since date"
            value={since}
            onChange={(e) => setSince((e.target as HTMLInputElement).value)}
          />
          {tab === "projects" && (
            <select
              aria-label="Attribution level"
              value={level}
              onChange={(e) =>
                setLevel((e.target as HTMLSelectElement).value as "org" | "product" | "repo")
              }
            >
              <option value="org">By org</option>
              <option value="product">By product</option>
              <option value="repo">By repo</option>
            </select>
          )}
          {tab === "sessions" && (
            <input
              type="search"
              aria-label="Filter sessions"
              placeholder="Filter sessions…"
              value={search}
              onInput={(e) => setSearch((e.target as HTMLInputElement).value)}
            />
          )}
          </div>
        </div>

        {error && (
          <div class="card card-error">
            <span class="badge critical">error</span> {error}
          </div>
        )}

        {loading && (
          <div class="card empty-state" style="padding:20px; margin-bottom:16px;">
            Loading {tab} data…
          </div>
        )}

        {tab === "overview" && summary && !loading && <OverviewView data={summary} />}
        {tab === "projects" && projects && !loading && (
          <ProjectsView data={projects} copiedPath={copiedPath} onCopy={copySnippet} />
        )}
        {tab === "sessions" && !loading && (
          <SessionsView rows={filteredSessions} onOpen={openSession} />
        )}
        {tab === "bloat" && tools && bloat && audit && !loading && (
          <BloatView tools={tools} bloat={bloat} audit={audit} />
        )}
        {tab === "roi" && roi && devices && !loading && <RoiView roi={roi} devices={devices} />}
      </main>

      {detail && <SessionDrawer detail={detail} onClose={() => setDetail(null)} />}
    </>
  );
}

function OverviewView({ data }: { data: SummaryResp }) {
  if (data.total_sessions === 0) {
    return (
      <div class="card empty-state">
        No indexed sessions match this filter. Click <strong>Refresh index</strong> to scan local
        agent logs.
      </div>
    );
  }
  const days = [...data.daily].slice(0, 30).reverse();
  const maxDay = Math.max(...days.map((d) => d.cost_usd), 1);
  const sources = Object.entries(data.by_source).sort((a, b) => b[1].cost_usd - a[1].cost_usd);
  const maxSrc = Math.max(...sources.map((s) => s[1].cost_usd), 1);

  return (
    <>
      <div class="grid-kpi">
        <div class="card">
          <div class="kpi-label">API-equivalent spend</div>
          <div class="kpi-value">{fmtUsd(data.total_cost_usd)}</div>
          <div class="kpi-sub">
            {fmtNum(data.total_sessions)} sessions · {fmtTok(data.total_tokens)} tokens
          </div>
        </div>
        <div class="card">
          <div class="kpi-label">Active wall-clock hours</div>
          <div class="kpi-value">{fmtNum(data.hours.wall_clock_hours, 1)}h</div>
          <div class="kpi-sub">{fmtNum(data.hours.session_hours, 1)} session-hours</div>
        </div>
        <div class="card">
          <div class="kpi-label">Avg concurrency</div>
          <div class="kpi-value">{fmtNum(data.hours.avg_concurrency, 2)}x</div>
          <div class="kpi-sub">15-minute idle bridge</div>
        </div>
        <div class="card">
          <div class="kpi-label">Spend per wall hour</div>
          <div class="kpi-value">{fmtUsd(data.hours.usd_per_wall_hour)}</div>
          <div class="kpi-sub">{fmtUsd(data.hours.usd_per_session_hour)} / session-hr</div>
        </div>
      </div>

      <div class="two-col">
        <div class="card">
          <h2 class="panel-title">Daily spend (last {days.length} active days)</h2>
          <div class="chart-bars">
            {days.map((d) => (
              <div
                class="bar-col"
                key={d.key}
                title={`${d.key}: ${fmtUsd(d.cost_usd)} (${fmtNum(d.sessions)} sessions)`}
              >
                <div class="bar-fill" style={`height: ${Math.max(2, (d.cost_usd / maxDay) * 100)}%`} />
              </div>
            ))}
          </div>
          <div class="chart-axis">
            <span>{days[0]?.key}</span>
            <span>{days[days.length - 1]?.key}</span>
          </div>
        </div>
        <div class="card">
          <h2 class="panel-title">By agent</h2>
          {sources.map(([name, s]) => (
            <div class="source-row" key={name}>
              <strong>{name}</strong>
              <div class="meter">
                <div class="meter-fill chart-1" style={`width: ${(s.cost_usd / maxSrc) * 100}%`} />
              </div>
              <span class="num">{fmtUsd(s.cost_usd)}</span>
            </div>
          ))}
        </div>
      </div>
    </>
  );
}

function ProjectsView({
  data,
  copiedPath,
  onCopy,
}: {
  data: ProjectsResp;
  copiedPath: string | null;
  onCopy: (p: string) => void;
}) {
  return (
    <div class="section-stack">
      <div class="card">
        <div class="panel-head">
          <h2 class="panel-title">Spend by {data.level}</h2>
          <span class="badge ok mono">delta={data.reconciliation_delta_usd.toFixed(4)}</span>
        </div>
        <div class="table-wrap">
          <table>
            <thead>
              <tr>
                <th>Name</th>
                <th>Share</th>
                <th class="num">Sessions</th>
                <th class="num">Tokens</th>
                <th class="num">Cost</th>
              </tr>
            </thead>
            <tbody>
              {data.rows.map((r) => (
                <tr key={r.key}>
                  <td>{r.label}</td>
                  <td style="min-width:140px;">
                    <div class="meter">
                      <div class="meter-fill chart-1" style={`width: ${Math.max(1, r.share_pct)}%`} />
                    </div>
                  </td>
                  <td class="num">{fmtNum(r.sessions)}</td>
                  <td class="num">{fmtTok(r.tokens)}</td>
                  <td class="num">
                    {fmtUsd(r.cost_usd)} ({r.share_pct.toFixed(1)}%)
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      </div>

      {data.unmapped_paths.length > 0 && (
        <div class="card">
          <h2 class="panel-title">Unmapped folders</h2>
          <p class="muted" style="font-size:14px; margin-top:0;">
            Copy a starter snippet into <span class="mono">projects.toml</span> to assign these
            folders.
          </p>
          <table>
            <tbody>
              {data.unmapped_paths.slice(0, 10).map(([p, usd]) => (
                <tr key={p}>
                  <td class="mono">{p}</td>
                  <td class="num">{fmtUsd(usd)}</td>
                  <td class="num">
                    <button
                      class={copiedPath === p ? "btn btn-copied" : "btn"}
                      type="button"
                      onClick={() => onCopy(p)}
                    >
                      {copiedPath === p ? "Copied" : "Copy TOML"}
                    </button>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
    </div>
  );
}

function SessionsView({ rows, onOpen }: { rows: SessionRow[]; onOpen: (k: string) => void }) {
  if (rows.length === 0) {
    return <div class="card empty-state">No sessions match this search.</div>;
  }
  return (
    <div class="card">
      <h2 class="panel-title">Top sessions (click a row to inspect turns and compactions)</h2>
      <div class="table-wrap">
        <table>
          <thead>
            <tr>
              <th>Project</th>
              <th>Agent</th>
              <th>Device</th>
              <th class="num">Active</th>
              <th class="num">Cost</th>
            </tr>
          </thead>
          <tbody>
            {rows.map((s) => (
              <tr
                class="clickable"
                key={s.session_key}
                tabIndex={0}
                onClick={() => onOpen(s.session_key)}
                onKeyDown={(e) => {
                  if (e.key === "Enter" || e.key === " ") {
                    e.preventDefault();
                    void onOpen(s.session_key);
                  }
                }}
              >
                <td>
                  <strong>
                    {s.org}/{s.product}
                  </strong>
                  <div class="mono muted">{s.cwd ?? s.session_key}</div>
                </td>
                <td>
                  <span class="badge">{s.source}</span>
                </td>
                <td class="muted">{s.device_id}</td>
                <td class="num">{fmtNum(s.duration_active_ms / 3_600_000, 1)}h</td>
                <td class="num">{fmtUsd(s.cost_usd)}</td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
    </div>
  );
}

function BloatView({
  tools,
  bloat,
  audit,
}: {
  tools: ToolsResp;
  bloat: BloatResp;
  audit: AuditResp;
}) {
  const denom = Math.max(bloat.total_cost_usd, 1e-9);
  const gPct = (bloat.direct_gen_usd / denom) * 100;
  const bPct = (bloat.baseline_ctx_usd / denom) * 100;
  const tPct = (bloat.attributed_tool_bloat_usd / denom) * 100;

  return (
    <div class="section-stack">
      <div class="card">
        <div class="panel-head">
          <h2 class="panel-title">Causal context cost decomposition</h2>
          <span class="badge ok mono">delta={bloat.conservation_delta_usd.toFixed(4)}</span>
        </div>
        <div class="stack-bar">
          <div
            style={`width:${gPct}%; background:var(--wc-chart-1);`}
            title={`Generation: ${fmtUsd(bloat.direct_gen_usd)}`}
          />
          <div
            style={`width:${bPct}%; background:var(--wc-chart-3);`}
            title={`Baseline context: ${fmtUsd(bloat.baseline_ctx_usd)}`}
          />
          <div
            style={`width:${tPct}%; background:var(--wc-chart-2);`}
            title={`Tool bloat: ${fmtUsd(bloat.attributed_tool_bloat_usd)}`}
          />
        </div>
        <div class="legend">
          <span class="legend-item">
            <span class="swatch" style="background:var(--wc-chart-1);" />
            Generation: <strong>{fmtUsd(bloat.direct_gen_usd)}</strong> ({gPct.toFixed(1)}%)
          </span>
          <span class="legend-item">
            <span class="swatch" style="background:var(--wc-chart-3);" />
            Baseline ctx: <strong>{fmtUsd(bloat.baseline_ctx_usd)}</strong> ({bPct.toFixed(1)}%)
          </span>
          <span class="legend-item">
            <span class="swatch" style="background:var(--wc-chart-2);" />
            Tool bloat: <strong>{fmtUsd(bloat.attributed_tool_bloat_usd)}</strong> ({tPct.toFixed(1)}%)
          </span>
        </div>
        <div class="muted" style="font-size:13px; margin-top:12px;">
          Pure CI polling / log reading / sleep waits (direct turn share):{" "}
          <strong>{fmtUsd(tools.ci_waste_usd)}</strong> ({tools.ci_waste_share_pct.toFixed(1)}% of
          scanned spend)
        </div>
      </div>

      <div class="two-col">
        <div class="card">
          <h2 class="panel-title">Causal bloat by tool category</h2>
          <div class="table-wrap">
            <table>
              <thead>
                <tr>
                  <th>Category</th>
                  <th class="num">Calls</th>
                  <th class="num">MB</th>
                  <th class="num">Bloat USD</th>
                </tr>
              </thead>
              <tbody>
                {bloat.by_category.map((c) => (
                  <tr key={c.category}>
                    <td class="mono">{c.category}</td>
                    <td class="num">{fmtNum(c.calls)}</td>
                    <td class="num">{fmtNum(c.injected_mb, 1)}</td>
                    <td class="num">{fmtUsd(c.attributed_bloat_usd)}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        </div>
        <div class="card">
          <h2 class="panel-title">Audit findings</h2>
          {audit.findings.length === 0 ? (
            <div class="empty-state">No waste or retention issues flagged.</div>
          ) : (
            audit.findings.map((f) => {
              const cls =
                f.severity === "critical"
                  ? "critical"
                  : f.severity === "warning"
                    ? "warning"
                    : "info";
              return (
                <div class="audit-item" key={f.kind}>
                  <span class={`badge ${cls}`}>{f.severity}</span> <strong>{f.summary}</strong>
                  <div class="muted" style="font-size:13px; margin-top:4px;">
                    {f.detail}
                  </div>
                </div>
              );
            })
          )}
        </div>
      </div>
    </div>
  );
}

function RoiView({ roi, devices }: { roi: RoiResp; devices: DevicesResp }) {
  return (
    <div class="section-stack">
      <div class="card">
        <h2 class="panel-title">
          Outcome ROI ({fmtNum(roi.repos_scanned)} local repos · {fmtNum(roi.total_commits)} commits)
        </h2>
        {roi.rows.length === 0 ? (
          <div class="empty-state">No local git repositories matched indexed session paths.</div>
        ) : (
          <div class="table-wrap">
            <table>
              <thead>
                <tr>
                  <th>Repo</th>
                  <th class="num">Spend</th>
                  <th class="num">Commits</th>
                  <th class="num">$/Commit</th>
                  <th class="num">$/100 LOC</th>
                </tr>
              </thead>
              <tbody>
                {roi.rows.slice(0, 30).map((r) => (
                  <tr key={r.repo_label}>
                    <td class="mono">{r.repo_label}</td>
                    <td class="num">{fmtUsd(r.spend_usd)}</td>
                    <td class="num">{fmtNum(r.commits)}</td>
                    <td class="num">{r.cost_per_commit !== null ? fmtUsd(r.cost_per_commit) : "—"}</td>
                    <td class="num">
                      {r.cost_per_100_loc !== null ? fmtUsd(r.cost_per_100_loc) : "—"}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </div>

      <div class="card">
        <h2 class="panel-title">Devices &amp; sync peers</h2>
        <p class="muted" style="font-size:14px; margin-top:0;">
          Local device: <strong class="mono">{devices.local_device}</strong>
        </p>
        {devices.peers.length === 0 ? (
          <div class="empty-state" style="padding:20px;">
            No remote sync peers yet. Run{" "}
            <span class="mono">burnlog sync pull --peer &lt;host&gt;</span> or sync via folder/S3.
          </div>
        ) : (
          <table>
            <thead>
              <tr>
                <th>Device</th>
                <th>Transport</th>
                <th>Endpoint</th>
                <th class="num">Last sync</th>
              </tr>
            </thead>
            <tbody>
              {devices.peers.map((p) => (
                <tr key={`${p.device_id}-${p.transport}`}>
                  <td class="mono">{p.device_id}</td>
                  <td>
                    <span class="badge">{p.transport}</span>
                  </td>
                  <td class="mono muted">{p.endpoint}</td>
                  <td class="num">
                    {p.last_sync_ms > 0 ? new Date(p.last_sync_ms).toLocaleString() : "—"}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        )}
      </div>
    </div>
  );
}

interface TurnEntry {
  idx: number;
  turn: SessionDetailResp["turns"][number];
  ctx: number;
  compacted: boolean;
}

function SessionDrawer({ detail, onClose }: { detail: SessionDetailResp; onClose: () => void }) {
  const [mode, setMode] = useState<DrawerMode>("timeline");

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);

  const analysis = useMemo(() => {
    const entries: TurnEntry[] = [];
    let prevCtx = 0;
    let peakCtx = 0;
    let peakIdx = 0;
    let compactions = 0;
    for (let i = 0; i < detail.turns.length; i++) {
      const turn = detail.turns[i];
      const ctx =
        turn.tokens.input +
        turn.tokens.cache_read +
        turn.tokens.cache_write_5m +
        turn.tokens.cache_write_1h;
      const compacted = prevCtx > 0 && ctx < prevCtx * 0.6;
      if (compacted) compactions++;
      if (ctx > peakCtx) {
        peakCtx = ctx;
        peakIdx = i;
      }
      entries.push({ idx: i, turn, ctx, compacted });
      prevCtx = ctx;
    }
    return { entries, peakCtx, peakIdx, compactions };
  }, [detail.turns]);

  const displayed = useMemo(() => {
    const { entries, peakIdx } = analysis;
    if (mode === "first") {
      return entries.slice(0, 100);
    }
    if (mode === "peak") {
      return [...entries].sort((a, b) => b.ctx - a.ctx).slice(0, 100);
    }
    if (entries.length <= 120) {
      return entries;
    }
    const chosen = new Set<number>();
    const samples = 100;
    for (let i = 0; i < samples; i++) {
      chosen.add(Math.round((i * (entries.length - 1)) / (samples - 1)));
    }
    chosen.add(peakIdx);
    const compactionIndices = entries.filter((e) => e.compacted).map((e) => e.idx);
    const maxExtra = 120 - chosen.size;
    if (compactionIndices.length <= maxExtra) {
      for (const idx of compactionIndices) chosen.add(idx);
    } else if (maxExtra > 0) {
      for (let i = 0; i < maxExtra; i++) {
        const pick = Math.round((i * (compactionIndices.length - 1)) / Math.max(maxExtra - 1, 1));
        chosen.add(compactionIndices[pick]);
      }
    }
    return Array.from(chosen)
      .sort((a, b) => a - b)
      .slice(0, 120)
      .map((idx) => entries[idx]);
  }, [analysis, mode]);

  const visibleMaxCtx = useMemo(
    () => Math.max(...displayed.map((d) => d.ctx), 1),
    [displayed],
  );

  return (
    <div class="drawer-backdrop" onClick={onClose}>
      <div
        class="drawer"
        role="dialog"
        aria-modal="true"
        aria-label="Session waterfall"
        onClick={(e) => e.stopPropagation()}
      >
        <div class="panel-head">
          <div style="min-width:0;">
            <h2 class="panel-title">Session waterfall</h2>
            <div class="mono muted" style="word-break:break-all;">
              {detail.session_key}
            </div>
          </div>
          <button class="btn" type="button" onClick={onClose}>
            Close
          </button>
        </div>

        <div class="drawer-stats">
          <div class="drawer-stat">
            <div class="drawer-stat-label">Turns</div>
            <div class="drawer-stat-value">{fmtNum(detail.turns.length)}</div>
          </div>
          <div class="drawer-stat">
            <div class="drawer-stat-label">Peak context</div>
            <div class="drawer-stat-value">{fmtTok(analysis.peakCtx)}</div>
          </div>
          <div class="drawer-stat">
            <div class="drawer-stat-label">Compactions</div>
            <div class="drawer-stat-value">{fmtNum(analysis.compactions)}</div>
          </div>
          <div class="drawer-stat">
            <div class="drawer-stat-label">Tool calls</div>
            <div class="drawer-stat-value">{fmtNum(detail.tool_calls.length)}</div>
          </div>
        </div>

        <div class="panel-head">
          <div class="segmented" role="tablist" aria-label="Turn display mode">
            {(
              [
                ["timeline", "Timeline"],
                ["peak", "Peak turns"],
                ["first", "First 100"],
              ] as [DrawerMode, string][]
            ).map(([id, label]) => (
              <button
                key={id}
                type="button"
                role="tab"
                aria-selected={mode === id}
                class={mode === id ? "active" : ""}
                onClick={() => setMode(id)}
              >
                {label}
              </button>
            ))}
          </div>
          <span class="mono muted" style="font-size:11px;">
            Showing {fmtNum(displayed.length)} of {fmtNum(detail.turns.length)} turns
          </span>
        </div>

        <div class="table-wrap">
          <table>
            <thead>
              <tr>
                <th class="num">#</th>
                <th>Model</th>
                <th>Context window</th>
                <th class="num">Cost</th>
              </tr>
            </thead>
            <tbody>
              {displayed.map(({ idx, turn, ctx, compacted }) => (
                <tr key={`${turn.turn_id}-${idx}`} class={compacted ? "row-compact" : ""}>
                  <td class="num muted">{fmtNum(idx + 1)}</td>
                  <td class="mono">
                    {turn.model} {compacted && <span class="badge warning">compact</span>}
                  </td>
                  <td>
                    <div class="ctx-cell">
                      <div class="meter">
                        <div
                          class={`meter-fill ${compacted ? "chart-2" : "chart-6"}`}
                          style={`width:${ctx > 0 ? Math.max(3, (ctx / visibleMaxCtx) * 100) : 0}%`}
                        />
                      </div>
                      <span class="ctx-tok">{fmtTok(ctx)}</span>
                    </div>
                  </td>
                  <td class="num">{fmtUsd(turn.cost_usd)}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      </div>
    </div>
  );
}
