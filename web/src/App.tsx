import type { FunctionComponent } from "preact";
import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "preact/hooks";
import { fmtLongDate, fmtShortDate } from "./charts";
import type { SortDir } from "./components/TableControls";
import {
  RANGE_PRESETS,
  SessionSortKey,
  TAB_TITLES,
  Tab,
  dateDaysAgo,
  useTabData,
} from "./hooks/useTabData";
import {
  IconBarChart,
  IconFolder,
  IconGitCommit,
  IconLayers,
  IconMenu,
  IconRefresh,
  IconSearch,
  IconTerminal,
  IconX,
} from "./icons";
import { OverviewView } from "./views/OverviewView";

const TAB_HASHES: Record<Tab, string> = {
  overview: "#/",
  projects: "#/projects",
  sessions: "#/sessions",
  bloat: "#/context",
  roi: "#/outcomes",
};

function tabFromHash(hash: string): Tab {
  if (hash.startsWith("#/sessions")) return "sessions";
  if (hash === "#/spend-map") return "projects";
  const found = (Object.keys(TAB_HASHES) as Tab[]).find((t) => TAB_HASHES[t] === hash);
  return found ?? "overview";
}

/** Loads a page's code the first time the page opens, so the first screen stays small. */
function lazyView<P extends object>(load: () => Promise<FunctionComponent<P>>) {
  let loaded: FunctionComponent<P> | null = null;
  return function LazyView(props: P) {
    const [, setReady] = useState(loaded !== null);
    useEffect(() => {
      if (!loaded) {
        void load().then((view) => {
          loaded = view;
          setReady(true);
        });
      }
    }, []);
    const View = loaded;
    return View ? <View {...props} /> : null;
  };
}

const BloatView = lazyView(() => import("./views/BloatView").then((m) => m.BloatView));
const ProjectsView = lazyView(() => import("./views/ProjectsView").then((m) => m.ProjectsView));
const RoiView = lazyView(() => import("./views/RoiView").then((m) => m.RoiView));
const SessionsView = lazyView(() => import("./views/SessionsView").then((m) => m.SessionsView));

function dataLevelIsDrillable(level: string): boolean {
  return level === "org" || level === "product";
}

