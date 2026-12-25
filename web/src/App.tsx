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
  fmtTok,
  fmtUsd,
  getJson,
} from "./api";

type Tab = "overview" | "projects" | "sessions" | "bloat" | "roi";

export function App() {
  const [tab, setTab] = useState<Tab>("overview");
  const [source, setSource] = useState("");
  const [since, setSince] = useState("");
  const [level, setLevel] = useState<"org" | "product" | "repo">("org");
  const [search, setSearch] = useState("");
  const [refreshing, setRefreshing] = useState(false);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [copiedPath, setCopiedPath] = useState<string | null>(null);
  const reqIdRef = useRef(0);

  const [summary, setSummary] = useState<SummaryResp | null>(null);
  const [projects, setProjects] = useState<ProjectsResp | null>(null);
  const [sessions, setSessions] = useState<SessionRow[]>([]);
  const [detail, setDetail] = useState<SessionDetailResp | null>(null);
  const [tools, setTools] = useState<ToolsResp | null>(null);
  const [bloat, setBloat] = useState<BloatResp | null>(null);
  const [audit, setAudit] = useState<AuditResp | null>(null);
  const [roi, setRoi] = useState<RoiResp | null>(null);
  const [devices, setDevices] = useState<DevicesResp | null>(null);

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
    <div class="shell">
      <header class="topbar">
        <div class="brand">
          <div class="brand-mark">b</div>
          <h1>burnlog</h1>
          <span>local spend &amp; bloat profiler</span>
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
          <button class="btn" disabled={refreshing} onClick={handleRefresh}>
            {refreshing ? "Indexing…" : "Refresh index"}
          </button>
        </div>
      </header>

      <div class="filters">
        <select value={source} onChange={(e) => setSource((e.target as HTMLSelectElement).value)}>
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
            placeholder="Filter sessions…"
            value={search}
            onInput={(e) => setSearch((e.target as HTMLInputElement).value)}
          />
        )}
      </div>

      {error && (
        <div class="card" style="margin-bottom: 16px; border-color: #d95d39;">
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
      {tab === "sessions" && !loading && <SessionsView rows={filteredSessions} onOpen={openSession} />}
      {tab === "bloat" && tools && bloat && audit && !loading && (
        <BloatView tools={tools} bloat={bloat} audit={audit} />
      )}
      {tab === "roi" && roi && devices && !loading && <RoiView roi={roi} devices={devices} />}

      {detail && <SessionDrawer detail={detail} onClose={() => setDetail(null)} />}
    </div>
  );
}

