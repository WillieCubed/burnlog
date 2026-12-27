import { useCallback, useEffect, useRef, useState } from "preact/hooks";
import {
  AuditResp,
  BloatResp,
  DevicesResp,
  InsightsResp,
  LabelsResp,
  OutcomesResp,
  ProjectsResp,
  ProjectsTreeResp,
  RoiResp,
  SessionDetailResp,
  SessionRow,
  SessionsPageResp,
  SummaryResp,
  ToolsResp,
  getJson,
  isAbortError,
} from "../api";
import type { SortDir } from "../components/TableControls";
import { formatSlugName } from "../ui";

export type Tab = "overview" | "projects" | "sessions" | "bloat" | "roi";
export type SessionSortKey = "cost" | "recent" | "active" | "agent" | "project";

export interface ProjectTree {
  qs: string;
  org: ProjectsResp;
  product: ProjectsResp;
  repo: ProjectsResp;
}

export const TAB_TITLES: Record<Tab, string> = {
  overview: "Overview",
  projects: "Projects",
  sessions: "Sessions",
  bloat: "Context & Tools",
  roi: "Outcomes & Devices",
};

export const RANGE_PRESETS: { label: string; days: number | null }[] = [
  { label: "7d", days: 7 },
  { label: "30d", days: 30 },
  { label: "90d", days: 90 },
  { label: "All", days: null },
];

const DAY_MS = 86_400_000;

export function dateDaysAgo(days: number): string {
  const now = new Date();
  const utcToday = Date.UTC(now.getUTCFullYear(), now.getUTCMonth(), now.getUTCDate());
  const d = new Date(utcToday - (days - 1) * DAY_MS);
  const y = d.getUTCFullYear();
  const m = String(d.getUTCMonth() + 1).padStart(2, "0");
  const day = String(d.getUTCDate()).padStart(2, "0");
  return `${y}-${m}-${day}`;
}

interface UseTabDataParams {
  tab: Tab;
  qs: string;
  source: string;
  since: string;
  until: string;
  level: "org" | "product" | "repo";
  sessionOrg: string;
  debouncedSearch: string;
  sessionSort: SessionSortKey;
  sessionDir: SortDir;
}

