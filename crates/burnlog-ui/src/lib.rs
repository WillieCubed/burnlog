//! Embedded local web UI served over axum bound strictly to 127.0.0.1.

mod in_flight;
mod response_cache;

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::SystemTime;

use anyhow::{Result, anyhow};
use axum::body::Bytes;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use burnlog_adapters::{AdapterContext, IndexStats, read_session_messages, run_indexer_with_rules};
use burnlog_analytics::{
    AttributionReport, QueryFilter, SessionsQuery, cost_by_message, query_audit,
    query_bloat_with_rules, query_hours_with_tz, query_insights_with_rules, query_labels,
    query_outcomes, query_report, query_roi, query_rollup_with_tz, query_sessions_page,
    query_tools_with_rules,
};
use burnlog_attribution::ManifestResolver;
use burnlog_core::{
    BurnlogConfig, DiscoveryRoots, IndexStore, ProjectsManifest, RulesConfig, RulesEngine,
    config_dir,
};
use burnlog_pricing::PricingResolver;
use rust_embed::Embed;
use serde::{Deserialize, Serialize};
use tower_http::compression::CompressionLayer;

use crate::in_flight::{InFlight, run_cancellable};
use crate::response_cache::{CacheKey, InputStamps, ResponseCache};

const IMMUTABLE_CACHE_CONTROL: &str = "public, max-age=31536000, immutable";

#[derive(Embed)]
#[folder = "dist/"]
struct Assets;

struct CachedResolver {
    resolver: Arc<ManifestResolver>,
    manifest_path: Option<PathBuf>,
    manifest_mtime: Option<SystemTime>,
}

struct CachedRules {
    engine: Arc<RulesEngine>,
    rules_path: Option<PathBuf>,
    rules_mtime: Option<SystemTime>,
}

#[derive(Clone)]
pub struct AppState {
    pub cfg: BurnlogConfig,
    pub manifest_path: Option<PathBuf>,
    resolver_cache: Arc<RwLock<Option<CachedResolver>>>,
    rules_cache: Arc<RwLock<Option<CachedRules>>>,
    pricing_cache: Arc<RwLock<Option<Arc<PricingResolver>>>>,
    response_cache: Arc<ResponseCache>,
    in_flight: Arc<InFlight>,
    refresh_lock: Arc<tokio::sync::Mutex<()>>,
}

impl AppState {
    pub fn new(cfg: BurnlogConfig, manifest_path: Option<PathBuf>) -> Self {
        Self {
            cfg,
            manifest_path,
            resolver_cache: Arc::new(RwLock::new(None)),
            rules_cache: Arc::new(RwLock::new(None)),
            pricing_cache: Arc::new(RwLock::new(None)),
            response_cache: Arc::new(ResponseCache::default()),
            in_flight: Arc::new(InFlight::default()),
            refresh_lock: Arc::new(tokio::sync::Mutex::new(())),
        }
    }

    fn effective_rules_path(&self) -> Option<PathBuf> {
        let p = self.cfg.config_dir.join("rules.toml");
        p.is_file().then_some(p)
    }

    fn get_rules(&self) -> Result<Arc<RulesEngine>> {
        let current_path = self.effective_rules_path();
        let current_mtime = current_path.as_deref().and_then(file_mtime);
        {
            let guard = self
                .rules_cache
                .read()
                .map_err(|_| anyhow!("rules cache lock poisoned"))?;
            if let Some(ref cached) = *guard
                && cached.rules_path == current_path
                && cached.rules_mtime == current_mtime
            {
                return Ok(Arc::clone(&cached.engine));
            }
        }
        self.reload_rules()
    }

    fn reload_rules(&self) -> Result<Arc<RulesEngine>> {
        let current_path = self.effective_rules_path();
        let current_mtime = current_path.as_deref().and_then(file_mtime);
        let cfg = match current_path.as_deref() {
            Some(p) => match RulesConfig::load(p) {
                Ok(c) => c,
                Err(err) => {
                    eprintln!("warning: skipping invalid rules file: {err:#}");
                    RulesConfig::default()
                }
            },
            None => RulesConfig::default(),
        };
        let engine = Arc::new(RulesEngine::new(cfg));
        let mut guard = self
            .rules_cache
            .write()
            .map_err(|_| anyhow!("rules cache lock poisoned"))?;
        *guard = Some(CachedRules {
            engine: Arc::clone(&engine),
            rules_path: current_path,
            rules_mtime: current_mtime,
        });
        Ok(engine)
    }

    fn effective_manifest_path(&self) -> Option<PathBuf> {
        if let Some(ref p) = self.manifest_path {
            Some(p.clone())
        } else {
            find_default_manifest_path()
        }
    }

    fn get_resolver(&self) -> Result<Arc<ManifestResolver>> {
        let current_path = self.effective_manifest_path();
        let current_mtime = current_path.as_deref().and_then(file_mtime);
        {
            let guard = self
                .resolver_cache
                .read()
                .map_err(|_| anyhow!("manifest resolver cache lock poisoned"))?;
            if let Some(ref cached) = *guard
                && cached.manifest_path == current_path
                && cached.manifest_mtime == current_mtime
            {
                return Ok(Arc::clone(&cached.resolver));
            }
        }
        self.reload_resolver()
    }

    fn reload_resolver(&self) -> Result<Arc<ManifestResolver>> {
        let current_path = self.effective_manifest_path();
        let current_mtime = current_path.as_deref().and_then(file_mtime);
        let mut resolver = if let Some(ref p) = self.manifest_path {
            ManifestResolver::from_path(p)?
        } else {
            ManifestResolver::load_default()
                .unwrap_or_else(|| ManifestResolver::new(ProjectsManifest::default()))
        };
        resolver.discover_local_git_remotes();
        let resolver = Arc::new(resolver);
        let mut guard = self
            .resolver_cache
            .write()
            .map_err(|_| anyhow!("manifest resolver cache lock poisoned"))?;
        *guard = Some(CachedResolver {
            resolver: Arc::clone(&resolver),
            manifest_path: current_path,
            manifest_mtime: current_mtime,
        });
        Ok(resolver)
    }

    fn get_pricing(&self) -> Result<Arc<PricingResolver>> {
        {
            let guard = self
                .pricing_cache
                .read()
                .map_err(|_| anyhow!("pricing resolver cache lock poisoned"))?;
            if let Some(ref pricing) = *guard {
                return Ok(Arc::clone(pricing));
            }
        }
        self.reload_pricing()
    }

    fn reload_pricing(&self) -> Result<Arc<PricingResolver>> {
        let pricing = Arc::new(PricingResolver::load_default()?);
        let mut guard = self
            .pricing_cache
            .write()
            .map_err(|_| anyhow!("pricing resolver cache lock poisoned"))?;
        *guard = Some(Arc::clone(&pricing));
        Ok(pricing)
    }
}