function OverviewView({ data }: { data: SummaryResp }) {
  if (data.total_sessions === 0) {
    return (
      <div class="card empty-state">
        No indexed sessions match this filter. Click <strong>Refresh index</strong> to scan local agent logs.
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
            {data.total_sessions.toLocaleString()} sessions · {fmtTok(data.total_tokens)} tokens
          </div>
        </div>
        <div class="card">
          <div class="kpi-label">Active wall-clock hours</div>
          <div class="kpi-value">{data.hours.wall_clock_hours.toFixed(1)}h</div>
          <div class="kpi-sub">{data.hours.session_hours.toFixed(1)} session-hours</div>
        </div>
        <div class="card">
          <div class="kpi-label">Avg concurrency</div>
          <div class="kpi-value">{data.hours.avg_concurrency.toFixed(2)}x</div>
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
              <div class="bar-col" key={d.key} title={`${d.key}: ${fmtUsd(d.cost_usd)} (${d.sessions} sessions)`}>
                <div class="bar-fill" style={`height: ${Math.max(2, (d.cost_usd / maxDay) * 100)}%`} />
              </div>
            ))}
          </div>
          <div style="display:flex; justify-content:space-between; font-size:11px; color:var(--muted); margin-top:6px;">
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
                <div class="meter-fill sage" style={`width: ${(s.cost_usd / maxSrc) * 100}%`} />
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
    <div style="display:grid; gap:16px;">
      <div class="card">
        <div style="display:flex; justify-content:space-between; align-items:center; margin-bottom:10px;">
          <h2 class="panel-title" style="margin:0;">Spend by {data.level}</h2>
          <span class="badge ok">delta={data.reconciliation_delta_usd.toFixed(4)}</span>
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
                      <div class="meter-fill" style={`width: ${Math.max(1, r.share_pct)}%`} />
                    </div>
                  </td>
                  <td class="num">{r.sessions}</td>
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
          <p class="muted" style="font-size:13px; margin-top:0;">
            Copy a starter snippet into <span class="mono">projects.toml</span> to assign these folders.
          </p>
          <table>
            <tbody>
              {data.unmapped_paths.slice(0, 10).map(([p, usd]) => (
                <tr key={p}>
                  <td class="mono">{p}</td>
                  <td class="num">{fmtUsd(usd)}</td>
                  <td class="num">
                    <button class="btn" onClick={() => onCopy(p)}>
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
              <tr class="clickable" key={s.session_key} onClick={() => onOpen(s.session_key)}>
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
                <td class="num">{(s.duration_active_ms / 3_600_000).toFixed(1)}h</td>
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
    <div style="display:grid; gap:16px;">
      <div class="card">
        <div style="display:flex; justify-content:space-between; align-items:center;">
          <h2 class="panel-title" style="margin:0;">Causal context cost decomposition</h2>
          <span class="badge ok">delta={bloat.conservation_delta_usd.toFixed(4)}</span>
        </div>
        <div class="stack-bar">
          <div style={`width:${gPct}%; background:var(--sage);`} title={`Generation: ${fmtUsd(bloat.direct_gen_usd)}`} />
          <div style={`width:${bPct}%; background:var(--slate);`} title={`Baseline context: ${fmtUsd(bloat.baseline_ctx_usd)}`} />
          <div style={`width:${tPct}%; background:var(--accent);`} title={`Tool bloat: ${fmtUsd(bloat.attributed_tool_bloat_usd)}`} />
        </div>
        <div style="display:flex; flex-wrap:wrap; gap:18px; font-size:13px; align-items:center;">
          <span><span style="display:inline-block;width:9px;height:9px;border-radius:3px;background:var(--sage);margin-right:6px;" />Generation: <strong>{fmtUsd(bloat.direct_gen_usd)}</strong> ({gPct.toFixed(1)}%)</span>
          <span><span style="display:inline-block;width:9px;height:9px;border-radius:3px;background:var(--slate);margin-right:6px;" />Baseline ctx: <strong>{fmtUsd(bloat.baseline_ctx_usd)}</strong> ({bPct.toFixed(1)}%)</span>
          <span><span style="display:inline-block;width:9px;height:9px;border-radius:3px;background:var(--accent);margin-right:6px;" />Tool bloat: <strong>{fmtUsd(bloat.attributed_tool_bloat_usd)}</strong> ({tPct.toFixed(1)}%)</span>
        </div>
        <div class="muted" style="font-size:12px; margin-top:8px;">
          Pure CI polling / log reading / sleep waits (direct turn share): <strong>{fmtUsd(tools.ci_waste_usd)}</strong> ({tools.ci_waste_share_pct.toFixed(1)}% of scanned spend)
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
                    <td>{c.category}</td>
                    <td class="num">{c.calls.toLocaleString()}</td>
                    <td class="num">{c.injected_mb.toFixed(1)}</td>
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
            audit.findings.map((f) => (
              <div class="audit-item" key={f.kind}>
                <span class={`badge ${f.severity === "critical" ? "critical" : f.severity === "warning" ? "warning" : ""}`}>
                  {f.severity}
                </span>{" "}
                <strong>{f.summary}</strong>
                <div class="muted" style="font-size:12px; margin-top:4px;">{f.detail}</div>
              </div>
            ))
          )}
        </div>
      </div>
    </div>
  );
}