export function useTabData({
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
}: UseTabDataParams) {
  const [refreshing, setRefreshing] = useState(false);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const [summary, setSummary] = useState<SummaryResp | null>(null);
  const [overviewOrgs, setOverviewOrgs] = useState<ProjectsResp | null>(null);
  const [overviewProducts, setOverviewProducts] = useState<ProjectsResp | null>(null);
  const [orgLabels, setOrgLabels] = useState<Map<string, string>>(() => new Map());
  const [projects, setProjects] = useState<ProjectsResp | null>(null);
  const [projectTree, setProjectTree] = useState<ProjectTree | null>(null);

  const [sessions, setSessions] = useState<SessionRow[]>([]);
  const [sessionsTotal, setSessionsTotal] = useState(0);
  const [sessionsHasMore, setSessionsHasMore] = useState(false);
  const [sessionsLoadingMore, setSessionsLoadingMore] = useState(false);

  const [selectedKey, setSelectedKey] = useState<string | null>(null);
  const [detail, setDetail] = useState<SessionDetailResp | null>(null);
  const [detailLoading, setDetailLoading] = useState(false);
  const [detailError, setDetailError] = useState<string | null>(null);

  const [tools, setTools] = useState<ToolsResp | null>(null);
  const [bloat, setBloat] = useState<BloatResp | null>(null);
  const [audit, setAudit] = useState<AuditResp | null>(null);
  const [roi, setRoi] = useState<RoiResp | null>(null);
  const [devices, setDevices] = useState<DevicesResp | null>(null);
  const [insightsState, setInsightsState] = useState<{ qs: string; data: InsightsResp } | null>(
    null,
  );
  const [outcomes, setOutcomes] = useState<OutcomesResp | null>(null);
  const [labelsState, setLabelsState] = useState<{ qs: string; data: LabelsResp } | null>(null);
  const [syncingPrs, setSyncingPrs] = useState(false);

  const reqIdRef = useRef(0);
  const tabAbortRef = useRef<AbortController | null>(null);
  const loadMoreAbortRef = useRef<AbortController | null>(null);
  const detailReqIdRef = useRef(0);
  const detailAbortRef = useRef<AbortController | null>(null);
  const prReqIdRef = useRef(0);
  const prAbortRef = useRef<AbortController | null>(null);
  const qsRef = useRef(qs);
  qsRef.current = qs;

  const insights = insightsState && insightsState.qs === qs ? insightsState.data : null;
  const labels = labelsState && labelsState.qs === qs ? labelsState.data : null;

  const orgLabelsSizeRef = useRef(orgLabels.size);
  orgLabelsSizeRef.current = orgLabels.size;

  const recordOrgLabels = useCallback((orgsResp: ProjectsResp) => {
    setOrgLabels((prev) => {
      const next = new Map(prev);
      for (const o of orgsResp.rows) next.set(o.key, formatSlugName(o.label));
      return next;
    });
  }, []);

  const buildSessionsUrl = useCallback(
    (offset: number, qOverride?: string): string => {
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
    },
    [source, since, until, sessionOrg, debouncedSearch, sessionSort, sessionDir],
  );

  const abortInFlight = useCallback(() => {
    tabAbortRef.current?.abort();
    tabAbortRef.current = null;
    loadMoreAbortRef.current?.abort();
    loadMoreAbortRef.current = null;
    setSessionsLoadingMore(false);
  }, []);

  const abortPrSync = useCallback(() => {
    prAbortRef.current?.abort();
    prAbortRef.current = null;
    prReqIdRef.current += 1;
    setSyncingPrs(false);
  }, []);

  const loadTab = useCallback(
    async (active: Tab, force = false) => {
      if (active === "projects" && !force && projectTree && projectTree.qs === qs) {
        setProjects(projectTree[level]);
        const needInsights = !insightsState || insightsState.qs !== qs;
        const needLabels = !labelsState || labelsState.qs !== qs;
        if (!needInsights && !needLabels) {
          setLoading(false);
          setError(null);
          return;
        }
        abortInFlight();
        const controller = new AbortController();
        tabAbortRef.current = controller;
        const reqId = ++reqIdRef.current;
        setLoading(false);
        setError(null);
        try {
          const [ins, lbl] = await Promise.all([
            needInsights
              ? getJson<InsightsResp>(`/api/v1/insights${qs}`, controller.signal)
              : Promise.resolve(null),
            needLabels
              ? getJson<LabelsResp>(`/api/v1/labels${qs}`, controller.signal)
              : Promise.resolve(null),
          ]);
          if (reqId === reqIdRef.current && !controller.signal.aborted) {
            if (ins) setInsightsState({ qs, data: ins });
            if (lbl) setLabelsState({ qs, data: lbl });
          }
        } catch (e) {
          if (!isAbortError(e) && reqId === reqIdRef.current) {
            setError(e instanceof Error ? e.message : String(e));
          }
        }
        return;
      }

      abortInFlight();
      const controller = new AbortController();
      tabAbortRef.current = controller;
      const reqId = ++reqIdRef.current;
      setLoading(true);
      setError(null);

      try {
        if (active === "overview") {
          const [res, tree, ins] = await Promise.all([
            getJson<SummaryResp>(`/api/v1/summary${qs}`, controller.signal),
            getJson<ProjectsTreeResp>(`/api/v1/projects/tree${qs}`, controller.signal),
            getJson<InsightsResp>(`/api/v1/insights${qs}`, controller.signal),
          ]);
          if (reqId === reqIdRef.current && !controller.signal.aborted) {
            setSummary(res);
            setOverviewOrgs(tree.org);
            setOverviewProducts(tree.product);
            setProjectTree({ qs, ...tree });
            setInsightsState({ qs, data: ins });
            recordOrgLabels(tree.org);
          }
        } else if (active === "projects") {
          const [tree, ins, lbl] = await Promise.all([
            getJson<ProjectsTreeResp>(`/api/v1/projects/tree${qs}`, controller.signal),
            getJson<InsightsResp>(`/api/v1/insights${qs}`, controller.signal),
            getJson<LabelsResp>(`/api/v1/labels${qs}`, controller.signal),
          ]);
          if (reqId === reqIdRef.current && !controller.signal.aborted) {
            const nextTree: ProjectTree = { qs, ...tree };
            setProjectTree(nextTree);
            setProjects(nextTree[level]);
            setInsightsState({ qs, data: ins });
            setLabelsState({ qs, data: lbl });
            recordOrgLabels(tree.org);
          }
        } else if (active === "sessions") {
          const sep = qs ? "&" : "?";
          const [page, orgs, ins] = await Promise.all([
            getJson<SessionsPageResp>(buildSessionsUrl(0), controller.signal),
            orgLabelsSizeRef.current === 0
              ? getJson<ProjectsResp>(`/api/v1/projects${qs}${sep}level=org`, controller.signal)
              : Promise.resolve(null),
            getJson<InsightsResp>(`/api/v1/insights${qs}`, controller.signal),
          ]);
          if (reqId === reqIdRef.current && !controller.signal.aborted) {
            setSessions(page.rows);
            setSessionsTotal(page.total);
            setSessionsHasMore(page.has_more);
            setInsightsState({ qs, data: ins });
            if (orgs) recordOrgLabels(orgs);
          }
        } else if (active === "bloat") {
          // The audit reads log folders and takes seconds, so the page does not wait for it.
          const audited = getJson<AuditResp>("/api/v1/audit", controller.signal).then((a) => {
            if (reqId === reqIdRef.current && !controller.signal.aborted) setAudit(a);
          });
          const [t, b, ins] = await Promise.all([
            getJson<ToolsResp>(`/api/v1/tools${qs}`, controller.signal),
            getJson<BloatResp>(`/api/v1/bloat${qs}`, controller.signal),
            getJson<InsightsResp>(`/api/v1/insights${qs}`, controller.signal),
          ]);
          if (reqId === reqIdRef.current && !controller.signal.aborted) {
            setTools(t);
            setBloat(b);
            setInsightsState({ qs, data: ins });
            setLoading(false);
          }
          await audited;
        } else if (active === "roi") {
          const sep = qs ? "&" : "?";
          const [r, d, orgs, ins, out] = await Promise.all([
            getJson<RoiResp>(`/api/v1/roi${qs}`, controller.signal),
            getJson<DevicesResp>("/api/v1/devices", controller.signal),
            orgLabelsSizeRef.current === 0
              ? getJson<ProjectsResp>(`/api/v1/projects${qs}${sep}level=org`, controller.signal)
              : Promise.resolve(null),
            getJson<InsightsResp>(`/api/v1/insights${qs}`, controller.signal),
            getJson<OutcomesResp>(`/api/v1/outcomes${qs}`, controller.signal),
          ]);
          if (reqId === reqIdRef.current && !controller.signal.aborted) {
            setRoi(r);
            setDevices(d);
            setInsightsState({ qs, data: ins });
            setOutcomes(out);
            if (orgs) recordOrgLabels(orgs);
          }
        }
      } catch (e) {
        if (!isAbortError(e) && reqId === reqIdRef.current) {
          setError(e instanceof Error ? e.message : String(e));
        }
      } finally {
        if (reqId === reqIdRef.current && !controller.signal.aborted) {
          setLoading(false);
        }
      }
    },
    [abortInFlight, buildSessionsUrl, insightsState, labelsState, level, projectTree, qs, recordOrgLabels],
  );

  // Scoped per-tab fetch effects avoid refetching unrelated tabs when session filters or level change.
  useEffect(() => {
    if (tab !== "overview") return;
    void loadTab("overview");
    return () => abortInFlight();
  }, [tab, qs]);

  useEffect(() => {
    if (tab !== "projects") return;
    void loadTab("projects");
    return () => abortInFlight();
  }, [tab, qs]);

  useEffect(() => {
    if (tab !== "projects") return;
    if (projectTree && projectTree.qs === qs) {
      setProjects(projectTree[level]);
    }
  }, [tab, level, projectTree, qs]);

  useEffect(() => {
    if (tab !== "sessions") return;
    void loadTab("sessions");
    return () => abortInFlight();
  }, [tab, qs, sessionOrg, debouncedSearch, sessionSort, sessionDir]);

  useEffect(() => {
    if (tab !== "bloat") return;
    void loadTab("bloat");
    return () => abortInFlight();
  }, [tab, qs]);

  useEffect(() => {
    if (tab !== "roi") return;
    void loadTab("roi");
    return () => {
      abortInFlight();
      abortPrSync();
    };
  }, [tab, qs]);

  useEffect(() => {
    return () => {
      abortInFlight();
      abortPrSync();
      detailAbortRef.current?.abort();
    };
  }, [abortInFlight, abortPrSync]);

  const loadMoreSessions = useCallback(async () => {
    if (sessionsLoadingMore || !sessionsHasMore) return;
    loadMoreAbortRef.current?.abort();
    const controller = new AbortController();
    loadMoreAbortRef.current = controller;
    const reqId = reqIdRef.current;
    setSessionsLoadingMore(true);
    try {
      const page = await getJson<SessionsPageResp>(
        buildSessionsUrl(sessions.length),
        controller.signal,
      );
      if (reqId === reqIdRef.current && !controller.signal.aborted) {
        setSessions((prev) => {
          const seen = new Set(prev.map((r) => r.session_key));
          const extra = page.rows.filter((r) => !seen.has(r.session_key));
          return [...prev, ...extra];
        });
        setSessionsTotal(page.total);
        setSessionsHasMore(page.has_more);
      }
    } catch (e) {
      if (!isAbortError(e) && reqId === reqIdRef.current) {
        setError(e instanceof Error ? e.message : String(e));
      }
    } finally {
      if (reqId === reqIdRef.current && !controller.signal.aborted) {
        setSessionsLoadingMore(false);
      }
    }
  }, [buildSessionsUrl, sessions.length, sessionsHasMore, sessionsLoadingMore]);

  const syncRoiPrs = useCallback(async () => {
    prAbortRef.current?.abort();
    const controller = new AbortController();
    prAbortRef.current = controller;
    const reqId = ++prReqIdRef.current;
    const reqQs = qsRef.current;
    setSyncingPrs(true);
    setError(null);
    try {
      const sep = reqQs ? "&" : "?";
      const r = await getJson<RoiResp>(`/api/v1/roi${reqQs}${sep}with_prs=true`, controller.signal);
      if (reqId === prReqIdRef.current && !controller.signal.aborted && reqQs === qsRef.current) {
        setRoi(r);
      }
    } catch (e) {
      if (!isAbortError(e) && reqId === prReqIdRef.current && reqQs === qsRef.current) {
        setError(e instanceof Error ? e.message : String(e));
      }
    } finally {
      if (reqId === prReqIdRef.current) {
        setSyncingPrs(false);
      }
    }
  }, []);

  const handleRefresh = useCallback(async () => {
    setRefreshing(true);
    setError(null);
    abortPrSync();
    try {
      const res = await fetch("/api/v1/refresh", { method: "POST" });
      if (!res.ok) throw new Error(`Refresh failed (${res.status})`);
      setProjectTree(null);
      setInsightsState(null);
      setLabelsState(null);
      await loadTab(tab, true);
    } catch (e) {
      if (!isAbortError(e)) {
        setError(e instanceof Error ? e.message : String(e));
      }
    } finally {
      setRefreshing(false);
    }
  }, [abortPrSync, loadTab, tab]);

  const loadSessionDetail = useCallback(async (key: string) => {
    detailAbortRef.current?.abort();
    const controller = new AbortController();
    detailAbortRef.current = controller;
    const reqId = ++detailReqIdRef.current;
    setSelectedKey(key);
    setDetailLoading(true);
    setDetailError(null);
    try {
      const d = await getJson<SessionDetailResp>(
        `/api/v1/sessions/${encodeURIComponent(key)}`,
        controller.signal,
      );
      if (reqId === detailReqIdRef.current && !controller.signal.aborted) {
        setDetail(d);
        setDetailError(null);
      }
    } catch (e) {
      if (!isAbortError(e) && reqId === detailReqIdRef.current) {
        setDetail(null);
        setDetailError(e instanceof Error ? e.message : String(e));
      }
    } finally {
      if (reqId === detailReqIdRef.current && !controller.signal.aborted) {
        setDetailLoading(false);
      }
    }
  }, []);

  return {
    refreshing,
    loading,
    error,
    summary,
    overviewOrgs,
    overviewProducts,
    orgLabels,
    projects,
    projectTree,
    sessions,
    sessionsTotal,
    sessionsHasMore,
    sessionsLoadingMore,
    selectedKey,
    detail,
    detailLoading,
    detailError,
    tools,
    bloat,
    audit,
    roi,
    devices,
    insights,
    outcomes,
    labels,
    syncingPrs,
    loadMoreSessions,
    syncRoiPrs,
    handleRefresh,
    loadSessionDetail,
  };
}