fn find_default_manifest_path() -> Option<PathBuf> {
    let base = burnlog_core::local_home();
    let candidates = [
        config_dir().join("projects.toml"),
        PathBuf::from(&base)
            .join(".config")
            .join("token-cost")
            .join("projects.toml"),
        PathBuf::from("projects.toml"),
    ];
    candidates.into_iter().find(|p| p.is_file())
}

fn file_mtime(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).ok().and_then(|m| m.modified().ok())
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Deserialize)]
pub struct ApiFilter {
    pub since: Option<String>,
    pub until: Option<String>,
    pub device: Option<String>,
    pub source: Option<String>,
    pub level: Option<String>,
    pub org: Option<String>,
    pub q: Option<String>,
    pub sort: Option<String>,
    pub dir: Option<String>,
    pub offset: Option<usize>,
    pub limit: Option<usize>,
    pub with_prs: Option<bool>,
}

impl ApiFilter {
    fn to_query(&self) -> QueryFilter {
        QueryFilter {
            since: self.since.clone(),
            until: self.until.clone(),
            device: self.device.clone(),
            source: self.source.clone(),
            model: None,
            include_undated: false,
        }
    }
}

#[derive(Debug, Serialize)]
struct ProjectsTree {
    org: AttributionReport,
    product: AttributionReport,
    repo: AttributionReport,
}

/// Build the `axum::Router` for unit/integration tests and the local HTTP server.
pub fn build_router(state: AppState) -> Router {
    Router::new()
        .route("/api/v1/summary", get(api_summary))
        .route("/api/v1/timeseries", get(api_timeseries))
        .route("/api/v1/projects", get(api_projects))
        .route("/api/v1/projects/tree", get(api_projects_tree))
        .route("/api/v1/sessions", get(api_sessions))
        .route("/api/v1/sessions/{id}", get(api_session_detail))
        .route("/api/v1/tools", get(api_tools))
        .route("/api/v1/bloat", get(api_bloat))
        .route("/api/v1/roi", get(api_roi))
        .route("/api/v1/insights", get(api_insights))
        .route("/api/v1/outcomes", get(api_outcomes))
        .route("/api/v1/hours", get(api_hours))
        .route("/api/v1/rules", get(api_rules))
        .route("/api/v1/labels", get(api_labels))
        .route("/api/v1/audit", get(api_audit))
        .route("/api/v1/devices", get(api_devices))
        .route("/api/v1/refresh", post(api_refresh))
        .fallback(static_handler)
        .layer(CompressionLayer::new())
        .with_state(Arc::new(state))
}

/// Ensure an existing on-disk index runs additive schema migrations before read-only handlers execute.
fn migrate_existing_index(index_path: &std::path::Path) -> Result<()> {
    if index_path.is_file() {
        let _ = IndexStore::open(index_path)?;
    }
    Ok(())
}

/// Bind strictly to `127.0.0.1:<port>` and serve the embedded UI until Ctrl-C.
pub async fn serve(cfg: BurnlogConfig, port: u16, open_browser: bool) -> Result<()> {
    let index_path = cfg.index_path.clone();
    tokio::task::spawn_blocking(move || migrate_existing_index(&index_path)).await??;
    let state = AppState::new(cfg, None);
    let app = build_router(state.clone());
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let local_addr = listener.local_addr()?;
    let url = format!("http://{local_addr}");
    println!("burnlog ui listening on {url}");
    if open_browser {
        open_url(&url);
    }
    tokio::spawn(warm_cache(state));
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    Ok(())
}

/// Compute the first screen's data at startup, so opening the page does not wait for it. A request
/// that arrives meanwhile joins the computation already running.
async fn warm_cache(state: AppState) {
    let state = Arc::new(state);
    let all = || Query(ApiFilter::default());
    tokio::join!(
        api_summary(State(state.clone()), all()),
        api_insights(State(state.clone()), all()),
        api_projects_tree(State(state.clone()), all()),
    );
    // Then the slowest other page, so it does not compete with the first screen.
    tokio::join!(
        api_tools(State(state.clone()), all()),
        api_bloat(State(state), all()),
    );
}

fn open_url(url: &str) {
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(url).spawn();
    #[cfg(target_os = "linux")]
    let _ = std::process::Command::new("xdg-open").arg(url).spawn();
    #[cfg(target_os = "windows")]
    let _ = std::process::Command::new("cmd")
        .args(["/C", "start", url])
        .spawn();
}

async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
}

fn err_resp(e: anyhow::Error) -> Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(serde_json::json!({ "error": e.to_string() })),
    )
        .into_response()
}

/// Open the index for one request, whose queries stop once `cancelled` is set.
fn open_ro(state: &AppState, cancelled: &Arc<AtomicBool>) -> Result<IndexStore> {
    let store = if state.cfg.index_path.is_file() {
        IndexStore::open_readonly(&state.cfg.index_path)?
    } else {
        IndexStore::open_in_memory()?
    };
    store.stop_when(Arc::clone(cancelled));
    Ok(store)
}

/// Answer a request that cannot be cached. The work stops if the browser disconnects.
async fn uncached_json<T, F>(compute: F) -> Response
where
    T: Serialize + Send + 'static,
    F: FnOnce(&Arc<AtomicBool>) -> Result<T> + Send + 'static,
{
    match run_cancellable(compute).await {
        Ok(val) => Json(val).into_response(),
        Err(e) => err_resp(e),
    }
}

/// Answer `route` from the response cache, running `compute` only when the index, its WAL, the
/// manifest, or the filter differ from a stored response.
///
/// Only use this for responses that depend on nothing but those inputs and the loaded pricing.
/// Handlers that read git history or log directories would otherwise serve stale results.
async fn cached_json<T, F>(
    state: Arc<AppState>,
    route: &'static str,
    filter: ApiFilter,
    compute: F,
) -> Response
where
    T: Serialize,
    F: FnOnce(&AppState, &ApiFilter, &Arc<AtomicBool>) -> Result<T> + Send + 'static,
{
    let generation = state.response_cache.generation();
    // Stamp the files before querying. A write that lands mid-query then leaves the response under
    // a stamp that no later request can match.
    let key = CacheKey {
        route,
        inputs: InputStamps::read(
            &state.cfg.index_path,
            state.effective_manifest_path().as_deref(),
            state.effective_rules_path().as_deref(),
        ),
        filter,
    };
    let in_flight = Arc::clone(&state.in_flight);
    let result = in_flight
        .run((key.clone(), generation), move |cancelled| {
            // A computation for this key may have finished since the request arrived.
            if let Some(body) = state.response_cache.get(&key) {
                return Ok(body);
            }
            let value = compute(&state, &key.filter, cancelled)?;
            let body = Bytes::from(serde_json::to_vec(&value)?);
            // A query may treat an interrupted statement as missing data, so nothing computed
            // after a cancellation can be trusted.
            if cancelled.load(Ordering::Relaxed) {
                return Err(anyhow!("request cancelled"));
            }
            state.response_cache.insert(key, body.clone(), generation);
            Ok(body)
        })
        .await;
    match result {
        Ok(body) => ([(header::CONTENT_TYPE, "application/json")], body).into_response(),
        Err(e) => err_resp(e),
    }
}