function escapeTomlString(value: string): string {
  return value
    .replace(/\\/g, "\\\\")
    .replace(/"/g, '\\"')
    .replace(/\n/g, "\\n")
    .replace(/\r/g, "\\r")
    .replace(/\t/g, "\\t");
}

export function App() {
  const [tab, setTab] = useState<Tab>(() => tabFromHash(window.location.hash));
  const [source, setSource] = useState("");
  const [since, setSince] = useState("");
  const [until, setUntil] = useState("");
  const [level, setLevel] = useState<"org" | "product" | "repo">("org");
  const [projectScope, setProjectScope] = useState<string | null>(null);
  const [search, setSearch] = useState("");
  const [debouncedSearch, setDebouncedSearch] = useState("");
  const [sessionOrg, setSessionOrg] = useState("");
  const [sessionSort, setSessionSort] = useState<SessionSortKey>("cost");
  const [sessionDir, setSessionDir] = useState<SortDir>("desc");
  const [detailExpanded, setDetailExpanded] = useState(false);
  const [paneDismissed, setPaneDismissed] = useState(false);
  const [spendMapImmersive, setSpendMapImmersive] = useState(false);
  const [immersiveReturnTab, setImmersiveReturnTab] = useState<Tab>("projects");
  const [copiedPath, setCopiedPath] = useState<string | null>(null);
  const [scrolled, setScrolled] = useState(false);
  const copyTimerRef = useRef<number | null>(null);

  const qs = useMemo(() => {
    const p = new URLSearchParams();
    if (source) p.set("source", source);
    if (since) p.set("since", since);
    if (until) p.set("until", until);
    const s = p.toString();
    return s ? `?${s}` : "";
  }, [source, since, until]);

  useEffect(() => {
    const trimmed = search.trim();
    if (!trimmed) {
      setDebouncedSearch("");
      return;
    }
    const timer = window.setTimeout(() => setDebouncedSearch(trimmed), 220);
    return () => window.clearTimeout(timer);
  }, [search]);

  useEffect(() => {
    const syncScroll = () => setScrolled(window.scrollY > 4);
    syncScroll();
    window.addEventListener("scroll", syncScroll, { passive: true });
    return () => window.removeEventListener("scroll", syncScroll);
  }, []);

  useEffect(() => {
    return () => {
      if (copyTimerRef.current !== null) {
        window.clearTimeout(copyTimerRef.current);
      }
    };
  }, []);

  const data = useTabData({
    tab,
    qs,
    source,
    since,
    until,
    level,
    sessionOrg,
    debouncedSearch,
    sessionSort,
    sessionDir,
  });

  function selectSession(key: string, expand = false) {
    setPaneDismissed(false);
    if (expand) {
      setDetailExpanded(true);
      window.location.hash = `#/sessions/${encodeURIComponent(key)}`;
    }
    if (key !== data.selectedKey || !data.detail) {
      void data.loadSessionDetail(key);
    }
  }

  function expandSession(key: string) {
    setPaneDismissed(false);
    setDetailExpanded(true);
    window.location.hash = `#/sessions/${encodeURIComponent(key)}`;
    if (key !== data.selectedKey || !data.detail) {
      void data.loadSessionDetail(key);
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
        void data.loadSessionDetail(key);
      } else if (hash === "#/spend-map") {
        setDetailExpanded(false);
        setTab("projects");
        setSpendMapImmersive(true);
      } else {
        setDetailExpanded(false);
        setSpendMapImmersive(false);
        setTab(tabFromHash(hash));
      }
    };
    syncFromHash();
    window.addEventListener("hashchange", syncFromHash);
    return () => window.removeEventListener("hashchange", syncFromHash);
  }, [data.loadSessionDetail]);

  useEffect(() => {
    document.title = `${TAB_TITLES[tab]} · burnlog`;
    const hash = window.location.hash;
    if (tabFromHash(hash) !== tab) {
      window.history.replaceState(null, "", TAB_HASHES[tab]);
    }
  }, [tab]);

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
    const escapedPath = escapeTomlString(path);
    const snippet = `[[repos]]\norg = "your-org"\nproduct = "your-product"\nrepo = "your-repo"\npaths = ["${escapedPath}"]\n`;
    void navigator.clipboard?.writeText(snippet);
    setCopiedPath(path);
    if (copyTimerRef.current !== null) {
      window.clearTimeout(copyTimerRef.current);
    }
    copyTimerRef.current = window.setTimeout(() => {
      copyTimerRef.current = null;
      setCopiedPath(null);
    }, 1800);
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
    if (tab !== "sessions" || data.loading || paneDismissed || detailExpanded) return;
    if (data.sessions.length === 0) return;
    const stillVisible =
      data.selectedKey && data.sessions.some((s) => s.session_key === data.selectedKey);
    if (!stillVisible) {
      void data.loadSessionDetail(data.sessions[0].session_key);
    }
  }, [
    tab,
    data.loading,
    paneDismissed,
    detailExpanded,
    data.sessions,
    data.selectedKey,
    data.loadSessionDetail,
  ]);

  const [menuOpen, setMenuOpen] = useState(false);
  const menuRef = useRef<HTMLDivElement>(null);
  const menuButtonRef = useRef<HTMLButtonElement>(null);
  // A layout effect, so Escape pressed right after opening is not missed.
  useLayoutEffect(() => {
    if (!menuOpen) return;
    const closeOutside = (e: Event) => {
      if (!menuRef.current?.contains(e.target as Node)) setMenuOpen(false);
    };
    const closeOnEscape = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      setMenuOpen(false);
      menuButtonRef.current?.focus();
    };
    document.addEventListener("pointerdown", closeOutside);
    document.addEventListener("focusin", closeOutside);
    document.addEventListener("keydown", closeOnEscape);
    return () => {
      document.removeEventListener("pointerdown", closeOutside);
      document.removeEventListener("focusin", closeOutside);
      document.removeEventListener("keydown", closeOnEscape);
    };
  }, [menuOpen]);

  const selectedSessionRow = useMemo(
    () => data.sessions.find((s) => s.session_key === data.selectedKey) ?? null,
    [data.sessions, data.selectedKey],
  );

  return (
    <div class={spendMapImmersive ? "app-root is-immersive" : "app-root"}>
      <header class={scrolled ? "topbar is-scrolled" : "topbar"}>
        <div class="topbar-inner">
          <div class="brand">
            <h1>burnlog</h1>
          </div>
          <div class="nav-wrap" ref={menuRef}>
            <button
              ref={menuButtonRef}
              class="btn menu-btn"
              type="button"
              aria-label="Menu"
              aria-expanded={menuOpen}
              aria-controls="primary-nav"
              onClick={() => setMenuOpen((open) => !open)}
            >
              {menuOpen ? <IconX size={18} /> : <IconMenu size={18} />}
            </button>
            <nav
              id="primary-nav"
              class={menuOpen ? "nav is-open" : "nav"}
              aria-label="Primary"
            >
              {(
                [
                  ["overview", "Overview", <IconBarChart size={15} />],
                  ["projects", "Projects", <IconFolder size={15} />],
                  ["sessions", "Sessions", <IconTerminal size={15} />],
                  ["bloat", "Context & Tools", <IconLayers size={15} />],
                  ["roi", "Outcomes & Devices", <IconGitCommit size={15} />],
                ] as const
              ).map(([id, label, icon]) => (
                <a
                  key={id}
                  href={TAB_HASHES[id]}
                  class={tab === id ? "active" : ""}
                  aria-current={tab === id ? "page" : undefined}
                  onClick={() => {
                    if (id === "sessions") setDetailExpanded(false);
                    setTab(id);
                    if (menuOpen) {
                      setMenuOpen(false);
                      menuButtonRef.current?.focus();
                    }
                  }}
                >
                  {icon}
                  <span>{label}</span>
                </a>
              ))}
            </nav>
          </div>
          <div class="actions">
            <button
              class="btn"
              type="button"
              aria-label="Refresh index"
              title="Refresh index"
              disabled={data.refreshing}
              onClick={data.handleRefresh}
            >
              <IconRefresh size={15} />
              <span class="btn-label">{data.refreshing ? "Indexing…" : "Refresh index"}</span>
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
              aria-label="Filter by harness"
              value={source}
              onChange={(e) => setSource((e.target as HTMLSelectElement).value)}
            >
              <option value="">All harnesses</option>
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
                {data.orgLabels.size > 0 && (
                  <select
                    aria-label="Filter by organization"
                    value={sessionOrg}
                    onChange={(e) => setSessionOrg((e.target as HTMLSelectElement).value)}
                  >
                    <option value="">All orgs</option>
                    {Array.from(data.orgLabels.entries()).map(([key, label]) => (
                      <option key={key} value={key}>
                        {label}
                      </option>
                    ))}
                  </select>
                )}
              </>
            )}
          </div>
          {tab === "sessions" && (
            <div class="search-wrap view-search">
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
          )}
        </div>

        {data.error && (
          <div class="card card-error">
            <span class="badge critical">error</span> {data.error}
          </div>
        )}

        {data.loading && (
          <div class="card empty-state" style="padding:20px; margin-bottom:16px;">
            Loading {tab} data…
          </div>
        )}

        {tab === "overview" && data.summary && !data.loading && (
          <OverviewView
            data={data.summary}
            orgs={data.overviewOrgs}
            products={data.overviewProducts}
            insights={data.insights}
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
        {tab === "projects" && data.projects && !data.loading && (
          <ProjectsView
            data={data.projects}
            tree={data.projectTree}
            insights={data.insights}
            labels={data.labels}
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
              if (dataLevelIsDrillable(data.projects!.level)) {
                setProjectScope(`${rowKey}/`);
                setLevel(data.projects!.level === "org" ? "product" : "repo");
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
        {tab === "sessions" && !data.loading && (
          <SessionsView
            rows={data.sessions}
            total={data.sessionsTotal}
            hasMore={data.sessionsHasMore}
            loadingMore={data.sessionsLoadingMore}
            insights={data.insights}
            sortKey={sessionSort}
            sortDir={sessionDir}
            orgLabels={data.orgLabels}
            selectedKey={data.selectedKey}
            selectedRow={selectedSessionRow}
            detail={data.detail}
            detailLoading={data.detailLoading}
            detailError={data.detailError}
            expanded={detailExpanded}
            paneDismissed={paneDismissed}
            onChangeSort={(k, d) => {
              setSessionSort(k);
              setSessionDir(d);
            }}
            onLoadMore={data.loadMoreSessions}
            onSelect={(key) => selectSession(key)}
            onExpand={(key) => expandSession(key)}
            onDock={dockSession}
            onDismissPane={dismissPane}
            onFilterSource={(name) => setSource((prev) => (prev === name ? "" : name))}
          />
        )}
        {tab === "bloat" && data.tools && data.bloat && !data.loading && (
          <BloatView
            tools={data.tools}
            bloat={data.bloat}
            audit={data.audit}
            insights={data.insights}
          />
        )}
        {tab === "roi" && data.roi && data.devices && !data.loading && (
          <RoiView
            roi={data.roi}
            devices={data.devices}
            insights={data.insights}
            outcomes={data.outcomes}
            orgLabels={data.orgLabels}
            syncingPrs={data.syncingPrs}
            onSyncPrs={data.syncRoiPrs}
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