function RoiView({ roi, devices }: { roi: RoiResp; devices: DevicesResp }) {
  return (
    <div style="display:grid; gap:16px;">
      <div class="card">
        <h2 class="panel-title">Outcome ROI ({roi.repos_scanned} local repos · {roi.total_commits} commits)</h2>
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
                {roi.rows.slice(0, 30).map((r, i) => (
                  <tr key={`${r.repo_label}-${i}`}>
                    <td class="mono">{r.repo_label}</td>
                    <td class="num">{fmtUsd(r.spend_usd)}</td>
                    <td class="num">{r.commits}</td>
                    <td class="num">{r.cost_per_commit !== null ? fmtUsd(r.cost_per_commit) : "—"}</td>
                    <td class="num">{r.cost_per_100_loc !== null ? fmtUsd(r.cost_per_100_loc) : "—"}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </div>

      <div class="card">
        <h2 class="panel-title">Devices &amp; sync peers</h2>
        <p class="muted" style="font-size:13px; margin-top:0;">
          Local device: <strong class="mono">{devices.local_device}</strong>
        </p>
        {devices.peers.length === 0 ? (
          <div class="empty-state" style="padding:20px;">
            No remote sync peers yet. Run <span class="mono">burnlog sync pull --peer &lt;host&gt;</span> or sync via folder/S3.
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
                  <td><span class="badge">{p.transport}</span></td>
                  <td class="mono muted">{p.endpoint}</td>
                  <td class="num">{p.last_sync_ms > 0 ? new Date(p.last_sync_ms).toLocaleString() : "—"}</td>
                </tr>
              ))}
            </tbody>
          </table>
        )}
      </div>
    </div>
  );
}

function SessionDrawer({ detail, onClose }: { detail: SessionDetailResp; onClose: () => void }) {
  const maxCtx = Math.max(
    ...detail.turns.map(
      (t) =>
        t.tokens.input +
        t.tokens.cache_read +
        t.tokens.cache_write_5m +
        t.tokens.cache_write_1h,
    ),
    1,
  );
  return (
    <div class="drawer-backdrop" onClick={onClose}>
      <div class="drawer" onClick={(e) => e.stopPropagation()}>
        <div style="display:flex; justify-content:space-between; align-items:center; margin-bottom:14px;">
          <div>
            <h2 class="panel-title" style="margin:0;">Session waterfall</h2>
            <div class="mono muted">{detail.session_key}</div>
          </div>
          <button class="btn" onClick={onClose}>Close</button>
        </div>
        <div class="muted" style="font-size:12px; margin-bottom:10px;">
          Showing first {Math.min(detail.turns.length, 100)} of {detail.turns.length} turns · {detail.tool_calls.length} tool calls
        </div>
        <table>
          <thead>
            <tr>
              <th>Model</th>
              <th>Context window</th>
              <th class="num">Cost</th>
            </tr>
          </thead>
          <tbody>
            {detail.turns.slice(0, 100).map((t, i) => {
              const ctx =
                t.tokens.input +
                t.tokens.cache_read +
                t.tokens.cache_write_5m +
                t.tokens.cache_write_1h;
              const prevCtx =
                i > 0
                  ? detail.turns[i - 1].tokens.input +
                    detail.turns[i - 1].tokens.cache_read +
                    detail.turns[i - 1].tokens.cache_write_5m +
                    detail.turns[i - 1].tokens.cache_write_1h
                  : 0;
              const compacted = prevCtx > 0 && ctx < prevCtx * 0.6;
              return (
                <tr key={t.turn_id}>
                  <td class="mono">
                    {t.model}{" "}
                    {compacted && <span class="badge warning">compact</span>}
                  </td>
                  <td style="min-width:150px;">
                    <div class="meter">
                      <div class="meter-fill slate" style={`width:${(ctx / maxCtx) * 100}%`} />
                    </div>
                  </td>
                  <td class="num">{fmtUsd(t.cost_usd)}</td>
                </tr>
              );
            })}
          </tbody>
        </table>
      </div>
    </div>
  );
}