fn refresh_stats_json(stats: &IndexStats) -> serde_json::Value {
    serde_json::json!({
        "files_discovered": stats.files_discovered,
        "files_updated": stats.files_updated,
        "files_errored": stats.files_errored,
        "sessions_touched": stats.sessions_touched,
        "turns_written": stats.turns_written,
        "tool_calls_written": stats.tool_calls_written,
        "elapsed_ms": stats.elapsed_ms,
    })
}

async fn api_summary(State(state): State<Arc<AppState>>, Query(q): Query<ApiFilter>) -> Response {
    cached_json(state, "summary", q, |state, q, cancelled| {
        let store = open_ro(state, cancelled)?;
        let rules = state.get_rules()?;
        let f = q.to_query();
        let rollup = query_rollup_with_tz(&store, "daily", &f, None, None, rules.use_local_tz())?;
        let hours = query_hours_with_tz(&store, &f, rules.idle_minutes(), rules.use_local_tz())?;
        Ok(serde_json::json!({
            "total_cost_usd": rollup.total_cost_usd,
            "total_sessions": rollup.total_sessions,
            "total_turns": rollup.total_turns,
            "total_tokens": rollup.total_tokens,
            "by_source": rollup.by_source,
            "hours": hours,
            "daily": rollup.rows,
            "skipped_notice": rules.skipped_notice(),
        }))
    })
    .await
}

async fn api_timeseries(
    State(state): State<Arc<AppState>>,
    Query(q): Query<ApiFilter>,
) -> Response {
    cached_json(state, "timeseries", q, |state, q, cancelled| {
        let store = open_ro(state, cancelled)?;
        let rules = state.get_rules()?;
        let rollup = query_rollup_with_tz(
            &store,
            "daily",
            &q.to_query(),
            None,
            None,
            rules.use_local_tz(),
        )?;
        Ok(rollup)
    })
    .await
}

async fn api_projects(State(state): State<Arc<AppState>>, Query(q): Query<ApiFilter>) -> Response {
    cached_json(state, "projects", q, |state, q, cancelled| {
        let store = open_ro(state, cancelled)?;
        let resolver = state.get_resolver()?;
        let level = q.level.as_deref().unwrap_or("org");
        query_report(&store, &resolver, level, &q.to_query())
    })
    .await
}

async fn api_projects_tree(
    State(state): State<Arc<AppState>>,
    Query(q): Query<ApiFilter>,
) -> Response {
    cached_json(state, "projects/tree", q, |state, q, cancelled| {
        let store = open_ro(state, cancelled)?;
        let resolver = state.get_resolver()?;
        let filter = q.to_query();
        Ok(ProjectsTree {
            org: query_report(&store, &resolver, "org", &filter)?,
            product: query_report(&store, &resolver, "product", &filter)?,
            repo: query_report(&store, &resolver, "repo", &filter)?,
        })
    })
    .await
}

async fn api_sessions(State(state): State<Arc<AppState>>, Query(q): Query<ApiFilter>) -> Response {
    uncached_json(move |cancelled| {
        let store = open_ro(&state, cancelled)?;
        let resolver = state.get_resolver()?;
        let params = SessionsQuery {
            org: q.org.clone(),
            q: q.q.clone(),
            sort: q.sort.clone().unwrap_or_else(|| "cost".to_string()),
            dir: q.dir.clone().unwrap_or_else(|| "desc".to_string()),
            offset: q.offset.unwrap_or(0),
            limit: q.limit.unwrap_or(50),
        };
        query_sessions_page(&store, &resolver, &q.to_query(), &params)
    })
    .await
}

async fn api_session_detail(
    State(state): State<Arc<AppState>>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    uncached_json(move |cancelled| {
        let store = open_ro(&state, cancelled)?;
        let rules = state.get_rules()?;
        let turns = store.list_turns_for_session(&id)?;
        let tool_calls = store.list_tool_calls_for_session(&id)?;
        let session = store
            .list_sessions(None)?
            .into_iter()
            .find(|s| s.session_key == id);
        let title = session
            .as_ref()
            .and_then(|s| s.title_redacted.clone())
            .or_else(|| {
                store
                    .session_identity(&id)
                    .ok()
                    .flatten()
                    .and_then(|s| s.title)
            });
        let labels = session
            .as_ref()
            .map(|s| rules.match_session_labels(s))
            .unwrap_or_default();
        // The turns come from the index, so a log that cannot be read must not hide them.
        let message_costs = read_session_messages(&store, &state.cfg.device_id, &id)
            .unwrap_or_else(|err| {
                eprintln!("[warn] could not read messages for {id}: {err:#}");
                None
            })
            .map(|messages| cost_by_message(&messages, &turns));
        Ok(serde_json::json!({
            "session_key": id,
            "title": title,
            "labels": labels,
            "message_costs": message_costs,
            // Only what the page shows. Whole rows made a long session 11 MB.
            "turns": turns.iter().map(|t| serde_json::json!({
                "turn_id": t.turn_id,
                "model": t.model,
                "timestamp_ms": t.timestamp_ms,
                "cost_usd": t.cost_usd,
                "tokens": t.tokens,
            })).collect::<Vec<_>>(),
            "tool_calls": tool_calls.iter().map(|c| {
                let m = rules.classify_call(
                    &c.tool_name,
                    c.program.as_deref(),
                    &c.category,
                    c.is_ci_poll || c.is_ci_log || c.is_sleep_wait,
                );
                serde_json::json!({
                    "call_id": c.call_id,
                    "turn_id": c.turn_id,
                    "tool_name": c.tool_name,
                    "program": c.program,
                    "category": m.category,
                    "rule_name": m.rule_name,
                    "is_user_rule": m.is_user_rule,
                    "output_bytes": c.output_bytes,
                    "image_bytes": c.image_bytes,
                    "duration_ms": c.duration_ms,
                    "is_error": c.is_error,
                })
            }).collect::<Vec<_>>(),
        }))
    })
    .await
}

async fn api_tools(State(state): State<Arc<AppState>>, Query(q): Query<ApiFilter>) -> Response {
    cached_json(state, "tools", q, |state, q, cancelled| {
        let store = open_ro(state, cancelled)?;
        let rules = state.get_rules()?;
        query_tools_with_rules(&store, &q.to_query(), &rules)
    })
    .await
}

async fn api_bloat(State(state): State<Arc<AppState>>, Query(q): Query<ApiFilter>) -> Response {
    cached_json(state, "bloat", q, |state, q, cancelled| {
        let store = open_ro(state, cancelled)?;
        let pricing = state.get_pricing()?;
        let rules = state.get_rules()?;
        query_bloat_with_rules(
            &store,
            &pricing,
            &q.to_query(),
            q.limit.unwrap_or(20),
            &rules,
        )
    })
    .await
}

