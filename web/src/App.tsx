import { useEffect, useMemo, useRef, useState } from "preact/hooks";
import {
  AuditResp,
  BloatResp,
  DailyRow,
  DevicesResp,
  ProjectsResp,
  RoiResp,
  SessionDetailResp,
  SessionRow,
  SessionsPageResp,
  SummaryResp,
  ToolsResp,
  fmtBytes,
  fmtMs,
  fmtNum,
  fmtTok,
  fmtUsd,
  getJson,
} from "./api";
import {
  CHART_COLORS,
  ContextSawtoothChart,
  DailySpendChart,
  RoiScatterChart,
  SunburstChart,
  SunburstNode,
  TreemapChart,
  TreemapNode,
  fmtLongDate,
  fmtShortDate,
} from "./charts";
import {
  IconAlertTriangle,
  IconArrowDown,
  IconArrowLeft,
  IconArrowRight,
  IconArrowUp,
  IconBarChart,
  IconCheck,
  IconChevronRight,
  IconClock,
  IconCopy,
  IconDollar,
  IconFolder,
  IconGauge,
  IconGitCommit,
  IconInfo,
  IconLaptop,
  IconLayers,
  IconMaximize,
  IconMinimize,
  IconPanelRight,
  IconRefresh,
  IconSearch,
  IconTerminal,
  IconX,
  IconZap,
} from "./icons";
import {
  RichTooltip,
  formatAgent,
  formatCategory,
  formatSeverity,
  formatSlugName,
  shortSessionId,
  splitScopedLabel,
} from "./ui";

type Tab = "overview" | "projects" | "sessions" | "bloat" | "roi";
type DrawerMode = "timeline" | "peak" | "first";
type SortDir = "asc" | "desc";
type BloatSegment = "gen" | "base" | "tool";

const TAB_TITLES: Record<Tab, string> = {
  overview: "Overview",
  projects: "Projects",
  sessions: "Sessions",
  bloat: "Bloat & Tools",
  roi: "ROI & Devices",
};

const RANGE_PRESETS: { label: string; days: number | null }[] = [
  { label: "7d", days: 7 },
  { label: "30d", days: 30 },
  { label: "90d", days: 90 },
  { label: "All", days: null },
];

function dateDaysAgo(days: number): string {
  const d = new Date();
  d.setDate(d.getDate() - (days - 1));
  const y = d.getFullYear();
  const m = String(d.getMonth() + 1).padStart(2, "0");
  const day = String(d.getDate()).padStart(2, "0");
  return `${y}-${m}-${day}`;
}

function toggleSort<K extends string>(
  curKey: K,
  curDir: SortDir,
  nextKey: K,
  defaultDir: SortDir = "desc",
): [K, SortDir] {
  if (curKey === nextKey) return [curKey, curDir === "desc" ? "asc" : "desc"];
  return [nextKey, defaultDir];
}

function SortHeader<K extends string>({
  label,
  col,
  sortKey,
  sortDir,
  align,
  tooltip,
  onSort,
}: {
  label: string;
  col: K;
  sortKey: K;
  sortDir: SortDir;
  align?: "num";
  tooltip?: { title: string; body: string };
  onSort: (col: K) => void;
}) {
  const active = sortKey === col;
  return (
    <th class={align} aria-sort={active ? (sortDir === "asc" ? "ascending" : "descending") : "none"}>
      <span class="th-inner">
        <button type="button" class={active ? "sort-btn active" : "sort-btn"} onClick={() => onSort(col)}>
          <span>{label}</span>
          {active && (sortDir === "asc" ? <IconArrowUp size={12} /> : <IconArrowDown size={12} />)}
        </button>
        {tooltip && <RichTooltip title={tooltip.title} body={tooltip.body} />}
      </span>
    </th>
  );
}