async fn api_roi(State(state): State<Arc<AppState>>, Query(q): Query<ApiFilter>) -> Response {
    uncached_json(move |cancelled| {
        let mut store = if state.cfg.index_path.is_file() {
            IndexStore::open(&state.cfg.index_path)?
        } else {
            IndexStore::open_in_memory()?
        };
        store.stop_when(Arc::clone(cancelled));
        let resolver = state.get_resolver()?;
        query_roi(
            &mut store,
            &resolver,
            &q.to_query(),
            q.with_prs.unwrap_or(false),
        )
    })
    .await
}

async fn api_insights(State(state): State<Arc<AppState>>, Query(q): Query<ApiFilter>) -> Response {
    cached_json(state, "insights", q, |state, q, cancelled| {
        let store = open_ro(state, cancelled)?;
        let pricing = state.get_pricing()?;
        let rules = state.get_rules()?;
        query_insights_with_rules(&store, &pricing, &q.to_query(), &rules)
    })
    .await
}

async fn api_outcomes(State(state): State<Arc<AppState>>, Query(q): Query<ApiFilter>) -> Response {
    cached_json(state, "outcomes", q, |state, q, cancelled| {
        let store = open_ro(state, cancelled)?;
        let resolver = state.get_resolver()?;
        query_outcomes(&store, &resolver, &q.to_query())
    })
    .await
}

async fn api_hours(State(state): State<Arc<AppState>>, Query(q): Query<ApiFilter>) -> Response {
    cached_json(state, "hours", q, |state, q, cancelled| {
        let store = open_ro(state, cancelled)?;
        let rules = state.get_rules()?;
        query_hours_with_tz(
            &store,
            &q.to_query(),
            rules.idle_minutes(),
            rules.use_local_tz(),
        )
    })
    .await
}

async fn api_rules(State(state): State<Arc<AppState>>) -> Response {
    uncached_json(move |_cancelled| {
        let rules = state.get_rules()?;
        Ok(serde_json::json!({
            "path": state.cfg.config_dir.join("rules.toml").display().to_string(),
            "idle_minutes": rules.idle_minutes(),
            "timezone": if rules.use_local_tz() { "local" } else { "utc" },
            "collect": rules.config().collect,
            "labels": rules.config().label,
            "rules": rules.describe_rules(),
            "skipped_notice": rules.skipped_notice(),
        }))
    })
    .await
}

async fn api_labels(State(state): State<Arc<AppState>>, Query(q): Query<ApiFilter>) -> Response {
    cached_json(state, "labels", q, |state, q, cancelled| {
        let store = open_ro(state, cancelled)?;
        let rules = state.get_rules()?;
        query_labels(&store, &rules, &q.to_query())
    })
    .await
}

async fn api_audit(State(state): State<Arc<AppState>>) -> Response {
    uncached_json(move |cancelled| {
        let store = open_ro(&state, cancelled)?;
        query_audit(&store, &DiscoveryRoots::from_env())
    })
    .await
}

async fn api_devices(State(state): State<Arc<AppState>>) -> Response {
    uncached_json(move |cancelled| {
        let store = open_ro(&state, cancelled)?;
        let peers = store.list_sync_peers()?;
        Ok(serde_json::json!({
            "local_device": state.cfg.device_id,
            "peers": peers,
        }))
    })
    .await
}

fn refresh_index(state: &AppState) -> Result<IndexStats> {
    let pricing = state.reload_pricing()?;
    let _resolver = state.reload_resolver()?;
    let rules = state.reload_rules()?;
    let mut store = IndexStore::open(&state.cfg.index_path)?;
    let roots = DiscoveryRoots::from_env();
    let ctx = AdapterContext {
        device_id: state.cfg.device_id.clone(),
        local_home: burnlog_core::local_home(),
    };
    run_indexer_with_rules(&mut store, &roots, &pricing, &ctx, &rules)
}

async fn api_refresh(State(state): State<Arc<AppState>>) -> Response {
    // Serialize refreshes so concurrent clicks do not double-index into SQLite.
    let _refresh_guard = state.refresh_lock.lock().await;
    let state = Arc::clone(&state);
    match tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
        let result = refresh_index(&state);
        // Clear even when indexing fails, because pricing may already have been reloaded and the
        // file stamps do not cover it. Clearing here rather than in the handler also covers a
        // browser that disconnects before the refresh finishes.
        state.response_cache.clear();
        Ok(refresh_stats_json(&result?))
    })
    .await
    {
        Ok(Ok(val)) => Json(val).into_response(),
        Ok(Err(e)) => err_resp(e),
        Err(e) => err_resp(e.into()),
    }
}

async fn static_handler(uri: Uri) -> Response {
    let raw_path = uri.path();
    if raw_path == "/api" || raw_path.starts_with("/api/") {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "not found" })),
        )
            .into_response();
    }
    let trimmed = raw_path.trim_start_matches('/');
    let path = if trimmed.is_empty() {
        "index.html"
    } else {
        trimmed
    };
    let (served_path, file) = match Assets::get(path) {
        Some(content) => (path, Some(content)),
        // A missing file is a 404, so tools that probe for well-known files do not get HTML.
        None if path.contains('.') => {
            return (StatusCode::NOT_FOUND, "not found").into_response();
        }
        None if path != "index.html" => ("index.html", Assets::get("index.html")),
        None => ("index.html", None),
    };
    match file {
        Some(content) => {
            let mime = mime_guess::from_path(served_path).first_or_octet_stream();
            let mut resp = (
                [(header::CONTENT_TYPE, mime.as_ref().to_string())],
                content.data,
            )
                .into_response();
            if served_path.starts_with("assets/") {
                resp.headers_mut().insert(
                    header::CACHE_CONTROL,
                    header::HeaderValue::from_static(IMMUTABLE_CACHE_CONTROL),
                );
            } else if served_path.starts_with("fonts/") {
                resp.headers_mut().insert(
                    header::CACHE_CONTROL,
                    header::HeaderValue::from_static("public, max-age=2592000"),
                );
            }
            resp
        }
        None => (
            StatusCode::NOT_FOUND,
            "UI bundle missing; run `npm run build` in web/",
        )
            .into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use burnlog_core::{ParseBatch, SessionRecord, TokenCounts, ToolCallRecord, TurnRecord};
    use std::collections::HashMap;
    use std::io::{Read, Write};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    static NEXT_TEST_ID: AtomicU64 = AtomicU64::new(0);

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(prefix: &str) -> Self {
            let id = NEXT_TEST_ID.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!("{prefix}-{}-{id}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    struct HttpResponse {
        status: u16,
        headers: HashMap<String, String>,
        body: Vec<u8>,
    }

    impl HttpResponse {
        fn header(&self, name: &str) -> Option<&str> {
            self.headers
                .get(&name.to_ascii_lowercase())
                .map(String::as_str)
        }

        fn json(&self) -> serde_json::Value {
            serde_json::from_slice(&self.body).unwrap_or_else(|e| {
                panic!(
                    "expected JSON body, got error {e}: {}",
                    String::from_utf8_lossy(&self.body)
                )
            })
        }
    }

    async fn http_get(addr: SocketAddr, target: &str) -> HttpResponse {
        let target = target.to_string();
        tokio::task::spawn_blocking(move || {
            let mut stream = std::net::TcpStream::connect(addr).unwrap();
            write!(
                stream,
                "GET {target} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n"
            )
            .unwrap();
            let mut raw = Vec::new();
            stream.read_to_end(&mut raw).unwrap();
            let split = raw
                .windows(4)
                .position(|w| w == b"\r\n\r\n")
                .expect("HTTP response missing header terminator");
            let head = std::str::from_utf8(&raw[..split]).unwrap();
            let body = raw[split + 4..].to_vec();
            let mut lines = head.split("\r\n");
            let status_line = lines.next().expect("missing status line");
            let status: u16 = status_line
                .split_whitespace()
                .nth(1)
                .expect("missing status code")
                .parse()
                .expect("invalid status code");
            let mut headers = HashMap::new();
            for line in lines {
                if let Some((k, v)) = line.split_once(':') {
                    headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
                }
            }
            let body = if headers
                .get("transfer-encoding")
                .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"))
            {
                decode_chunked(&body)
            } else {
                body
            };
            HttpResponse {
                status,
                headers,
                body,
            }
        })
        .await
        .unwrap()
    }

    fn decode_chunked(mut input: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        while let Some(pos) = input.windows(2).position(|w| w == b"\r\n") {
            let size_str = std::str::from_utf8(&input[..pos]).unwrap().trim();
            let size = usize::from_str_radix(size_str, 16).unwrap();
            input = &input[pos + 2..];
            if size == 0 {
                break;
            }
            out.extend_from_slice(&input[..size]);
            input = &input[size + 2..];
        }
        out
    }

    fn seed_test_state(dir: &TestDir, manifest_toml: Option<&str>) -> AppState {
        let index_path = dir.path().join("index.db");
        let mut store = IndexStore::open(&index_path).unwrap();
        let ts1 = 1_760_000_000_000i64;
        let ts2 = ts1 + 120_000;
        let batch = ParseBatch {
            cursor: None,
            sessions: vec![
                SessionRecord {
                    session_key: "test-dev:claude:s1".into(),
                    device_id: "test-dev".into(),
                    source: "claude".into(),
                    native_id: "s1".into(),
                    parent_session_key: None,
                    title_redacted: Some("alpha task".into()),
                    cwd_primary: Some("/workspace/acme/app-one".into()),
                    org: None,
                    project: None,
                    repo: None,
                    started_at_ms: ts1,
                    ended_at_ms: ts1 + 60_000,
                    duration_active_ms: 60_000,
                    total_cost_usd: 1.5,
                    is_local_model: false,
                    raw_extra_json: None,
                    work_mode: None,
                    user_prompts: 1,
                },
                SessionRecord {
                    session_key: "test-dev:codex:s2".into(),
                    device_id: "test-dev".into(),
                    source: "codex".into(),
                    native_id: "s2".into(),
                    parent_session_key: None,
                    title_redacted: Some("beta task".into()),
                    cwd_primary: Some("/workspace/acme/app-two".into()),
                    org: None,
                    project: None,
                    repo: None,
                    started_at_ms: ts2,
                    ended_at_ms: ts2 + 60_000,
                    duration_active_ms: 60_000,
                    total_cost_usd: 0.75,
                    is_local_model: false,
                    raw_extra_json: None,
                    work_mode: None,
                    user_prompts: 1,
                },
            ],
            turns: vec![
                TurnRecord {
                    session_key: "test-dev:claude:s1".into(),
                    turn_id: "t1".into(),
                    parent_turn_id: None,
                    model: "claude-sonnet-4".into(),
                    timestamp_ms: ts1,
                    cwd: Some("/workspace/acme/app-one".into()),
                    tokens: TokenCounts {
                        input: 1000,
                        output: 500,
                        ..Default::default()
                    },
                    cost_usd: 1.5,
                    is_unpriced: false,
                    duration_ms: Some(1500),
                    is_sidechain: false,
                    request_key: Some("req-1".into()),
                },
                TurnRecord {
                    session_key: "test-dev:codex:s2".into(),
                    turn_id: "t2".into(),
                    parent_turn_id: None,
                    model: "gpt-5".into(),
                    timestamp_ms: ts2,
                    cwd: Some("/workspace/acme/app-two".into()),
                    tokens: TokenCounts {
                        input: 800,
                        output: 200,
                        ..Default::default()
                    },
                    cost_usd: 0.75,
                    is_unpriced: false,
                    duration_ms: Some(1000),
                    is_sidechain: false,
                    request_key: Some("req-2".into()),
                },
            ],
            tool_calls: vec![ToolCallRecord {
                session_key: "test-dev:claude:s1".into(),
                turn_id: "t1".into(),
                call_id: "call-1".into(),
                tool_name: "read_file".into(),
                category: "read".into(),
                timestamp_ms: ts1 + 500,
                duration_ms: Some(25),
                input_bytes: 128,
                output_bytes: 2048,
                image_bytes: 0,
                est_injected_tokens: 512,
                is_error: false,
                is_ci_poll: false,
                is_ci_log: false,
                is_sleep_wait: false,
                git_commit_sha: None,
                program: None,
            }],
            replace_sessions: Vec::new(),
        };
        store.upsert_parse_batches(&[batch]).unwrap();
        store
            .recompute_session_rollups(&["test-dev:claude:s1".into(), "test-dev:codex:s2".into()])
            .unwrap();

        let manifest_path = manifest_toml.map(|raw| {
            let p = dir.path().join("projects.toml");
            std::fs::write(&p, raw).unwrap();
            p
        });

        AppState::new(
            BurnlogConfig {
                config_dir: dir.path().to_path_buf(),
                cache_dir: dir.path().to_path_buf(),
                index_path,
                device_id: "test-dev".into(),
            },
            manifest_path,
        )
    }

    async fn spawn_server(state: AppState) -> (SocketAddr, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = build_router(state);
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (addr, handle)
    }

    #[tokio::test]
    async fn api_endpoints_serve_real_http_responses() {
        let dir = TestDir::new("burnlog-ui-http");
        let manifest = r#"
[[repos]]
org = "acme"
product = "suite"
repo = "app-one"
paths = ["/workspace/acme/app-one"]

[[repos]]
org = "acme"
product = "platform"
repo = "app-two"
paths = ["/workspace/acme/app-two"]
"#;
        let state = seed_test_state(&dir, Some(manifest));
        let (addr, handle) = spawn_server(state).await;

        let summary = http_get(addr, "/api/v1/summary").await;
        assert_eq!(summary.status, 200);
        assert!(
            summary
                .header("content-type")
                .is_some_and(|v| v.contains("application/json"))
        );
        let summary_json = summary.json();
        assert_eq!(summary_json["total_sessions"], 2);
        assert_eq!(summary_json["total_turns"], 2);
        assert!((summary_json["total_cost_usd"].as_f64().unwrap() - 2.25).abs() < 1e-6);

        let projects = http_get(addr, "/api/v1/projects?level=org").await;
        assert_eq!(projects.status, 200);
        let projects_json = projects.json();
        assert_eq!(projects_json["level"], "org");
        assert_eq!(projects_json["rows"][0]["key"], "acme");

        let tree = http_get(addr, "/api/v1/projects/tree").await;
        assert_eq!(tree.status, 200);
        let tree_json = tree.json();
        assert_eq!(tree_json["org"]["level"], "org");
        assert_eq!(tree_json["product"]["level"], "product");
        assert_eq!(tree_json["repo"]["level"], "repo");
        assert_eq!(tree_json["org"]["rows"].as_array().unwrap().len(), 1);
        assert_eq!(tree_json["product"]["rows"].as_array().unwrap().len(), 2);
        assert_eq!(tree_json["repo"]["rows"].as_array().unwrap().len(), 2);
        assert!(
            (tree_json["org"]["total_cost_usd"].as_f64().unwrap()
                - tree_json["repo"]["total_cost_usd"].as_f64().unwrap())
            .abs()
                < 1e-6
        );

        let sessions = http_get(addr, "/api/v1/sessions").await;
        assert_eq!(sessions.status, 200);
        let sessions_json = sessions.json();
        assert_eq!(sessions_json["total"], 2);
        assert_eq!(sessions_json["rows"].as_array().unwrap().len(), 2);
        assert_eq!(sessions_json["rows"][0]["title"], "alpha task");
        let found = http_get(addr, "/api/v1/sessions?q=BETA").await.json();
        assert_eq!(found["total"], 1);
        assert_eq!(found["rows"][0]["title"], "beta task");

        let detail = http_get(addr, "/api/v1/sessions/test-dev:claude:s1")
            .await
            .json();
        assert_eq!(detail["title"], "alpha task");
        assert_eq!(detail["turns"].as_array().unwrap().len(), 1);
        assert!(detail["message_costs"].is_null());

        let tools = http_get(addr, "/api/v1/tools").await;
        assert_eq!(tools.status, 200);
        assert!(tools.json().is_object());

        let bloat = http_get(addr, "/api/v1/bloat").await;
        assert_eq!(bloat.status, 200);
        assert!(bloat.json().is_object());

        let roi = http_get(addr, "/api/v1/roi").await;
        assert_eq!(roi.status, 200);
        assert!(roi.json().is_object());

        let insights = http_get(addr, "/api/v1/insights").await;
        assert_eq!(insights.status, 200);
        let insights_json = insights.json();
        assert_eq!(insights_json["total_sessions"], 2);
        assert_eq!(insights_json["total_turns"], 2);
        assert_eq!(
            insights_json["concurrency"]["heatmap"]
                .as_array()
                .unwrap()
                .len(),
            168
        );

        let outcomes = http_get(addr, "/api/v1/outcomes").await;
        assert_eq!(outcomes.status, 200);
        let outcomes_json = outcomes.json();
        assert!(outcomes_json["projects"].is_array());

        let hours = http_get(addr, "/api/v1/hours").await;
        assert_eq!(hours.status, 200);
        assert!(hours.json().is_object());

        let audit = http_get(addr, "/api/v1/audit").await;
        assert_eq!(audit.status, 200);
        assert!(audit.json().is_object());

        let devices = http_get(addr, "/api/v1/devices").await;
        assert_eq!(devices.status, 200);
        let devices_json = devices.json();
        assert_eq!(devices_json["local_device"], "test-dev");
        assert!(devices_json["peers"].is_array());

        let rules = http_get(addr, "/api/v1/rules").await;
        assert_eq!(rules.status, 200);
        let rules_json = rules.json();
        assert_eq!(rules_json["idle_minutes"], 15);
        assert!(rules_json["rules"].is_array());

        let labels = http_get(addr, "/api/v1/labels").await;
        assert_eq!(labels.status, 200);
        let labels_json = labels.json();
        assert_eq!(labels_json["total_sessions"], 2);
        assert!(labels_json["rows"].is_array());

        let unknown = http_get(addr, "/api/v1/unknown").await;
        assert_eq!(unknown.status, 404);
        assert!(
            unknown
                .header("content-type")
                .is_some_and(|v| v.contains("application/json"))
        );
        assert_eq!(unknown.json(), serde_json::json!({ "error": "not found" }));

        let unknown_root = http_get(addr, "/api/nope").await;
        assert_eq!(unknown_root.status, 404);
        assert_eq!(
            unknown_root.json(),
            serde_json::json!({ "error": "not found" })
        );

        let index = http_get(addr, "/").await;
        assert_eq!(index.status, 200);
        assert!(
            index
                .header("content-type")
                .is_some_and(|v| v.contains("text/html"))
        );
        assert!(index.header("cache-control").is_none());

        let missing = http_get(addr, "/.well-known/ai-catalog.json").await;
        assert_eq!(missing.status, 404);

        let asset_path = Assets::iter()
            .find(|p| p.starts_with("assets/"))
            .expect("embedded UI dist should contain at least one file under assets/");
        let asset = http_get(addr, &format!("/{asset_path}")).await;
        assert_eq!(asset.status, 200);
        assert_eq!(asset.header("cache-control"), Some(IMMUTABLE_CACHE_CONTROL));

        handle.abort();
    }

    #[tokio::test]
    async fn resolver_cache_reloads_on_mtime_change_and_surfaces_explicit_errors() {
        let dir = TestDir::new("burnlog-ui-cache");
        let manifest_v1 = r#"
[[repos]]
org = "alpha"
product = "core"
repo = "app-one"
paths = ["/workspace/acme/app-one"]
"#;
        let state = seed_test_state(&dir, Some(manifest_v1));
        let manifest_path = state.manifest_path.clone().unwrap();

        let r1 = state.get_resolver().unwrap();
        let r2 = state.get_resolver().unwrap();
        assert!(Arc::ptr_eq(&r1, &r2));

        // Sleep briefly so filesystems with coarse mtime granularity record a distinct timestamp.
        std::thread::sleep(Duration::from_millis(50));
        let manifest_v2 = r#"
[[repos]]
org = "beta"
product = "core"
repo = "app-one"
paths = ["/workspace/acme/app-one"]
"#;
        std::fs::write(&manifest_path, manifest_v2).unwrap();
        let r3 = state.get_resolver().unwrap();
        assert!(!Arc::ptr_eq(&r1, &r3));
        assert_eq!(
            r3.resolve_path(Some("/workspace/acme/app-one"))
                .unwrap()
                .org,
            "beta"
        );

        let missing_state = AppState::new(
            state.cfg.clone(),
            Some(dir.path().join("does-not-exist.toml")),
        );
        let (addr, handle) = spawn_server(missing_state).await;
        let resp = http_get(addr, "/api/v1/projects?level=org").await;
        assert_eq!(resp.status, 500);
        assert!(resp.json()["error"].is_string());
        handle.abort();

        let bad_path = dir.path().join("invalid.toml");
        std::fs::write(&bad_path, "this is = [not valid toml").unwrap();
        let bad_state = AppState::new(state.cfg.clone(), Some(bad_path));
        assert!(bad_state.get_resolver().is_err());
    }

    #[tokio::test]
    async fn refresh_lock_serializes_and_stats_include_files_errored() {
        let dir = TestDir::new("burnlog-ui-refresh");
        let state = seed_test_state(&dir, None);
        let guard = state.refresh_lock.lock().await;
        assert!(state.refresh_lock.try_lock().is_err());
        drop(guard);
        assert!(state.refresh_lock.try_lock().is_ok());

        let stats = IndexStats {
            files_discovered: 10,
            files_updated: 4,
            files_errored: 2,
            sessions_touched: 3,
            turns_written: 12,
            tool_calls_written: 5,
            elapsed_ms: 42,
        };
        let payload = refresh_stats_json(&stats);
        assert_eq!(payload["files_errored"], 2);
        assert_eq!(payload["files_discovered"], 10);
        assert_eq!(payload["files_updated"], 4);
    }

    #[tokio::test]
    async fn migrates_v1_database_before_serving_insights_and_outcomes() {
        let dir = TestDir::new("burnlog-ui-v1-migrate");
        let index_path = dir.path().join("index.db");
        {
            let conn = rusqlite::Connection::open(&index_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE schema_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
                 INSERT INTO schema_meta (key, value) VALUES ('schema_version', '1');
                 CREATE TABLE sessions (
                     session_key        TEXT PRIMARY KEY,
                     device_id          TEXT NOT NULL,
                     source             TEXT NOT NULL,
                     native_id          TEXT NOT NULL,
                     parent_session_key TEXT,
                     title_redacted     TEXT,
                     cwd_primary        TEXT,
                     org                TEXT,
                     project            TEXT,
                     repo               TEXT,
                     started_at_ms      INTEGER NOT NULL,
                     ended_at_ms        INTEGER NOT NULL,
                     duration_active_ms INTEGER NOT NULL DEFAULT 0,
                     total_cost_usd     REAL NOT NULL DEFAULT 0.0,
                     is_local_model     INTEGER NOT NULL DEFAULT 0,
                     raw_extra_json     TEXT
                 );
                 CREATE TABLE turns (
                     session_key           TEXT NOT NULL,
                     turn_id               TEXT NOT NULL,
                     parent_turn_id        TEXT,
                     model                 TEXT NOT NULL,
                     timestamp_ms          INTEGER NOT NULL,
                     cwd                   TEXT,
                     input_tokens          INTEGER NOT NULL DEFAULT 0,
                     output_tokens         INTEGER NOT NULL DEFAULT 0,
                     cache_read_tokens     INTEGER NOT NULL DEFAULT 0,
                     cache_write_5m_tokens INTEGER NOT NULL DEFAULT 0,
                     cache_write_1h_tokens INTEGER NOT NULL DEFAULT 0,
                     reasoning_tokens      INTEGER NOT NULL DEFAULT 0,
                     cost_usd              REAL NOT NULL DEFAULT 0.0,
                     is_unpriced           INTEGER NOT NULL DEFAULT 0,
                     duration_ms           INTEGER,
                     is_sidechain          INTEGER NOT NULL DEFAULT 0,
                     request_key           TEXT,
                     PRIMARY KEY (session_key, turn_id)
                 );
                 CREATE TABLE tool_calls (
                     session_key         TEXT NOT NULL,
                     turn_id             TEXT NOT NULL,
                     call_id             TEXT NOT NULL,
                     tool_name           TEXT NOT NULL,
                     category            TEXT NOT NULL,
                     timestamp_ms        INTEGER NOT NULL,
                     duration_ms         INTEGER,
                     input_bytes         INTEGER NOT NULL DEFAULT 0,
                     output_bytes        INTEGER NOT NULL DEFAULT 0,
                     image_bytes         INTEGER NOT NULL DEFAULT 0,
                     est_injected_tokens INTEGER NOT NULL DEFAULT 0,
                     is_error            INTEGER NOT NULL DEFAULT 0,
                     is_ci_poll          INTEGER NOT NULL DEFAULT 0,
                     is_ci_log           INTEGER NOT NULL DEFAULT 0,
                     is_sleep_wait       INTEGER NOT NULL DEFAULT 0,
                     git_commit_sha      TEXT,
                     PRIMARY KEY (session_key, call_id)
                 );
                 INSERT INTO sessions (
                     session_key, device_id, source, native_id, started_at_ms, ended_at_ms, total_cost_usd
                 ) VALUES ('dev:claude:legacy', 'dev', 'claude', 'legacy', 1000, 2000, 1.25);
                 INSERT INTO turns (
                     session_key, turn_id, model, timestamp_ms, input_tokens, output_tokens, cost_usd
                 ) VALUES ('dev:claude:legacy', 't1', 'claude-sonnet-4', 1000, 500, 250, 1.25);",
            )
            .unwrap();
        }

        migrate_existing_index(&index_path).unwrap();

        let state = AppState::new(
            BurnlogConfig {
                config_dir: dir.path().to_path_buf(),
                cache_dir: dir.path().to_path_buf(),
                index_path,
                device_id: "dev".into(),
            },
            None,
        );
        let (addr, handle) = spawn_server(state).await;

        let insights = http_get(addr, "/api/v1/insights").await;
        assert_eq!(insights.status, 200);
        assert_eq!(insights.json()["total_sessions"], 1);

        let outcomes = http_get(addr, "/api/v1/outcomes").await;
        assert_eq!(outcomes.status, 200);
        assert!(outcomes.json()["projects"].is_array());

        handle.abort();
    }

    async fn body_json(resp: Response) -> serde_json::Value {
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        serde_json::from_slice(&body).unwrap()
    }

    /// Request a route whose body is the number of times it has been computed.
    async fn computed_count(
        state: &Arc<AppState>,
        computed: &Arc<AtomicU64>,
        filter: ApiFilter,
    ) -> u64 {
        let computed = Arc::clone(computed);
        let resp = cached_json(Arc::clone(state), "test", filter, move |_, _, _| {
            Ok(computed.fetch_add(1, Ordering::SeqCst) + 1)
        })
        .await;
        body_json(resp).await.as_u64().unwrap()
    }

    #[tokio::test]
    async fn repeated_requests_reuse_the_response_until_an_input_changes() {
        let dir = TestDir::new("burnlog-ui-response-cache");
        let state = Arc::new(seed_test_state(&dir, Some("")));
        let computed = Arc::new(AtomicU64::new(0));
        let all = ApiFilter::default;

        assert_eq!(computed_count(&state, &computed, all()).await, 1);
        assert_eq!(computed_count(&state, &computed, all()).await, 1);

        let claude_only = ApiFilter {
            source: Some("claude".into()),
            ..Default::default()
        };
        assert_eq!(computed_count(&state, &computed, claude_only).await, 2);
        assert_eq!(computed_count(&state, &computed, all()).await, 1);

        // Keep the writer open so the change exists only in the WAL, as it does during a live sync.
        let writer = IndexStore::open(&state.cfg.index_path).unwrap();
        writer
            .conn()
            .execute("UPDATE sessions SET total_cost_usd = 9.0", [])
            .unwrap();
        assert_eq!(computed_count(&state, &computed, all()).await, 3);
        assert_eq!(computed_count(&state, &computed, all()).await, 3);

        std::fs::write(
            state.manifest_path.as_ref().unwrap(),
            "# regrouped projects\n",
        )
        .unwrap();
        assert_eq!(computed_count(&state, &computed, all()).await, 4);

        state.response_cache.clear();
        assert_eq!(computed_count(&state, &computed, all()).await, 5);
    }

    #[tokio::test]
    async fn cached_endpoint_reflects_index_writes() {
        let dir = TestDir::new("burnlog-ui-cached-endpoint");
        let state = seed_test_state(&dir, None);
        let index_path = state.cfg.index_path.clone();
        let cache = Arc::clone(&state.response_cache);
        let (addr, handle) = spawn_server(state).await;

        let first = http_get(addr, "/api/v1/summary").await;
        assert_eq!(cache.len(), 1);
        let second = http_get(addr, "/api/v1/summary").await;
        assert_eq!(cache.len(), 1);
        assert_eq!(first.body, second.body);

        let deleted = IndexStore::open(&index_path)
            .unwrap()
            .conn()
            .execute(
                "DELETE FROM turns WHERE session_key = 'test-dev:codex:s2'",
                [],
            )
            .unwrap();
        assert_eq!(deleted, 1);
        let third = http_get(addr, "/api/v1/summary").await;
        assert_eq!(third.json()["total_turns"], 1);

        handle.abort();
    }

    #[tokio::test]
    async fn failed_responses_are_not_cached() {
        let dir = TestDir::new("burnlog-ui-cache-errors");
        let state = Arc::new(seed_test_state(&dir, None));
        let resp = cached_json(
            Arc::clone(&state),
            "test",
            ApiFilter::default(),
            |_, _, _| -> Result<u64> { Err(anyhow!("query failed")) },
        )
        .await;
        assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(state.response_cache.len(), 0);
    }

    /// Count rows without end, so the test finishes only if something stops the query.
    fn endless_query(store: &IndexStore) -> Result<i64> {
        Ok(store.conn().query_row(
            "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n) SELECT count(*) FROM n",
            [],
            |r| r.get(0),
        )?)
    }

    async fn wait_until(what: &str, condition: impl Fn() -> bool) {
        for _ in 0..500 {
            if condition() {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("timed out waiting until {what}");
    }

    #[tokio::test]
    async fn identical_requests_share_one_query_that_stops_when_the_last_browser_leaves() {
        let dir = TestDir::new("burnlog-ui-abandoned");
        let state = Arc::new(seed_test_state(&dir, None));
        let started = Arc::new(AtomicU64::new(0));
        let stopped = Arc::new(AtomicU64::new(0));
        let app = Router::new()
            .route(
                "/slow",
                get({
                    let (started, stopped) = (Arc::clone(&started), Arc::clone(&stopped));
                    move |State(state): State<Arc<AppState>>| {
                        let (started, stopped) = (Arc::clone(&started), Arc::clone(&stopped));
                        cached_json(
                            state,
                            "slow",
                            ApiFilter::default(),
                            move |state, _, cancelled| {
                                let store = open_ro(state, cancelled)?;
                                started.fetch_add(1, Ordering::SeqCst);
                                let result = endless_query(&store);
                                stopped.fetch_add(1, Ordering::SeqCst);
                                result
                            },
                        )
                    }
                }),
            )
            .with_state(Arc::clone(&state));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let open = || async {
            use tokio::io::AsyncWriteExt;
            let mut browser = tokio::net::TcpStream::connect(addr).await.unwrap();
            browser
                .write_all(b"GET /slow HTTP/1.1\r\nHost: localhost\r\n\r\n")
                .await
                .unwrap();
            browser
        };
        let first = open().await;
        wait_until("the query starts", || started.load(Ordering::SeqCst) == 1).await;
        let second = open().await;
        wait_until("the second browser joins", || {
            state.in_flight.waiters() == 2
        })
        .await;
        assert_eq!(started.load(Ordering::SeqCst), 1);

        drop(first);
        wait_until("the first browser leaves", || {
            state.in_flight.waiters() == 1
        })
        .await;
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert_eq!(stopped.load(Ordering::SeqCst), 0);

        drop(second);
        wait_until("the query stops", || stopped.load(Ordering::SeqCst) == 1).await;
        assert_eq!(state.response_cache.len(), 0);

        let third = open().await;
        wait_until("a later request starts again", || {
            started.load(Ordering::SeqCst) == 2
        })
        .await;
        drop(third);
        wait_until("the later query stops", || {
            stopped.load(Ordering::SeqCst) == 2
        })
        .await;
        handle.abort();
    }

    #[tokio::test]
    async fn an_abandoned_uncached_request_stops_its_query() {
        let dir = TestDir::new("burnlog-ui-abandoned-uncached");
        let state = Arc::new(seed_test_state(&dir, None));
        let stopped = Arc::new(AtomicU64::new(0));
        let request = tokio::spawn({
            let stopped = Arc::clone(&stopped);
            uncached_json(move |cancelled| {
                let store = open_ro(&state, cancelled)?;
                let result = endless_query(&store);
                stopped.fetch_add(1, Ordering::SeqCst);
                result
            })
        });
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert_eq!(stopped.load(Ordering::SeqCst), 0);
        request.abort();
        wait_until("the query stops", || stopped.load(Ordering::SeqCst) == 1).await;
    }

    #[test]
    fn response_cache_is_bounded_and_rejects_responses_older_than_a_clear() {
        let cache = ResponseCache::default();
        let key = |offset: usize| CacheKey {
            route: "test",
            filter: ApiFilter {
                offset: Some(offset),
                ..Default::default()
            },
            inputs: InputStamps::read(Path::new("missing.db"), None, None),
        };
        let body = Bytes::from_static(b"1");
        let generation = cache.generation();
        for offset in 0..response_cache::MAX_ENTRIES {
            cache.insert(key(offset), body.clone(), generation);
        }
        assert!(cache.get(&key(0)).is_some());
        cache.insert(key(response_cache::MAX_ENTRIES), body.clone(), generation);
        assert_eq!(cache.len(), response_cache::MAX_ENTRIES);
        assert!(cache.get(&key(0)).is_some());
        assert!(cache.get(&key(1)).is_none());

        cache.clear();
        cache.insert(key(0), body, generation);
        assert_eq!(cache.len(), 0);
    }
}