export function App() {
  const [tab, setTab] = useState<Tab>("overview");
  const [source, setSource] = useState("");
  const [since, setSince] = useState("");
  const [until, setUntil] = useState("");
  const [level, setLevel] = useState<"org" | "product" | "repo">("org");
  const [projectScope, setProjectScope] = useState<string | null>(null);
  const [search, setSearch] = useState("");
  const [refreshing, setRefreshing] = useState(false);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [copiedPath, setCopiedPath] = useState<string | null>(null);
  const reqIdRef = useRef(0);
  const detailReqIdRef = useRef(0);

  const [summary, setSummary] = useState<SummaryResp | null>(null);
  const [overviewOrgs, setOverviewOrgs] = useState<ProjectsResp | null>(null);
  const [overviewProducts, setOverviewProducts] = useState<ProjectsResp | null>(null);
  const [orgLabels, setOrgLabels] = useState<Map<string, string>>(() => new Map());
  const [projects, setProjects] = useState<ProjectsResp | null>(null);
  const [projectTree, setProjectTree] = useState<{
    qs: string;
    org: ProjectsResp;
    product: ProjectsResp;
    repo: ProjectsResp;
  } | null>(null);
  const [sessions, setSessions] = useState<SessionRow[]>([]);
  const [sessionsTotal, setSessionsTotal] = useState(0);
  const [sessionsHasMore, setSessionsHasMore] = useState(false);
  const [sessionsLoadingMore, setSessionsLoadingMore] = useState(false);
  const [sessionOrg, setSessionOrg] = useState("");
  const [sessionSort, setSessionSort] = useState<SessionSortKey>("cost");
  const [sessionDir, setSessionDir] = useState<SortDir>("desc");
  const [debouncedSearch, setDebouncedSearch] = useState("");
  const [selectedKey, setSelectedKey] = useState<string | null>(null);
  const [detail, setDetail] = useState<SessionDetailResp | null>(null);
  const [detailLoading, setDetailLoading] = useState(false);
  const [detailExpanded, setDetailExpanded] = useState(false);
  const [paneDismissed, setPaneDismissed] = useState(false);
  const [spendMapImmersive, setSpendMapImmersive] = useState(false);
  const [immersiveReturnTab, setImmersiveReturnTab] = useState<Tab>("projects");
  const [tools, setTools] = useState<ToolsResp | null>(null);
  const [bloat, setBloat] = useState<BloatResp | null>(null);
  const [audit, setAudit] = useState<AuditResp | null>(null);
  const [roi, setRoi] = useState<RoiResp | null>(null);
  const [devices, setDevices] = useState<DevicesResp | null>(null);

  const qs = useMemo(() => {
    const p = new URLSearchParams();
    if (source) p.set("source", source);
    if (since) p.set("since", since);
    if (until) p.set("until", until);
    const s = p.toString();
    return s ? `?${s}` : "";
  }, [source, since, until]);

  function recordOrgLabels(orgsResp: ProjectsResp) {
    setOrgLabels((prev) => {
      const next = new Map(prev);
      for (const o of orgsResp.rows) next.set(o.key, formatSlugName(o.label));
      return next;
    });
  }

  useEffect(() => {
    const trimmed = search.trim();
    if (!trimmed) {
      setDebouncedSearch("");
      return;
    }
    const timer = window.setTimeout(() => setDebouncedSearch(trimmed), 220);
    return () => window.clearTimeout(timer);
  }, [search]);

  function buildSessionsUrl(offset: number, qOverride?: string): string {
    const p = new URLSearchParams();
    if (source) p.set("source", source);
    if (since) p.set("since", since);
    if (until) p.set("until", until);
    if (sessionOrg) p.set("org", sessionOrg);
    const qVal = qOverride !== undefined ? qOverride : debouncedSearch;
    if (qVal) p.set("q", qVal);
    p.set("sort", sessionSort);
    p.set("dir", sessionDir);
    p.set("offset", String(offset));
    p.set("limit", "50");
    return `/api/v1/sessions?${p.toString()}`;
  }

  async function loadMoreSessions() {
    if (sessionsLoadingMore || !sessionsHasMore) return;
    setSessionsLoadingMore(true);
    const reqId = reqIdRef.current;
    try {
      const page = await getJson<SessionsPageResp>(buildSessionsUrl(sessions.length));
      if (reqId === reqIdRef.current) {
        setSessions((prev) => {
          const seen = new Set(prev.map((r) => r.session_key));
          const extra = page.rows.filter((r) => !seen.has(r.session_key));
          return [...prev, ...extra];
        });
        setSessionsTotal(page.total);
        setSessionsHasMore(page.has_more);
      }
    } catch (e) {
      if (reqId === reqIdRef.current) setError(e instanceof Error ? e.message : String(e));
    } finally {
      if (reqId === reqIdRef.current) setSessionsLoadingMore(false);
    }
  }

  async function loadTab(active: Tab, force = false) {
    if (active === "projects" && !force && projectTree && projectTree.qs === qs) {
      setProjects(projectTree[level]);
      setLoading(false);
      return;
    }
    const reqId = ++reqIdRef.current;
    setLoading(true);
    setError(null);
    try {
      if (active === "overview") {
        const sep = qs ? "&" : "?";
        const [res, orgs, prod] = await Promise.all([
          getJson<SummaryResp>(`/api/v1/summary${qs}`),
          getJson<ProjectsResp>(`/api/v1/projects${qs}${sep}level=org`),
          getJson<ProjectsResp>(`/api/v1/projects${qs}${sep}level=product`),
        ]);
        if (reqId === reqIdRef.current) {
          setSummary(res);
          setOverviewOrgs(orgs);
          setOverviewProducts(prod);
          recordOrgLabels(orgs);
        }
      } else if (active === "projects") {
        const sep = qs ? "&" : "?";
        const [orgRes, prodRes, repoRes] = await Promise.all([
          getJson<ProjectsResp>(`/api/v1/projects${qs}${sep}level=org`),
          getJson<ProjectsResp>(`/api/v1/projects${qs}${sep}level=product`),
          getJson<ProjectsResp>(`/api/v1/projects${qs}${sep}level=repo`),
        ]);
        if (reqId === reqIdRef.current) {
          const nextTree = { qs, org: orgRes, product: prodRes, repo: repoRes };
          setProjectTree(nextTree);
          setProjects(nextTree[level]);
          recordOrgLabels(orgRes);
        }
      } else if (active === "sessions") {
        const sep = qs ? "&" : "?";
        const [page, orgs] = await Promise.all([
          getJson<SessionsPageResp>(buildSessionsUrl(0)),
          orgLabels.size === 0
            ? getJson<ProjectsResp>(`/api/v1/projects${qs}${sep}level=org`)
            : Promise.resolve(null),
        ]);
        if (reqId === reqIdRef.current) {
          setSessions(page.rows);
          setSessionsTotal(page.total);
          setSessionsHasMore(page.has_more);
          if (orgs) recordOrgLabels(orgs);
        }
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
        const sep = qs ? "&" : "?";
        const [r, d, orgs] = await Promise.all([
          getJson<RoiResp>(`/api/v1/roi${qs}`),
          getJson<DevicesResp>("/api/v1/devices"),
          orgLabels.size === 0
            ? getJson<ProjectsResp>(`/api/v1/projects${qs}${sep}level=org`)
            : Promise.resolve(null),
        ]);
        if (reqId === reqIdRef.current) {
          setRoi(r);
          setDevices(d);
          if (orgs) recordOrgLabels(orgs);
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
  }, [tab, qs, level, sessionOrg, debouncedSearch, sessionSort, sessionDir]);

  async function handleRefresh() {
    setRefreshing(true);
    setError(null);
    try {
      const res = await fetch("/api/v1/refresh", { method: "POST" });
      if (!res.ok) throw new Error(`Refresh failed (${res.status})`);
      setProjectTree(null);
      await loadTab(tab, true);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setRefreshing(false);
    }
  }

  async function loadSessionDetail(key: string) {
    const reqId = ++detailReqIdRef.current;
    setSelectedKey(key);
    setDetailLoading(true);
    try {
      const d = await getJson<SessionDetailResp>(`/api/v1/sessions/${encodeURIComponent(key)}`);
      if (reqId === detailReqIdRef.current) setDetail(d);
    } catch (e) {
      if (reqId === detailReqIdRef.current) {
        setError(e instanceof Error ? e.message : String(e));
      }
    } finally {
      if (reqId === detailReqIdRef.current) setDetailLoading(false);
    }
  }

  function selectSession(key: string, expand = false) {
    setPaneDismissed(false);
    if (expand) {
      setDetailExpanded(true);
      window.location.hash = `#/sessions/${encodeURIComponent(key)}`;
    }
    if (key !== selectedKey || !detail) {
      void loadSessionDetail(key);
    }
  }

  function expandSession(key: string) {
    setPaneDismissed(false);
    setDetailExpanded(true);
    window.location.hash = `#/sessions/${encodeURIComponent(key)}`;
    if (key !== selectedKey || !detail) {
      void loadSessionDetail(key);
    }
  }

  function dockSession() {
    setDetailExpanded(false);
    setPaneDismissed(false);
    if (window.location.hash.startsWith("#/sessions/")) {
      window.history.replaceState(null, "", "#/sessions");
    }
  }

  function dismissPane() {
    setPaneDismissed(true);
    setDetailExpanded(false);
    if (window.location.hash.startsWith("#/sessions/")) {
      window.history.replaceState(null, "", "#/sessions");
    }
  }

  function openSpendMapImmersive(fromTab: Tab) {
    setImmersiveReturnTab(fromTab);
    setTab("projects");
    setSpendMapImmersive(true);
    window.location.hash = "#/spend-map";
  }

  function exitSpendMapImmersive() {
    setSpendMapImmersive(false);
    setTab(immersiveReturnTab);
    if (window.location.hash === "#/spend-map") {
      window.history.replaceState(null, "", "#/");
    }
  }

  useEffect(() => {
    const syncFromHash = () => {
      const hash = window.location.hash;
      const match = hash.match(/^#\/sessions\/(.+)$/);
      if (match) {
        const key = decodeURIComponent(match[1]);
        setSpendMapImmersive(false);
        setTab("sessions");
        setPaneDismissed(false);
        setDetailExpanded(true);
        void loadSessionDetail(key);
      } else if (hash === "#/spend-map") {
        setDetailExpanded(false);
        setTab("projects");
        setSpendMapImmersive(true);
      } else {
        setDetailExpanded(false);
        setSpendMapImmersive(false);
      }
    };
    syncFromHash();
    window.addEventListener("hashchange", syncFromHash);
    return () => window.removeEventListener("hashchange", syncFromHash);
  }, []);

  useEffect(() => {
    if (!spendMapImmersive) return;
    const onKey = (e: KeyboardEvent) => {
      const tag = (e.target as HTMLElement | null)?.tagName;
      if (e.key === "Escape") {
        exitSpendMapImmersive();
      } else if (
        e.key === "Backspace" &&
        tag !== "INPUT" &&
        tag !== "TEXTAREA" &&
        tag !== "SELECT" &&
        projectScope
      ) {
        e.preventDefault();
        const parts = projectScope.slice(0, -1).split("/").filter(Boolean);
        if (parts.length <= 1) {
          setProjectScope(null);
          setLevel("org");
        } else {
          setProjectScope(`${parts.slice(0, -1).join("/")}/`);
          setLevel("product");
        }
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [spendMapImmersive, projectScope, immersiveReturnTab]);

  useEffect(() => {
    if (!detailExpanded) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") dockSession();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [detailExpanded]);

  function copySnippet(path: string) {
    const snippet = `[[repos]]\norg = "your-org"\nproduct = "your-product"\nrepo = "your-repo"\npaths = ["${path}"]\n`;
    void navigator.clipboard?.writeText(snippet);
    setCopiedPath(path);
    setTimeout(() => setCopiedPath(null), 1800);
  }

  function jumpToSessions(query: string, sinceDate?: string, untilDate?: string) {
    setSpendMapImmersive(false);
    setSearch(query);
    setDebouncedSearch(query.trim());
    setSessionOrg("");
    if (sinceDate !== undefined) setSince(sinceDate);
    if (untilDate !== undefined) setUntil(untilDate);
    setDetailExpanded(false);
    setPaneDismissed(false);
    if (window.location.hash === "#/spend-map") {
      window.history.replaceState(null, "", "#/sessions");
    }
    setTab("sessions");
  }

  const activePreset = useMemo(() => {
    if (until) return null;
    if (!since) return "All";
    for (const p of RANGE_PRESETS) {
      if (p.days !== null && dateDaysAgo(p.days) === since) return p.label;
    }
    return null;
  }, [since, until]);

  useEffect(() => {
    if (tab !== "sessions" || loading || paneDismissed || detailExpanded) return;
    if (sessions.length === 0) return;
    const stillVisible = selectedKey && sessions.some((s) => s.session_key === selectedKey);
    if (!stillVisible) {
      void loadSessionDetail(sessions[0].session_key);
    }
  }, [tab, loading, paneDismissed, detailExpanded, sessions, selectedKey]);

  const selectedSessionRow = useMemo(
    () => sessions.find((s) => s.session_key === selectedKey) ?? null,
    [sessions, selectedKey],
  );

  return (
    <div class={spendMapImmersive ? "app-root is-immersive" : "app-root"}>
      <header class="topbar">
        <div class="topbar-inner">
          <div class="brand">
            <h1>burnlog</h1>
          </div>
          <nav class="nav" aria-label="Primary">
            {(
              [
                ["overview", "Overview", <IconBarChart size={15} />],
                ["projects", "Projects", <IconFolder size={15} />],
                ["sessions", "Sessions", <IconTerminal size={15} />],
                ["bloat", "Bloat & Tools", <IconLayers size={15} />],
                ["roi", "ROI & Devices", <IconGitCommit size={15} />],
              ] as const
            ).map(([id, label, icon]) => (
              <button
                key={id}
                class={tab === id ? "active" : ""}
                onClick={() => {
                  if (id === "sessions") setDetailExpanded(false);
                  if (window.location.hash.startsWith("#/sessions/")) {
                    window.history.replaceState(null, "", "#/");
                  }
                  setTab(id);
                }}
              >
                {icon}
                <span>{label}</span>
              </button>
            ))}
          </nav>
          <div class="actions">
            <button
              class="btn"
              type="button"
              disabled={refreshing}
              onClick={handleRefresh}
            >
              <IconRefresh size={15} />
              <span>{refreshing ? "Indexing…" : "Refresh index"}</span>
            </button>
          </div>
        </div>
      </header>

      <main class="shell">
        <div class="view-head">
          <h2 class="view-title">{TAB_TITLES[tab]}</h2>
          <div class="filters">
            <div class="segmented" role="group" aria-label="Date range">
              {RANGE_PRESETS.map((p) => (
                <button
                  key={p.label}
                  type="button"
                  aria-pressed={activePreset === p.label}
                  class={activePreset === p.label ? "active" : ""}
                  onClick={() => {
                    setSince(p.days === null ? "" : dateDaysAgo(p.days));
                    setUntil("");
                  }}
                >
                  {p.label}
                </button>
              ))}
            </div>
            {since && until && (
              <button
                type="button"
                class="filter-chip"
                aria-label="Clear date range filter"
                onClick={() => {
                  setSince("");
                  setUntil("");
                }}
              >
                <span>
                  {since === until
                    ? fmtLongDate(since)
                    : `${fmtShortDate(since)} – ${fmtShortDate(until)}`}
                </span>
                <IconX size={13} />
              </button>
            )}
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
              onChange={(e) => {
                setSince((e.target as HTMLInputElement).value);
                setUntil("");
              }}
            />
            {tab === "projects" && (
              <select
                aria-label="Attribution level"
                value={level}
                onChange={(e) => {
                  const next = (e.target as HTMLSelectElement).value as "org" | "product" | "repo";
                  setLevel(next);
                  if (next === "org") setProjectScope(null);
                }}
              >
                <option value="org">By org</option>
                <option value="product">By product</option>
                <option value="repo">By repo</option>
              </select>
            )}
            {tab === "sessions" && (
              <>
                {orgLabels.size > 0 && (
                  <select
                    aria-label="Filter by organization"
                    value={sessionOrg}
                    onChange={(e) => setSessionOrg((e.target as HTMLSelectElement).value)}
                  >
                    <option value="">All orgs</option>
                    {Array.from(orgLabels.entries()).map(([key, label]) => (
                      <option key={key} value={key}>
                        {label}
                      </option>
                    ))}
                  </select>
                )}
                <div class="search-wrap">
                  <IconSearch size={15} class="search-icon" />
                  <input
                    type="search"
                    aria-label="Filter sessions"
                    placeholder="Filter sessions…"
                    value={search}
                    onInput={(e) => setSearch((e.target as HTMLInputElement).value)}
                  />
                  {search && (
                    <button
                      type="button"
                      class="search-clear"
                      aria-label="Clear search"
                      onClick={() => {
                        setSearch("");
                        setDebouncedSearch("");
                      }}
                    >
                      <IconX size={13} />
                    </button>
                  )}
                </div>
              </>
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

        {tab === "overview" && summary && !loading && (
          <OverviewView
            data={summary}
            orgs={overviewOrgs}
            products={overviewProducts}
            activeSource={source}
            globalSince={since}
            onToggleSource={(name) => setSource((prev) => (prev === name ? "" : name))}
            onOpenDay={(s, u) => jumpToSessions("", s, u)}
            onExpandSpendMap={() => openSpendMapImmersive("overview")}
            onDrillProject={(orgKey, productKey) => {
              if (productKey) {
                setProjectScope(`${productKey}/`);
                setLevel("repo");
              } else {
                setProjectScope(`${orgKey}/`);
                setLevel("product");
              }
              setTab("projects");
            }}
          />
        )}
        {tab === "projects" && projects && !loading && (
          <ProjectsView
            data={projects}
            tree={projectTree}
            scopePrefix={projectScope}
            copiedPath={copiedPath}
            immersive={spendMapImmersive}
            activePreset={activePreset}
            onToggleImmersive={() =>
              spendMapImmersive ? exitSpendMapImmersive() : openSpendMapImmersive("projects")
            }
            onSelectPreset={(days) => {
              setSince(days === null ? "" : dateDaysAgo(days));
              setUntil("");
            }}
            onCopy={copySnippet}
            onSelectNode={(kind, key) => {
              if (kind === "org") {
                setProjectScope(`${key}/`);
                setLevel("product");
              } else if (kind === "product") {
                setProjectScope(`${key}/`);
                setLevel("repo");
              } else {
                const parts = key.split("/");
                jumpToSessions(parts[parts.length - 1] ?? key);
              }
            }}
            onDrill={(rowKey) => {
              if (dataLevelIsDrillable(projects.level)) {
                setProjectScope(`${rowKey}/`);
                setLevel(projects.level === "org" ? "product" : "repo");
              } else {
                const parts = rowKey.split("/");
                jumpToSessions(parts[parts.length - 1] ?? rowKey);
              }
            }}
            onJumpLevel={(nextLevel, nextScope) => {
              setLevel(nextLevel);
              setProjectScope(nextScope);
            }}
            onClearScope={() => {
              setProjectScope(null);
              setLevel("org");
            }}
          />
        )}
        {tab === "sessions" && !loading && (
          <SessionsView
            rows={sessions}
            total={sessionsTotal}
            hasMore={sessionsHasMore}
            loadingMore={sessionsLoadingMore}
            sortKey={sessionSort}
            sortDir={sessionDir}
            orgLabels={orgLabels}
            selectedKey={selectedKey}
            selectedRow={selectedSessionRow}
            detail={detail}
            detailLoading={detailLoading}
            expanded={detailExpanded}
            paneDismissed={paneDismissed}
            onChangeSort={(k, d) => {
              setSessionSort(k);
              setSessionDir(d);
            }}
            onLoadMore={() => {
              void loadMoreSessions();
            }}
            onSelect={(key) => selectSession(key)}
            onExpand={(key) => expandSession(key)}
            onDock={dockSession}
            onDismissPane={dismissPane}
            onFilterSource={(name) => setSource((prev) => (prev === name ? "" : name))}
          />
        )}
        {tab === "bloat" && tools && bloat && audit && !loading && (
          <BloatView tools={tools} bloat={bloat} audit={audit} />
        )}
        {tab === "roi" && roi && devices && !loading && (
          <RoiView
            roi={roi}
            devices={devices}
            orgLabels={orgLabels}
            onOpenRepo={(label) => {
              const parts = label.split("/");
              jumpToSessions(parts[parts.length - 1] ?? label);
            }}
          />
        )}
      </main>
    </div>
  );
}

function dataLevelIsDrillable(level: string): boolean {
  return level === "org" || level === "product";
}

function OverviewView({
  data,
  orgs,
  products,
  activeSource,
  globalSince,
  onToggleSource,
  onOpenDay,
  onExpandSpendMap,
  onDrillProject,
}: {
  data: SummaryResp;
  orgs: ProjectsResp | null;
  products: ProjectsResp | null;
  activeSource: string;
  globalSince: string;
  onToggleSource: (name: string) => void;
  onOpenDay: (since: string, until: string) => void;
  onExpandSpendMap: () => void;
  onDrillProject: (orgKey: string, productKey?: string) => void;
}) {

  const orgLabels = useMemo(() => {
    const map = new Map<string, string>();
    for (const o of orgs?.rows ?? []) map.set(o.key, formatSlugName(o.label));
    return map;
  }, [orgs]);

  const sunburstOrgs = useMemo<SunburstNode[]>(() => {
    if (!products) return [];
    const byOrg = new Map<string, SunburstNode>();
    for (const r of products.rows) {
      const slash = r.key.indexOf("/");
      const orgKey = slash >= 0 ? r.key.slice(0, slash) : r.key;
      const prodLabel = slash >= 0 ? formatSlugName(r.label.slice(r.label.indexOf("/") + 1)) : formatSlugName(r.label);
      let node = byOrg.get(orgKey);
      if (!node) {
        node = {
          key: orgKey,
          label: orgLabels.get(orgKey) ?? formatSlugName(orgKey),
          value: 0,
          children: [],
        };
        byOrg.set(orgKey, node);
      }
      node.value += r.cost_usd;
      if (orgKey !== "unmapped") {
        node.children.push({ key: r.key, label: prodLabel, value: r.cost_usd });
      }
    }
    const list = Array.from(byOrg.values()).sort((a, b) => b.value - a.value);
    for (const n of list) n.children.sort((a, b) => b.value - a.value);
    return list;
  }, [products, orgLabels]);

  const tokenMix = useMemo(() => {
    let cacheRead = 0;
    let cacheWrite = 0;
    let input = 0;
    let output = 0;
    let reasoning = 0;
    for (const d of data.daily) {
      if (!d.tokens) continue;
      cacheRead += d.tokens.cache_read;
      cacheWrite += d.tokens.cache_write_5m + d.tokens.cache_write_1h;
      input += d.tokens.input;
      output += d.tokens.output;
      reasoning += d.tokens.reasoning;
    }
    const total = cacheRead + cacheWrite + input + output + reasoning;
    return {
      total,
      buckets: [
        { label: "Cache read", value: cacheRead, color: CHART_COLORS[0] },
        { label: "Cache write", value: cacheWrite, color: CHART_COLORS[2] },
        { label: "Input", value: input, color: CHART_COLORS[1] },
        { label: "Output", value: output, color: CHART_COLORS[3] },
        { label: "Reasoning", value: reasoning, color: CHART_COLORS[4] },
      ].filter((b) => b.value > 0),
    };
  }, [data.daily]);

  if (data.total_sessions === 0) {
    return (
      <div class="card empty-state">
        No indexed sessions match this filter. Click <strong>Refresh index</strong> to scan local
        agent logs.
      </div>
    );
  }
  const sources = Object.entries(data.by_source).sort((a, b) => b[1].cost_usd - a[1].cost_usd);
  const maxSrc = Math.max(...sources.map((s) => s[1].cost_usd), 1);

  return (
    <>
      <div class="grid-kpi">
        <div class="card">
          <div class="kpi-label">
            <IconDollar size={14} />
            <span>Estimated spend</span>
            <RichTooltip
              title="API-equivalent spend"
              body="Token usage priced at bundled provider API rates, including input, output, reasoning, and cache tiers."
            />
          </div>
          <div class="kpi-value">{fmtUsd(data.total_cost_usd)}</div>
          <div class="kpi-sub">
            {fmtNum(data.total_sessions)} sessions · {fmtTok(data.total_tokens)} tokens
          </div>
        </div>
        <div class="card">
          <div class="kpi-label">
            <IconClock size={14} />
            <span>Wall-clock time</span>
            <RichTooltip
              title="Active wall-clock hours"
              body="Merged calendar time with at least one active session, bridging idle gaps up to 15 minutes."
            />
          </div>
          <div class="kpi-value">{fmtNum(data.hours.wall_clock_hours, 1)}h</div>
          <div class="kpi-sub">{fmtNum(data.hours.session_hours, 1)} session-hrs</div>
        </div>
        <div class="card">
          <div class="kpi-label">
            <IconZap size={14} />
            <span>Parallel sessions</span>
            <RichTooltip
              title="Average concurrency"
              body="Total session-hours divided by wall-clock hours. Shows how many sessions ran side by side on average."
            />
          </div>
          <div class="kpi-value">{fmtNum(data.hours.avg_concurrency, 2)}x</div>
          <div class="kpi-sub">Avg concurrent</div>
        </div>
        <div class="card">
          <div class="kpi-label">
            <IconGauge size={14} />
            <span>Hourly rate</span>
            <RichTooltip
              title="Spend per wall hour"
              body="Estimated spend divided by active wall-clock hours. Session rate divides by total session-hours instead."
            />
          </div>
          <div class="kpi-value">{fmtUsd(data.hours.usd_per_wall_hour)}</div>
          <div class="kpi-sub">{fmtUsd(data.hours.usd_per_session_hour)} / session-hr</div>
        </div>
      </div>

      <div class="two-col">
        <DailySpendChart
          daily={data.daily}
          globalSince={globalSince}
          onOpenDay={onOpenDay}
        />
        <div class="card">
          <h2 class="panel-title">By agent</h2>
          <div class="source-list">
            {sources.map(([name, s]) => (
              <button
                type="button"
                class={activeSource === name ? "source-row active" : "source-row"}
                key={name}
                aria-pressed={activeSource === name}
                onClick={() => onToggleSource(name)}
              >
                <strong>{formatAgent(name)}</strong>
                <div class="meter">
                  <div class="meter-fill chart-1" style={`width: ${(s.cost_usd / maxSrc) * 100}%`} />
                </div>
                <span class="num">{fmtUsd(s.cost_usd)}</span>
              </button>
            ))}
          </div>
        </div>
      </div>

      {(sunburstOrgs.length > 0 || tokenMix.total > 0) && (
        <div class="two-col-even">
          <div class="card">
            <div class="panel-head">
              <h2 class="panel-title">Spend map</h2>
              <button
                type="button"
                class="icon-btn icon-btn-sm"
                aria-label="Expand spend map"
                title="Expand spend map"
                onClick={onExpandSpendMap}
              >
                <IconMaximize size={15} />
              </button>
            </div>
            {sunburstOrgs.length > 0 ? (
              <SunburstChart
                orgs={sunburstOrgs}
                total={data.total_cost_usd}
                onSelect={onDrillProject}
              />
            ) : (
              <div class="empty-state">No attributed project spend yet.</div>
            )}
          </div>
          <div class="card">
            <h2 class="panel-title">Token mix</h2>
            {tokenMix.total > 0 ? (
              <>
                <div class="token-mix-hero">
                  <span class="token-mix-total">{fmtTok(tokenMix.total)}</span>
                  <span class="token-mix-unit">tokens</span>
                </div>
                <div class="stack-bar">
                  {tokenMix.buckets.map((b) => (
                    <div
                      key={b.label}
                      style={`width:${Math.max(0.6, (b.value / tokenMix.total) * 100)}%; background:${b.color};`}
                      title={`${b.label}: ${fmtTok(b.value)} (${((b.value / tokenMix.total) * 100).toFixed(1)}%)`}
                    />
                  ))}
                </div>
                <div class="stack-axis" aria-hidden="true">
                  <span>0%</span>
                  <span>25%</span>
                  <span>50%</span>
                  <span>75%</span>
                  <span>100%</span>
                </div>
                <div class="token-mix-rows">
                  {tokenMix.buckets.map((b) => {
                    const pct = (b.value / tokenMix.total) * 100;
                    return (
                      <div class="token-mix-row" key={b.label}>
                        <span class="swatch" style={`background:${b.color};`} />
                        <span class="token-mix-label">{b.label}</span>
                        <div class="meter">
                          <div
                            class="meter-fill"
                            style={`width:${Math.max(1, pct)}%; background:${b.color};`}
                          />
                        </div>
                        <span class="token-mix-val">{fmtTok(b.value)}</span>
                        <span class="token-mix-pct">{pct.toFixed(1)}%</span>
                      </div>
                    );
                  })}
                </div>
              </>
            ) : (
              <div class="empty-state">No token breakdown available.</div>
            )}
          </div>
        </div>
      )}
    </>
  );
}

type ProjectSortKey = "label" | "sessions" | "tokens" | "cost_usd";

function slugOf(key: string): string {
  const parts = key.split("/");
  return parts[parts.length - 1] ?? key;
}

function ProjectsView({
  data,
  tree,
  scopePrefix,
  copiedPath,
  immersive,
  activePreset,
  onToggleImmersive,
  onSelectPreset,
  onCopy,
  onSelectNode,
  onDrill,
  onJumpLevel,
  onClearScope,
}: {
  data: ProjectsResp;
  tree: { org: ProjectsResp; product: ProjectsResp; repo: ProjectsResp } | null;
  scopePrefix: string | null;
  copiedPath: string | null;
  immersive: boolean;
  activePreset: string | null;
  onToggleImmersive: () => void;
  onSelectPreset: (days: number | null) => void;
  onCopy: (p: string) => void;
  onSelectNode: (kind: "org" | "product" | "repo", key: string) => void;
  onDrill: (rowKey: string) => void;
  onJumpLevel: (nextLevel: "org" | "product" | "repo", nextScope: string | null) => void;
  onClearScope: () => void;
}) {
  const [sortKey, setSortKey] = useState<ProjectSortKey>("cost_usd");
  const [sortDir, setSortDir] = useState<SortDir>("desc");
  const [hoveredNode, setHoveredNode] = useState<TreemapNode | null>(null);
  const [hoveredRowKey, setHoveredRowKey] = useState<string | null>(null);

  const handleSort = (col: ProjectSortKey) => {
    const [k, d] = toggleSort(sortKey, sortDir, col, col === "label" ? "asc" : "desc");
    setSortKey(k);
    setSortDir(d);
  };

  const rows = useMemo(() => {
    const filtered = scopePrefix
      ? data.rows.filter((r) => r.key.startsWith(scopePrefix))
      : data.rows;
    const mul = sortDir === "asc" ? 1 : -1;
    return [...filtered].sort((a, b) => {
      if (sortKey === "label") return a.label.localeCompare(b.label) * mul;
      return (a[sortKey] - b[sortKey]) * mul;
    });
  }, [data.rows, scopePrefix, sortKey, sortDir]);

  const treemapNodes = useMemo((): TreemapNode[] => {
    const buildRepoNodes = (prodKey: string, prodPathLabel: string): TreemapNode[] => {
      if (!tree) return [];
      return tree.repo.rows
        .filter((repo) => repo.key.startsWith(`${prodKey}/`))
        .map((repo) => {
          const slug = slugOf(repo.key);
          return {
            key: repo.key,
            kind: "repo" as const,
            label: slug,
            pathLabel: `${prodPathLabel} › ${slug}`,
            value: repo.cost_usd,
            sharePct: repo.share_pct,
            sessions: repo.sessions,
            tokens: repo.tokens,
            drillable: !repo.key.startsWith("unmapped"),
          };
        });
    };

    const buildProductNodes = (
      prodRows: ProjectsResp["rows"],
      orgLabelFor?: (orgKey: string) => string,
    ): TreemapNode[] =>
      prodRows.map((prod) => {
        const slug = slugOf(prod.key);
        const orgKey = prod.key.split("/")[0] ?? prod.key;
        const orgPrefix = orgLabelFor ? `${orgLabelFor(orgKey)} › ` : "";
        const pathLabel = `${orgPrefix}${slug}`;
        const repos = buildRepoNodes(prod.key, pathLabel);
        const redundantSingleRepo = repos.length === 1 && repos[0].label === slug;
        const children = !prod.key.startsWith("unmapped") && !redundantSingleRepo ? repos : undefined;
        return {
          key: prod.key,
          kind: "product" as const,
          label: slug,
          pathLabel,
          value: prod.cost_usd,
          sharePct: prod.share_pct,
          sessions: prod.sessions,
          tokens: prod.tokens,
          drillable: !prod.key.startsWith("unmapped"),
          children,
        };
      });

    if (data.level === "org" && !scopePrefix) {
      const orgLabelMap = new Map(rows.map((r) => [r.key, r.label]));
      return rows.map((org) => {
        const prodChildren = tree
          ? buildProductNodes(
              tree.product.rows.filter((p) => p.key.startsWith(`${org.key}/`)),
              (k) => orgLabelMap.get(k) ?? k,
            )
          : [];
        const redundantSingleProd =
          prodChildren.length === 1 &&
          (prodChildren[0].label === "unmapped" || org.key.startsWith("unmapped"));
        return {
          key: org.key,
          kind: "org" as const,
          label: formatSlugName(org.label),
          pathLabel: formatSlugName(org.label),
          value: org.cost_usd,
          sharePct: org.share_pct,
          sessions: org.sessions,
          tokens: org.tokens,
          drillable: !org.key.startsWith("unmapped"),
          children:
            !org.key.startsWith("unmapped") && !redundantSingleProd && prodChildren.length > 0
              ? prodChildren
              : undefined,
        };
      });
    }

    if (data.level === "product") {
      const orgLabelMap = new Map((tree?.org.rows ?? []).map((r) => [r.key, r.label]));
      return buildProductNodes(rows, (k) => orgLabelMap.get(k) ?? k);
    }

    return rows.map((r) => ({
      key: r.key,
      kind: "repo" as const,
      label: slugOf(r.key),
      pathLabel: r.label,
      value: r.cost_usd,
      sharePct: r.share_pct,
      sessions: r.sessions,
      tokens: r.tokens,
      drillable: !r.key.startsWith("unmapped"),
    }));
  }, [rows, tree, data.level, scopePrefix]);

  const activeHoverKey = hoveredNode?.key ?? hoveredRowKey;
  const hoveredRow = hoveredRowKey ? rows.find((r) => r.key === hoveredRowKey) ?? null : null;
  const scopeParts = scopePrefix ? scopePrefix.slice(0, -1).split("/") : [];
  const orgLabelMap = useMemo(() => {
    const map = new Map<string, string>();
    for (const o of tree?.org.rows ?? []) map.set(o.key, formatSlugName(o.label));
    return map;
  }, [tree]);
  const rootLabel = "Spend map";
  const tableTitle =
    data.level === "org"
      ? "Organizations"
      : data.level === "product"
        ? "Products"
        : "Repositories";

  const scopedTotal = useMemo(() => rows.reduce((acc, r) => acc + r.cost_usd, 0), [rows]);
  const scopedSessions = useMemo(() => rows.reduce((acc, r) => acc + r.sessions, 0), [rows]);

  const breadcrumbs = (
    <div class="breadcrumbs" aria-label="Project hierarchy">
      <button
        type="button"
        class={data.level === "org" && !scopePrefix ? "crumb-btn current" : "crumb-btn"}
        onClick={onClearScope}
      >
        {rootLabel}
      </button>
      {scopeParts.map((part, idx) => {
        const isLast = idx === scopeParts.length - 1;
        const prefix = `${scopeParts.slice(0, idx + 1).join("/")}/`;
        const displayPart =
          idx === 0 ? (orgLabelMap.get(part) ?? formatSlugName(part)) : formatSlugName(part);
        return (
          <>
            <span class="crumb-sep" aria-hidden="true">›</span>
            <button
              key={prefix}
              type="button"
              class={isLast ? "crumb-btn current" : "crumb-btn"}
              onClick={isLast ? undefined : () => onJumpLevel("product", prefix)}
            >
              {displayPart}
            </button>
          </>
        );
      })}
    </div>
  );

  const readoutText = hoveredNode ? (
    <span class="chart-readout">
      <strong>{hoveredNode.pathLabel}</strong> · {fmtUsd(hoveredNode.value)} (
      {hoveredNode.sharePct.toFixed(1)}%) · {fmtNum(hoveredNode.sessions)} sessions
      {immersive ? ` · ${fmtTok(hoveredNode.tokens)} tokens` : ""}
    </span>
  ) : hoveredRow ? (
    <span class="chart-readout">
      <strong>{splitScopedLabel(hoveredRow.label, orgLabelMap).primary}</strong> ·{" "}
      {fmtUsd(hoveredRow.cost_usd)} ({hoveredRow.share_pct.toFixed(1)}%) ·{" "}
      {fmtNum(hoveredRow.sessions)} sessions
    </span>
  ) : immersive ? (
    <span class="chart-readout">
      <strong>{fmtUsd(scopedTotal)}</strong> · {fmtNum(rows.length)}{" "}
      {tableTitle.toLowerCase()} · {fmtNum(scopedSessions)} sessions
    </span>
  ) : null;

  return (
    <div class={immersive ? "section-stack is-immersive" : "section-stack"}>
      <div class={immersive ? "card spend-map-card immersive" : "card spend-map-card"}>
        {immersive ? (
          <div class="spend-map-bar">
            <div class="spend-map-bar-left">
              <button
                type="button"
                class="btn btn-compact"
                onClick={onToggleImmersive}
              >
                <IconArrowLeft size={14} />
                <span>Exit</span>
              </button>
              {breadcrumbs}
            </div>
            <div class="spend-map-bar-right">
              {readoutText}
              <div class="segmented" role="group" aria-label="Date range">
                {RANGE_PRESETS.map((p) => (
                  <button
                    key={p.label}
                    type="button"
                    aria-pressed={activePreset === p.label}
                    class={activePreset === p.label ? "active" : ""}
                    onClick={() => onSelectPreset(p.days)}
                  >
                    {p.label}
                  </button>
                ))}
              </div>
              <button
                type="button"
                class="icon-btn icon-btn-sm"
                aria-label="Exit immersive spend map"
                title="Exit full screen (Esc)"
                onClick={onToggleImmersive}
              >
                <IconMinimize size={15} />
              </button>
            </div>
          </div>
        ) : (
          <div class="panel-head">
            {breadcrumbs}
            <div class="panel-head-actions">
              {readoutText}
              <button
                type="button"
                class="icon-btn icon-btn-sm"
                aria-label="Expand spend map"
                title="Expand spend map"
                onClick={onToggleImmersive}
              >
                <IconMaximize size={15} />
              </button>
            </div>
          </div>
        )}

        <TreemapChart
          nodes={treemapNodes}
          hoveredKey={activeHoverKey}
          immersive={immersive}
          zoomKey={`${data.level}:${scopePrefix ?? "root"}`}
          onHover={setHoveredNode}
          onSelect={(node) => onSelectNode(node.kind, node.key)}
        />
      </div>

      <div
        class={immersive ? "projects-secondary is-hidden" : "projects-secondary"}
        aria-hidden={immersive || undefined}
      >
      <div class="card">
        <div class="panel-head">
          <h2 class="panel-title">{tableTitle}</h2>
          <div class="panel-head-actions">
            <span class="badge ok">
              <IconCheck size={12} />
              <span>Reconciled</span>
            </span>
            <RichTooltip
              title="Reconciliation check"
              body={`Org, product, and repository totals match the session total within ${fmtUsd(Math.abs(data.reconciliation_delta_usd))}.`}
            />
          </div>
        </div>
        <div class="table-wrap">
          <table>
            <thead>
              <tr>
                <SortHeader
                  label="Name"
                  col="label"
                  sortKey={sortKey}
                  sortDir={sortDir}
                  onSort={handleSort}
                />
                <th>Share</th>
                <SortHeader
                  label="Sessions"
                  col="sessions"
                  sortKey={sortKey}
                  sortDir={sortDir}
                  align="num"
                  onSort={handleSort}
                />
                <SortHeader
                  label="Tokens"
                  col="tokens"
                  sortKey={sortKey}
                  sortDir={sortDir}
                  align="num"
                  onSort={handleSort}
                />
                <SortHeader
                  label="Spend"
                  col="cost_usd"
                  sortKey={sortKey}
                  sortDir={sortDir}
                  align="num"
                  tooltip={{
                    title: "Attributed spend",
                    body: "API-equivalent token spend summed across sessions attributed to this group.",
                  }}
                  onSort={handleSort}
                />
              </tr>
            </thead>
            <tbody>
              {rows.map((r) => {
                const drillable = !r.key.startsWith("unmapped");
                const isCross =
                  activeHoverKey !== null &&
                  (activeHoverKey === r.key || activeHoverKey.startsWith(`${r.key}/`));
                const cls = `${drillable ? "clickable" : ""}${isCross ? " row-cross-hover" : ""}`.trim();
                const display =
                  data.level === "org"
                    ? { primary: formatSlugName(r.label), secondary: null }
                    : scopePrefix
                      ? { primary: formatSlugName(slugOf(r.key)), secondary: null }
                      : splitScopedLabel(r.label, orgLabelMap);
                return (
                  <tr
                    key={r.key}
                    class={cls || undefined}
                    tabIndex={drillable ? 0 : undefined}
                    onMouseEnter={() => setHoveredRowKey(r.key)}
                    onMouseLeave={() => setHoveredRowKey(null)}
                    onClick={drillable ? () => onDrill(r.key) : undefined}
                    onKeyDown={
                      drillable
                        ? (e) => {
                            if (e.key === "Enter" || e.key === " ") {
                              e.preventDefault();
                              onDrill(r.key);
                            }
                          }
                        : undefined
                    }
                  >
                    <td>
                      <span class="cell-with-icon">
                        <span class="cell-stack">
                          <span class="cell-primary">{display.primary}</span>
                          {display.secondary && <span class="cell-secondary">{display.secondary}</span>}
                        </span>
                        {drillable && <IconChevronRight size={14} class="row-chev" />}
                      </span>
                    </td>
                    <td class="inline-bar-cell">
                      <div class="meter">
                        <div
                          class="meter-fill chart-1"
                          style={`width: ${Math.max(1, r.share_pct)}%`}
                        />
                      </div>
                    </td>
                    <td class="num">{fmtNum(r.sessions)}</td>
                    <td class="num">{fmtTok(r.tokens)}</td>
                    <td class="num">
                      {fmtUsd(r.cost_usd)} ({r.share_pct.toFixed(1)}%)
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        </div>
      </div>

      {data.unmapped_paths.length > 0 && (
        <div class="card">
          <h2 class="panel-title">Unmapped folders</h2>
          <p class="muted" style="font-size:14px; margin-top:0;">
            Add these paths to <span class="mono">projects.toml</span> to attribute their spend.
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
                      {copiedPath === p ? <IconCheck size={14} /> : <IconCopy size={14} />}
                      <span>{copiedPath === p ? "Copied" : "Copy TOML"}</span>
                    </button>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
      </div>
    </div>
  );
}

type SessionSortKey = "cost" | "recent" | "active" | "agent" | "project";

function fmtSessionDate(ms: number): string {
  if (!(ms > 0)) return "";
  const d = new Date(ms);
  const y = d.getFullYear();
  const m = String(d.getMonth() + 1).padStart(2, "0");
  const day = String(d.getDate()).padStart(2, "0");
  return fmtShortDate(`${y}-${m}-${day}`);
}

function SessionsView({
  rows,
  total,
  hasMore,
  loadingMore,
  sortKey,
  sortDir,
  orgLabels,
  selectedKey,
  selectedRow,
  detail,
  detailLoading,
  expanded,
  paneDismissed,
  onChangeSort,
  onLoadMore,
  onSelect,
  onExpand,
  onDock,
  onDismissPane,
  onFilterSource,
}: {
  rows: SessionRow[];
  total: number;
  hasMore: boolean;
  loadingMore: boolean;
  sortKey: SessionSortKey;
  sortDir: SortDir;
  orgLabels: Map<string, string>;
  selectedKey: string | null;
  selectedRow: SessionRow | null;
  detail: SessionDetailResp | null;
  detailLoading: boolean;
  expanded: boolean;
  paneDismissed: boolean;
  onChangeSort: (key: SessionSortKey, dir: SortDir) => void;
  onLoadMore: () => void;
  onSelect: (k: string) => void;
  onExpand: (k: string) => void;
  onDock: () => void;
  onDismissPane: () => void;
  onFilterSource: (source: string) => void;
}) {
  const listRef = useRef<HTMLDivElement | null>(null);
  const sentinelRef = useRef<HTMLDivElement | null>(null);
  const [showBackTop, setShowBackTop] = useState(false);

  const handleSort = (col: SessionSortKey) => {
    const [k, d] = toggleSort(
      sortKey,
      sortDir,
      col,
      col === "project" || col === "agent" ? "asc" : "desc",
    );
    onChangeSort(k, d);
  };

  useEffect(() => {
    if (paneDismissed || expanded || !hasMore) return;
    const root = listRef.current;
    const sentinel = sentinelRef.current;
    if (!root || !sentinel || typeof IntersectionObserver === "undefined") return;
    const obs = new IntersectionObserver(
      (entries) => {
        if (entries.some((e) => e.isIntersecting)) onLoadMore();
      },
      { root, rootMargin: "160px" },
    );
    obs.observe(sentinel);
    return () => obs.disconnect();
  }, [paneDismissed, expanded, hasMore, rows.length]);

  const handleListKeyDown = (e: KeyboardEvent) => {
    if (e.key !== "ArrowDown" && e.key !== "ArrowUp") return;
    if (rows.length === 0) return;
    const idx = rows.findIndex((r) => r.session_key === selectedKey);
    const nextIdx =
      e.key === "ArrowDown"
        ? Math.min(rows.length - 1, idx < 0 ? 0 : idx + 1)
        : Math.max(0, idx < 0 ? 0 : idx - 1);
    if (nextIdx !== idx) {
      e.preventDefault();
      const target = rows[nextIdx];
      onSelect(target.session_key);
      const btn = listRef.current?.querySelectorAll<HTMLButtonElement>(".session-item")[nextIdx];
      btn?.scrollIntoView({ block: "nearest" });
    }
  };

  if (expanded && (detail || detailLoading)) {
    return (
      <div class="session-full-page">
        <div class="session-full-bar">
          <button type="button" class="btn" onClick={onDock}>
            <IconArrowLeft size={15} />
            <span>Back to Sessions</span>
          </button>
          <button type="button" class="btn" onClick={onDock}>
            <IconPanelRight size={15} />
            <span>Dock side panel</span>
          </button>
        </div>
        {detailLoading && !detail ? (
          <div class="card empty-state">Loading session waterfall…</div>
        ) : detail ? (
          <SessionDetailPane
            detail={detail}
            sessionRow={selectedRow}
            orgLabels={orgLabels}
            loading={detailLoading}
            expanded={true}
            onExpand={() => {}}
            onClose={onDock}
          />
        ) : null}
      </div>
    );
  }

  if (rows.length === 0) {
    return <div class="card empty-state">No sessions match this filter.</div>;
  }

  const remaining = Math.max(0, total - rows.length);

  if (paneDismissed) {
    return (
      <div class="card">
        <div class="panel-head">
          <h2 class="panel-title">Sessions</h2>
          <span class="panel-meta">{fmtNum(total)} total</span>
        </div>
        <div class="table-wrap">
          <table>
            <thead>
              <tr>
                <SortHeader
                  label="Project"
                  col="project"
                  sortKey={sortKey}
                  sortDir={sortDir}
                  onSort={handleSort}
                />
                <SortHeader
                  label="Agent"
                  col="agent"
                  sortKey={sortKey}
                  sortDir={sortDir}
                  onSort={handleSort}
                />
                <th>Device</th>
                <SortHeader
                  label="Date"
                  col="recent"
                  sortKey={sortKey}
                  sortDir={sortDir}
                  onSort={handleSort}
                />
                <SortHeader
                  label="Active"
                  col="active"
                  sortKey={sortKey}
                  sortDir={sortDir}
                  align="num"
                  onSort={handleSort}
                />
                <SortHeader
                  label="Spend"
                  col="cost"
                  sortKey={sortKey}
                  sortDir={sortDir}
                  align="num"
                  onSort={handleSort}
                />
              </tr>
            </thead>
            <tbody>
              {rows.map((s) => (
                <tr
                  class="clickable"
                  key={s.session_key}
                  tabIndex={0}
                  onClick={() => onSelect(s.session_key)}
                  onKeyDown={(e) => {
                    if (e.key === "Enter" || e.key === " ") {
                      e.preventDefault();
                      onSelect(s.session_key);
                    }
                  }}
                >
                  <td>
                    <span class="cell-stack">
                      <span class="cell-primary">{formatSlugName(s.product)}</span>
                      <span class="cell-secondary">{orgLabels.get(s.org) ?? formatSlugName(s.org)}</span>
                    </span>
                  </td>
                  <td>
                    <button
                      type="button"
                      class="badge"
                      onClick={(e) => {
                        e.stopPropagation();
                        onFilterSource(s.source);
                      }}
                    >
                      {formatAgent(s.source)}
                    </button>
                  </td>
                  <td class="muted">{s.device_id}</td>
                  <td class="muted">{fmtSessionDate(s.started_at_ms)}</td>
                  <td class="num">{fmtNum(s.duration_active_ms / 3_600_000, 1)}h</td>
                  <td class="num">{fmtUsd(s.cost_usd)}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
        {hasMore && (
          <div class="table-footer">
            <span>
              Showing {fmtNum(rows.length)} of {fmtNum(total)}
            </span>
            <button
              type="button"
              class="btn btn-compact"
              disabled={loadingMore}
              onClick={onLoadMore}
            >
              {loadingMore ? "Loading…" : `Load more (${fmtNum(remaining)} remaining)`}
            </button>
          </div>
        )}
      </div>
    );
  }

  return (
    <div class="list-detail">
      <aside class="session-list-pane" aria-label="Session list">
        <div class="pane-list-head">
          <span class="pane-count">
            {fmtNum(total)} {total === 1 ? "session" : "sessions"}
          </span>
          <select
            class="pane-sort"
            aria-label="Sort sessions"
            value={sortKey}
            onChange={(e) => {
              const next = (e.target as HTMLSelectElement).value as SessionSortKey;
              onChangeSort(next, next === "project" || next === "agent" ? "asc" : "desc");
            }}
          >
            <option value="cost">Sort: Spend</option>
            <option value="recent">Sort: Recent</option>
            <option value="active">Sort: Active</option>
            <option value="agent">Sort: Agent</option>
            <option value="project">Sort: Project</option>
          </select>
        </div>
        <div
          ref={listRef}
          class="session-list-items"
          onScroll={(e) => setShowBackTop((e.currentTarget as HTMLDivElement).scrollTop > 320)}
          onKeyDown={handleListKeyDown}
        >
          {rows.map((s) => {
            const active = selectedKey === s.session_key;
            const dateLabel = fmtSessionDate(s.started_at_ms);
            return (
              <button
                type="button"
                key={s.session_key}
                class={active ? "session-item active" : "session-item"}
                aria-current={active ? "true" : undefined}
                onClick={() => onSelect(s.session_key)}
              >
                <div class="session-item-top">
                  <span class="session-item-title">{formatSlugName(s.product)}</span>
                  <span class="session-item-cost">{fmtUsd(s.cost_usd)}</span>
                </div>
                <div class="session-item-path">{orgLabels.get(s.org) ?? formatSlugName(s.org)}</div>
                <div class="session-item-meta">
                  <span
                    class="badge"
                    onClick={(e) => {
                      e.stopPropagation();
                      onFilterSource(s.source);
                    }}
                  >
                    {formatAgent(s.source)}
                  </span>
                  <span>
                    {s.device_id}
                    {dateLabel ? ` · ${dateLabel}` : ""} ·{" "}
                    {fmtNum(s.duration_active_ms / 3_600_000, 1)}h
                  </span>
                </div>
              </button>
            );
          })}
          {hasMore && (
            <div class="list-footer">
              <div ref={sentinelRef} class="scroll-sentinel" aria-hidden="true" />
              <div class="list-footer-row">
                <span>
                  Showing {fmtNum(rows.length)} of {fmtNum(total)}
                </span>
                {showBackTop && (
                  <button
                    type="button"
                    class="chip"
                    onClick={() => listRef.current?.scrollTo({ top: 0, behavior: "smooth" })}
                  >
                    Top
                  </button>
                )}
              </div>
              <button
                type="button"
                class="btn list-load-more"
                disabled={loadingMore}
                onClick={onLoadMore}
              >
                {loadingMore ? "Loading…" : `Load more (${fmtNum(remaining)} remaining)`}
              </button>
            </div>
          )}
          {!hasMore && rows.length > 15 && showBackTop && (
            <div class="list-footer">
              <div class="list-footer-row">
                <span>All {fmtNum(total)} loaded</span>
                <button
                  type="button"
                  class="chip"
                  onClick={() => listRef.current?.scrollTo({ top: 0, behavior: "smooth" })}
                >
                  Top
                </button>
              </div>
            </div>
          )}
        </div>
      </aside>

      <section class="session-detail-pane" aria-label="Session detail">
        {detailLoading && !detail ? (
          <div class="card empty-state">Loading session waterfall…</div>
        ) : detail ? (
          <SessionDetailPane
            detail={detail}
            sessionRow={selectedRow}
            orgLabels={orgLabels}
            loading={detailLoading}
            expanded={false}
            onExpand={() => onExpand(detail.session_key)}
            onClose={onDismissPane}
          />
        ) : (
          <div class="card empty-state">Select a session from the list to inspect its turns.</div>
        )}
      </section>
    </div>
  );
}

type BloatSortKey = "category" | "calls" | "injected_mb" | "attributed_bloat_usd";

function BloatView({
  tools,
  bloat,
  audit,
}: {
  tools: ToolsResp;
  bloat: BloatResp;
  audit: AuditResp;
}) {
  const [hoveredSeg, setHoveredSeg] = useState<BloatSegment | null>(null);
  const [pinnedSeg, setPinnedSeg] = useState<BloatSegment | null>(null);
  const [sortKey, setSortKey] = useState<BloatSortKey>("attributed_bloat_usd");
  const [sortDir, setSortDir] = useState<SortDir>("desc");
  const [expandedCat, setExpandedCat] = useState<string | null>(null);

  const denom = Math.max(bloat.total_cost_usd, 1e-9);
  const gPct = (bloat.direct_gen_usd / denom) * 100;
  const bPct = (bloat.baseline_ctx_usd / denom) * 100;
  const tPct = (bloat.attributed_tool_bloat_usd / denom) * 100;
  const activeSeg = hoveredSeg ?? pinnedSeg;

  const toolByCat = useMemo(() => {
    const map = new Map<string, ToolsResp["categories"][number]>();
    for (const c of tools.categories) map.set(c.category, c);
    return map;
  }, [tools.categories]);

  const handleSort = (col: BloatSortKey) => {
    const [k, d] = toggleSort(sortKey, sortDir, col, col === "category" ? "asc" : "desc");
    setSortKey(k);
    setSortDir(d);
  };

  const categories = useMemo(() => {
    const mul = sortDir === "asc" ? 1 : -1;
    return [...bloat.by_category].sort((a, b) => {
      if (sortKey === "category") return a.category.localeCompare(b.category) * mul;
      return (a[sortKey] - b[sortKey]) * mul;
    });
  }, [bloat.by_category, sortKey, sortDir]);

  const segments: { id: BloatSegment; label: string; usd: number; pct: number; color: string }[] = [
    { id: "gen", label: "Generation", usd: bloat.direct_gen_usd, pct: gPct, color: "var(--wc-chart-1)" },
    { id: "base", label: "Baseline context", usd: bloat.baseline_ctx_usd, pct: bPct, color: "var(--wc-chart-3)" },
    { id: "tool", label: "Tool bloat", usd: bloat.attributed_tool_bloat_usd, pct: tPct, color: "var(--wc-chart-2)" },
  ];

  return (
    <div class="section-stack">
      <div class="card">
        <div class="panel-head">
          <span class="panel-title-wrap">
            <h2 class="panel-title">Context cost</h2>
            <RichTooltip
              title="Context cost breakdown"
              body="Separates output token generation from baseline prompt context and repeated tool-output bloat carried across turns."
            />
          </span>
          <div class="panel-head-actions">
            <span class="badge ok">
              <IconCheck size={12} />
              <span>Reconciled</span>
            </span>
            <RichTooltip
              title="Conservation check"
              body={`Component shares sum to total analyzed spend within ${fmtUsd(Math.abs(bloat.conservation_delta_usd))}.`}
            />
          </div>
        </div>
        <div
          class={activeSeg ? "stack-bar has-active" : "stack-bar"}
          onMouseLeave={() => setHoveredSeg(null)}
        >
          {segments.map((seg) => (
            <button
              type="button"
              key={seg.id}
              class={activeSeg === seg.id ? "stack-seg active" : "stack-seg"}
              style={`width:${seg.pct}%; background:${seg.color};`}
              aria-label={`${seg.label}: ${fmtUsd(seg.usd)} (${seg.pct.toFixed(1)}%)`}
              onMouseEnter={() => setHoveredSeg(seg.id)}
              onClick={() => setPinnedSeg((prev) => (prev === seg.id ? null : seg.id))}
            />
          ))}
        </div>
        <div class="stack-axis" aria-hidden="true">
          <span>0%</span>
          <span>25%</span>
          <span>50%</span>
          <span>75%</span>
          <span>100%</span>
        </div>
        <div class="legend" onMouseLeave={() => setHoveredSeg(null)}>
          {segments.map((seg) => (
            <button
              type="button"
              key={seg.id}
              class={activeSeg === seg.id ? "legend-btn active" : "legend-btn"}
              aria-pressed={pinnedSeg === seg.id}
              onMouseEnter={() => setHoveredSeg(seg.id)}
              onClick={() => setPinnedSeg((prev) => (prev === seg.id ? null : seg.id))}
            >
              <span class="swatch" style={`background:${seg.color};`} />
              {seg.label}: <strong>{fmtUsd(seg.usd)}</strong> ({seg.pct.toFixed(1)}%)
            </button>
          ))}
        </div>
        <div class="muted" style="font-size:13px; margin-top:12px;">
          CI waits &amp; logs: <strong>{fmtUsd(tools.ci_waste_usd)}</strong> (
          {tools.ci_waste_share_pct.toFixed(1)}% of spend)
        </div>
      </div>

      <div class="two-col">
        <div class="card">
          <h2 class="panel-title">Bloat by tool</h2>
          <div class="table-wrap">
            <table>
              <thead>
                <tr>
                  <SortHeader
                    label="Category"
                    col="category"
                    sortKey={sortKey}
                    sortDir={sortDir}
                    onSort={handleSort}
                  />
                  <th>Share</th>
                  <SortHeader
                    label="Calls"
                    col="calls"
                    sortKey={sortKey}
                    sortDir={sortDir}
                    align="num"
                    onSort={handleSort}
                  />
                  <SortHeader
                    label="Payload"
                    col="injected_mb"
                    sortKey={sortKey}
                    sortDir={sortDir}
                    align="num"
                    onSort={handleSort}
                  />
                  <SortHeader
                    label="Bloat"
                    col="attributed_bloat_usd"
                    sortKey={sortKey}
                    sortDir={sortDir}
                    align="num"
                    tooltip={{
                      title: "Attributed tool bloat",
                      body: "Spend incurred by resending this tool category's output in subsequent turns until compaction.",
                    }}
                    onSort={handleSort}
                  />
                </tr>
              </thead>
              <tbody>
                {categories.map((c) => {
                  const open = expandedCat === c.category;
                  const meta = toolByCat.get(c.category);
                  const maxBloat = Math.max(...categories.map((x) => x.attributed_bloat_usd), 1);
                  const barPct = (c.attributed_bloat_usd / maxBloat) * 100;
                  return (
                    <>
                      <tr
                        key={c.category}
                        class={open ? "clickable row-expanded" : "clickable"}
                        tabIndex={0}
                        aria-expanded={open}
                        onClick={() => setExpandedCat((prev) => (prev === c.category ? null : c.category))}
                        onKeyDown={(e) => {
                          if (e.key === "Enter" || e.key === " ") {
                            e.preventDefault();
                            setExpandedCat((prev) => (prev === c.category ? null : c.category));
                          }
                        }}
                      >
                        <td>
                          <span class="cell-with-icon">
                            <IconChevronRight size={14} class={open ? "chev open" : "chev"} />
                            <span class="cell-primary">{formatCategory(c.category)}</span>
                          </span>
                        </td>
                        <td class="pareto-bar-cell">
                          <div class="meter">
                            <div
                              class="meter-fill chart-2"
                              style={`width: ${c.attributed_bloat_usd > 0 ? Math.max(1.5, barPct) : 0}%`}
                            />
                          </div>
                        </td>
                        <td class="num">{fmtNum(c.calls)}</td>
                        <td class="num">{fmtNum(c.injected_mb, 1)} MB</td>
                        <td class="num">{fmtUsd(c.attributed_bloat_usd)}</td>
                      </tr>
                      {open && (
                        <tr key={`${c.category}-detail`} class="detail-row">
                          <td colSpan={5}>
                            <div class="detail-strip">
                              <div class="detail-kv">
                                <span>Avg bloat / call</span>
                                <strong>{fmtUsd(c.avg_bloat_per_call_usd)}</strong>
                              </div>
                              <div class="detail-kv">
                                <span>Direct turn share</span>
                                <strong>
                                  {meta ? `${fmtUsd(meta.cost_usd)} (${meta.share_pct.toFixed(1)}%)` : "—"}
                                </strong>
                              </div>
                              <div class="detail-kv">
                                <span>Error rate</span>
                                <strong>{meta ? `${meta.error_rate_pct.toFixed(1)}%` : "—"}</strong>
                              </div>
                              <div class="detail-kv">
                                <span>Duration</span>
                                <strong>{meta ? `${fmtNum(meta.duration_hours, 1)}h` : "—"}</strong>
                              </div>
                              <div class="detail-kv">
                                <span>Image payload</span>
                                <strong>{meta ? `${fmtNum(meta.image_mb, 1)} MB` : "—"}</strong>
                              </div>
                            </div>
                          </td>
                        </tr>
                      )}
                    </>
                  );
                })}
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
                  <span class={`badge ${cls}`}>
                    {cls === "info" ? <IconInfo size={12} /> : <IconAlertTriangle size={12} />}
                    <span>{formatSeverity(f.severity)}</span>
                  </span>{" "}
                  <strong>{f.summary}</strong>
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

const EFFICIENCY_HALF_COST_USD = 5;

function efficiencyPct(costPerCommit: number | null): number {
  if (costPerCommit === null || !Number.isFinite(costPerCommit) || costPerCommit < 0) return 0;
  return (EFFICIENCY_HALF_COST_USD / (EFFICIENCY_HALF_COST_USD + costPerCommit)) * 100;
}

type RoiSortKey =
  | "repo_label"
  | "efficiency"
  | "spend_usd"
  | "commits"
  | "cost_per_commit"
  | "cost_per_100_loc";

function RoiView({
  roi,
  devices,
  orgLabels,
  onOpenRepo,
}: {
  roi: RoiResp;
  devices: DevicesResp;
  orgLabels: Map<string, string>;
  onOpenRepo: (repoLabel: string) => void;
}) {
  const [sortKey, setSortKey] = useState<RoiSortKey>("spend_usd");
  const [sortDir, setSortDir] = useState<SortDir>("desc");
  const [hoveredRepo, setHoveredRepo] = useState<string | null>(null);

  const handleSort = (col: RoiSortKey) => {
    const [k, d] = toggleSort(sortKey, sortDir, col, col === "repo_label" ? "asc" : "desc");
    setSortKey(k);
    setSortDir(d);
  };

  const rows = useMemo(() => {
    const mul = sortDir === "asc" ? 1 : -1;
    return [...roi.rows].sort((a, b) => {
      if (sortKey === "repo_label") return a.repo_label.localeCompare(b.repo_label) * mul;
      if (sortKey === "efficiency") {
        if (a.cost_per_commit === null && b.cost_per_commit === null) return 0;
        if (a.cost_per_commit === null) return 1;
        if (b.cost_per_commit === null) return -1;
        return (efficiencyPct(a.cost_per_commit) - efficiencyPct(b.cost_per_commit)) * mul;
      }
      const av = a[sortKey];
      const bv = b[sortKey];
      if (av === null && bv === null) return 0;
      if (av === null) return 1;
      if (bv === null) return -1;
      return (av - bv) * mul;
    });
  }, [roi.rows, sortKey, sortDir]);

  const { medianCpc, avgCpc } = useMemo(() => {
    const vals = rows
      .map((r) => r.cost_per_commit)
      .filter((v): v is number => v !== null && v > 0)
      .sort((a, b) => a - b);
    if (vals.length === 0) return { medianCpc: null, avgCpc: null };
    const mid = Math.floor(vals.length / 2);
    const med = vals.length % 2 === 1 ? vals[mid] : (vals[mid - 1] + vals[mid]) / 2;
    const avg = roi.total_commits > 0 ? roi.total_spend_usd / roi.total_commits : null;
    return { medianCpc: med, avgCpc: avg };
  }, [rows, roi.total_commits, roi.total_spend_usd]);

  return (
    <div class="section-stack">
      <div class="grid-kpi-3">
        <div class="card">
          <div class="kpi-label">
            <IconGitCommit size={14} />
            <span>Tracked repos</span>
          </div>
          <div class="kpi-value">{fmtNum(roi.repos_scanned)}</div>
          <div class="kpi-sub">{fmtNum(roi.total_commits)} commits</div>
        </div>
        <div class="card">
          <div class="kpi-label">
            <IconDollar size={14} />
            <span>Attributed spend</span>
            <RichTooltip
              title="Attributed spend"
              body="API-equivalent token spend from sessions matched to local git repositories and their linked worktrees."
            />
          </div>
          <div class="kpi-value">{fmtUsd(roi.total_spend_usd)}</div>
          <div class="kpi-sub">Matched git repos</div>
        </div>
        <div class="card">
          <div class="kpi-label">
            <IconGauge size={14} />
            <span>Median per commit</span>
            <RichTooltip
              title="Median spend per commit"
              body="Middle value of spend per commit across tracked repos. Less skewed by high-spend outlier repos than the overall average."
            />
          </div>
          <div class="kpi-value">{medianCpc !== null ? fmtUsd(medianCpc) : "—"}</div>
          <div class="kpi-sub">{avgCpc !== null ? `Avg ${fmtUsd(avgCpc)} / commit` : "No commits"}</div>
        </div>
      </div>

      {roi.rows.length === 0 ? (
        <div class="card empty-state">No local git repositories matched indexed session paths.</div>
      ) : (
        <>
          <RoiScatterChart
            rows={rows}
            hoveredRepo={hoveredRepo}
            onHover={setHoveredRepo}
            onSelect={onOpenRepo}
          />
          <div class="card">
            <h2 class="panel-title">Repositories</h2>
            <div class="table-wrap">
              <table>
                <thead>
                  <tr>
                    <SortHeader
                      label="Repository"
                      col="repo_label"
                      sortKey={sortKey}
                      sortDir={sortDir}
                      onSort={handleSort}
                    />
                    <SortHeader
                      label="Efficiency"
                      col="efficiency"
                      sortKey={sortKey}
                      sortDir={sortDir}
                      tooltip={{
                        title: "Commit efficiency",
                        body: "Fuller bars mean lower spend per commit (100% at $0, 50% at the $5/commit midpoint tick, 20% at $20/commit). Clay marks $10 or more per commit.",
                      }}
                      onSort={handleSort}
                    />
                    <SortHeader
                      label="Spend"
                      col="spend_usd"
                      sortKey={sortKey}
                      sortDir={sortDir}
                      align="num"
                      tooltip={{
                        title: "Attributed repository spend",
                        body: "API-equivalent token spend from sessions matched to this repo and its linked git worktrees.",
                      }}
                      onSort={handleSort}
                    />
                    <SortHeader
                      label="Commits"
                      col="commits"
                      sortKey={sortKey}
                      sortDir={sortDir}
                      align="num"
                      onSort={handleSort}
                    />
                    <SortHeader
                      label="Per commit"
                      col="cost_per_commit"
                      sortKey={sortKey}
                      sortDir={sortDir}
                      align="num"
                      tooltip={{
                        title: "Spend per git commit",
                        body: "Attributed repository spend divided by commits in the selected date window.",
                      }}
                      onSort={handleSort}
                    />
                    <SortHeader
                      label="Per 100 LOC"
                      col="cost_per_100_loc"
                      sortKey={sortKey}
                      sortDir={sortDir}
                      align="num"
                      tooltip={{
                        title: "Spend per 100 net lines",
                        body: "Attributed repository spend per 100 net lines changed across matched commits.",
                      }}
                      onSort={handleSort}
                    />
                  </tr>
                </thead>
                <tbody>
                  {rows.slice(0, 30).map((r) => {
                    const isCross = hoveredRepo === r.repo_label;
                    const effPct = efficiencyPct(r.cost_per_commit);
                    const isOutlier = (r.cost_per_commit ?? 0) >= 10;
                    const display = splitScopedLabel(r.repo_label, orgLabels);
                    return (
                      <tr
                        key={r.repo_label}
                        class={isCross ? "clickable row-cross-hover" : "clickable"}
                        tabIndex={0}
                        onMouseEnter={() => setHoveredRepo(r.repo_label)}
                        onMouseLeave={() => setHoveredRepo(null)}
                        onClick={() => onOpenRepo(r.repo_label)}
                        onKeyDown={(e) => {
                          if (e.key === "Enter" || e.key === " ") {
                            e.preventDefault();
                            onOpenRepo(r.repo_label);
                          }
                        }}
                      >
                        <td>
                          <span class="cell-with-icon">
                            <span class="cell-stack">
                              <span class="cell-primary">{display.primary}</span>
                              {display.secondary && (
                                <span class="cell-secondary">{display.secondary}</span>
                              )}
                            </span>
                            <IconChevronRight size={14} class="row-chev" />
                          </span>
                        </td>
                        <td class="inline-bar-cell">
                          <div
                            class="efficiency-meter"
                            title={
                              r.cost_per_commit !== null
                                ? `${Math.round(effPct)}% efficiency (${fmtUsd(r.cost_per_commit)}/commit; 50% at $5/commit)`
                                : "No commits in range"
                            }
                            aria-label={
                              r.cost_per_commit !== null
                                ? `${Math.round(effPct)}% efficiency at ${fmtUsd(r.cost_per_commit)} per commit`
                                : "No commits"
                            }
                          >
                            <div class="meter">
                              <div
                                class={isOutlier ? "meter-fill chart-2" : "meter-fill chart-1"}
                                style={`width: ${r.cost_per_commit !== null ? Math.max(2, effPct) : 0}%`}
                              />
                            </div>
                            <span class="meter-benchmark" aria-hidden="true" />
                          </div>
                        </td>
                        <td class="num">{fmtUsd(r.spend_usd)}</td>
                        <td class="num">{fmtNum(r.commits)}</td>
                        <td class="num">
                          {r.cost_per_commit !== null ? fmtUsd(r.cost_per_commit) : "—"}
                        </td>
                        <td class="num">
                          {r.cost_per_100_loc !== null ? fmtUsd(r.cost_per_100_loc) : "—"}
                        </td>
                      </tr>
                    );
                  })}
                </tbody>
              </table>
            </div>
          </div>
        </>
      )}

      <div class="card">
        <h2 class="panel-title">Devices</h2>
        <p class="muted device-line" style="font-size:14px;">
          <IconLaptop size={15} />
          <span>Local device:</span>
          <strong class="mono">{devices.local_device}</strong>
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

function SessionDetailPane({
  detail,
  sessionRow,
  orgLabels,
  loading,
  expanded,
  onExpand,
  onClose,
}: {
  detail: SessionDetailResp;
  sessionRow: SessionRow | null;
  orgLabels: Map<string, string>;
  loading: boolean;
  expanded: boolean;
  onExpand: () => void;
  onClose: () => void;
}) {
  const [mode, setMode] = useState<DrawerMode>("timeline");
  const [expandedTurnId, setExpandedTurnId] = useState<string | null>(null);
  const [selectedTurnIdx, setSelectedTurnIdx] = useState<number | null>(null);

  useEffect(() => {
    setExpandedTurnId(null);
    setSelectedTurnIdx(null);
  }, [detail.session_key]);

  const toolsByTurn = useMemo(() => {
    const map = new Map<string, SessionDetailResp["tool_calls"]>();
    for (const tc of detail.tool_calls) {
      const list = map.get(tc.turn_id);
      if (list) list.push(tc);
      else map.set(tc.turn_id, [tc]);
    }
    return map;
  }, [detail.tool_calls]);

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
    if (selectedTurnIdx !== null && !chosen.has(selectedTurnIdx) && selectedTurnIdx < entries.length) {
      chosen.add(selectedTurnIdx);
    }
    return Array.from(chosen)
      .sort((a, b) => a - b)
      .slice(0, 121)
      .map((idx) => entries[idx]);
  }, [analysis, mode, selectedTurnIdx]);

  const visibleMaxCtx = useMemo(
    () => Math.max(...displayed.map((d) => d.ctx), 1),
    [displayed],
  );

  return (
    <div class="detail-stack" style={loading ? "opacity:0.65; transition:opacity 160ms;" : undefined}>
      <div class="card">
        <div class="detail-header">
          <div class="detail-header-main">
            <h2 class="panel-title">
              {sessionRow ? formatSlugName(sessionRow.product) : "Session"}
            </h2>
            <div class="session-meta-row">
              {sessionRow && <span>{orgLabels.get(sessionRow.org) ?? formatSlugName(sessionRow.org)}</span>}
              {sessionRow && <span class="badge">{formatAgent(sessionRow.source)}</span>}
              {sessionRow && <span>{sessionRow.device_id}</span>}
              <span class="badge mono" title={detail.session_key}>
                {shortSessionId(detail.session_key)}
              </span>
            </div>
          </div>
          {!expanded && (
            <div class="detail-header-actions">
              <button
                class="icon-btn"
                type="button"
                aria-label="Expand session"
                title="Expand to full view"
                onClick={onExpand}
              >
                <IconMaximize size={16} />
              </button>
              <button
                class="icon-btn"
                type="button"
                aria-label="Close panel"
                title="Hide detail panel"
                onClick={onClose}
              >
                <IconX size={16} />
              </button>
            </div>
          )}
        </div>

        <div class="detail-metrics-row">
          <div>
            <div class="detail-stat-label">Turns</div>
            <div class="detail-stat-value">{fmtNum(detail.turns.length)}</div>
          </div>
          <div>
            <div class="detail-stat-label">Peak context</div>
            <div class="detail-stat-value">{fmtTok(analysis.peakCtx)}</div>
          </div>
          <div>
            <div class="detail-stat-label">Compactions</div>
            <div class="detail-stat-value">{fmtNum(analysis.compactions)}</div>
          </div>
          <div>
            <div class="detail-stat-label">Tool calls</div>
            <div class="detail-stat-value">{fmtNum(detail.tool_calls.length)}</div>
          </div>
        </div>
      </div>

      <ContextSawtoothChart
        entries={analysis.entries.map((e) => ({
          idx: e.idx,
          turnId: e.turn.turn_id,
          model: e.turn.model,
          ctx: e.ctx,
          costUsd: e.turn.cost_usd,
          compacted: e.compacted,
        }))}
        height={expanded ? 185 : 150}
        onSelectTurn={(idx) => {
          setMode("timeline");
          setSelectedTurnIdx(idx);
          const turn = analysis.entries[idx]?.turn;
          if (turn && (toolsByTurn.get(turn.turn_id)?.length ?? 0) > 0) {
            setExpandedTurnId(turn.turn_id);
          }
        }}
      />

      <div class="card">
        <div class="panel-head">
          <div class="panel-head-actions">
            <h2 class="panel-title">Turns</h2>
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
          </div>
          <span class="panel-meta">
            {fmtNum(displayed.length)} of {fmtNum(detail.turns.length)}
          </span>
        </div>

        <div class="table-wrap">
          <table>
            <thead>
              <tr>
                <th class="num">#</th>
                <th>Model</th>
                <th>
                  <span class="th-inner">
                    <span>Context</span>
                    <RichTooltip
                      title="Context window"
                      body={`Prompt tokens sent per turn, scaled up to ${fmtTok(visibleMaxCtx)} across the visible turns.`}
                    />
                  </span>
                </th>
                <th class="num">Spend</th>
              </tr>
            </thead>
          <tbody>
            {displayed.map(({ idx, turn, ctx, compacted }) => {
              const calls = toolsByTurn.get(turn.turn_id) ?? [];
              const expandable = calls.length > 0;
              const open = expandable && expandedTurnId === turn.turn_id;
              const rowClass = `${compacted ? "row-compact" : ""}${expandable ? " clickable" : ""}${open ? " row-expanded" : ""}${selectedTurnIdx === idx ? " row-selected-turn" : ""}`.trim();
              return (
                <>
                  <tr
                    key={`${turn.turn_id}-${idx}`}
                    class={rowClass || undefined}
                    tabIndex={expandable ? 0 : undefined}
                    aria-expanded={expandable ? open : undefined}
                    onClick={
                      expandable
                        ? () => setExpandedTurnId((prev) => (prev === turn.turn_id ? null : turn.turn_id))
                        : undefined
                    }
                    onKeyDown={
                      expandable
                        ? (e) => {
                            if (e.key === "Enter" || e.key === " ") {
                              e.preventDefault();
                              setExpandedTurnId((prev) =>
                                prev === turn.turn_id ? null : turn.turn_id,
                              );
                            }
                          }
                        : undefined
                    }
                  >
                    <td class="num muted">{fmtNum(idx + 1)}</td>
                    <td class="mono">
                      <span class="cell-with-icon">
                        {expandable && (
                          <IconChevronRight size={14} class={open ? "chev open" : "chev"} />
                        )}
                        <span>
                          {turn.model}{" "}
                          {compacted && <span class="badge warning">compact</span>}{" "}
                          {expandable && (
                            <span class="badge">
                              {calls.length} {calls.length === 1 ? "tool" : "tools"}
                            </span>
                          )}
                        </span>
                      </span>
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
                  {open && (
                    <tr key={`${turn.turn_id}-${idx}-tools`} class="detail-row">
                      <td colSpan={4}>
                        <div class="tool-call-list">
                          {calls.map((tc) => (
                            <div class="tool-call-item" key={tc.call_id}>
                              <span class="mono">
                                <strong>{tc.tool_name}</strong>{" "}
                                <span class="muted">· {formatCategory(tc.category)}</span>
                              </span>
                              <span class="muted">
                                {fmtBytes(tc.output_bytes)}
                                {tc.image_bytes > 0 ? ` + ${fmtBytes(tc.image_bytes)} img` : ""}
                              </span>
                              <span class="muted">{fmtMs(tc.duration_ms)}</span>
                              <span>
                                {tc.is_error && <span class="badge critical">error</span>}
                              </span>
                            </div>
                          ))}
                        </div>
                      </td>
                    </tr>
                  )}
                </>
              );
            })}
            </tbody>
          </table>
        </div>
      </div>
    </div>
  );
}
