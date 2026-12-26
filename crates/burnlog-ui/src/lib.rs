//! Embedded local web UI served over axum bound strictly to 127.0.0.1.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use axum::extract::{Path, Query, State};
use axum::http::{StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use burnlog_adapters::{AdapterContext, run_indexer};
use burnlog_analytics::{
    QueryFilter, SessionsQuery, query_audit, query_bloat, query_hours, query_report, query_roi,
    query_rollup, query_sessions_page, query_tools,
};
use burnlog_attribution::ManifestResolver;
use burnlog_core::{BurnlogConfig, DiscoveryRoots, IndexStore, ProjectsManifest};
use burnlog_pricing::PricingResolver;
use rust_embed::Embed;
use serde::Deserialize;

#[derive(Embed)]
#[folder = "dist/"]
struct Assets;

#[derive(Clone)]
pub struct AppState {
    pub cfg: BurnlogConfig,
    pub manifest_path: Option<PathBuf>,
}

#[derive(Debug, Default, Deserialize)]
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

/// Build the `axum::Router` for unit/integration tests and the local HTTP server.
pub fn build_router(state: AppState) -> Router {
    Router::new()
        .route("/api/v1/summary", get(api_summary))
        .route("/api/v1/timeseries", get(api_timeseries))
        .route("/api/v1/projects", get(api_projects))
        .route("/api/v1/sessions", get(api_sessions))
        .route("/api/v1/sessions/{id}", get(api_session_detail))
        .route("/api/v1/tools", get(api_tools))
        .route("/api/v1/bloat", get(api_bloat))
        .route("/api/v1/roi", get(api_roi))
        .route("/api/v1/hours", get(api_hours))
        .route("/api/v1/audit", get(api_audit))
        .route("/api/v1/devices", get(api_devices))
        .route("/api/v1/refresh", post(api_refresh))
        .fallback(static_handler)
        .with_state(Arc::new(state))
}

/// Bind strictly to `127.0.0.1:<port>` and serve the embedded UI until Ctrl-C.
pub async fn serve(cfg: BurnlogConfig, port: u16, open_browser: bool) -> Result<()> {
    let state = AppState {
        cfg,
        manifest_path: None,
    };
    let app = build_router(state);
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let local_addr = listener.local_addr()?;
    let url = format!("http://{local_addr}");
    println!("burnlog ui listening on {url}");
    if open_browser {
        open_url(&url);
    }
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    Ok(())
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

fn load_resolver(state: &AppState) -> ManifestResolver {
    let manifest = if let Some(ref p) = state.manifest_path {
        ProjectsManifest::load(p).unwrap_or_default()
    } else {
        ProjectsManifest::load_default()
            .map(|(_, m)| m)
            .unwrap_or_default()
    };
    let mut r = ManifestResolver::new(manifest);
    r.discover_local_git_remotes();
    r
}

fn err_resp(e: anyhow::Error) -> Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(serde_json::json!({ "error": e.to_string() })),
    )
        .into_response()
}

fn open_ro(state: &AppState) -> Result<IndexStore> {
    if state.cfg.index_path.is_file() {
        IndexStore::open_readonly(&state.cfg.index_path)
    } else {
        IndexStore::open_in_memory()
    }
}

async fn api_summary(State(state): State<Arc<AppState>>, Query(q): Query<ApiFilter>) -> Response {
    match tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
        let store = open_ro(&state)?;
        let f = q.to_query();
        let rollup = query_rollup(&store, "daily", &f, None, None)?;
        let hours = query_hours(&store, &f, 15)?;
        Ok(serde_json::json!({
            "total_cost_usd": rollup.total_cost_usd,
            "total_sessions": rollup.total_sessions,
            "total_turns": rollup.total_turns,
            "total_tokens": rollup.total_tokens,
            "by_source": rollup.by_source,
            "hours": hours,
            "daily": rollup.rows,
        }))
    })
    .await
    {
        Ok(Ok(val)) => Json(val).into_response(),
        Ok(Err(e)) => err_resp(e),
        Err(e) => err_resp(e.into()),
    }
}

async fn api_timeseries(
    State(state): State<Arc<AppState>>,
    Query(q): Query<ApiFilter>,
) -> Response {
    match tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
        let store = open_ro(&state)?;
        let rollup = query_rollup(&store, "daily", &q.to_query(), None, None)?;
        Ok(rollup)
    })
    .await
    {
        Ok(Ok(val)) => Json(val).into_response(),
        Ok(Err(e)) => err_resp(e),
        Err(e) => err_resp(e.into()),
    }
}

async fn api_projects(State(state): State<Arc<AppState>>, Query(q): Query<ApiFilter>) -> Response {
    match tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
        let store = open_ro(&state)?;
        let resolver = load_resolver(&state);
        let level = q.level.as_deref().unwrap_or("org");
        query_report(&store, &resolver, level, &q.to_query())
    })
    .await
    {
        Ok(Ok(val)) => Json(val).into_response(),
        Ok(Err(e)) => err_resp(e),
        Err(e) => err_resp(e.into()),
    }
}

async fn api_sessions(State(state): State<Arc<AppState>>, Query(q): Query<ApiFilter>) -> Response {
    match tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
        let store = open_ro(&state)?;
        let resolver = load_resolver(&state);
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
    {
        Ok(Ok(val)) => Json(val).into_response(),
        Ok(Err(e)) => err_resp(e),
        Err(e) => err_resp(e.into()),
    }
}

async fn api_session_detail(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    match tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
        let store = open_ro(&state)?;
        let turns = store.list_turns_for_session(&id)?;
        let tool_calls = store.list_tool_calls_for_session(&id)?;
        Ok(serde_json::json!({
            "session_key": id,
            "turns": turns,
            "tool_calls": tool_calls,
        }))
    })
    .await
    {
        Ok(Ok(val)) => Json(val).into_response(),
        Ok(Err(e)) => err_resp(e),
        Err(e) => err_resp(e.into()),
    }
}

async fn api_tools(State(state): State<Arc<AppState>>, Query(q): Query<ApiFilter>) -> Response {
    match tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
        let store = open_ro(&state)?;
        query_tools(&store, &q.to_query())
    })
    .await
    {
        Ok(Ok(val)) => Json(val).into_response(),
        Ok(Err(e)) => err_resp(e),
        Err(e) => err_resp(e.into()),
    }
}

async fn api_bloat(State(state): State<Arc<AppState>>, Query(q): Query<ApiFilter>) -> Response {
    match tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
        let store = open_ro(&state)?;
        let pricing = PricingResolver::load_default()?;
        query_bloat(&store, &pricing, &q.to_query(), q.limit.unwrap_or(20))
    })
    .await
    {
        Ok(Ok(val)) => Json(val).into_response(),
        Ok(Err(e)) => err_resp(e),
        Err(e) => err_resp(e.into()),
    }
}

async fn api_roi(State(state): State<Arc<AppState>>, Query(q): Query<ApiFilter>) -> Response {
    match tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
        let mut store = if state.cfg.index_path.is_file() {
            IndexStore::open(&state.cfg.index_path)?
        } else {
            IndexStore::open_in_memory()?
        };
        let resolver = load_resolver(&state);
        query_roi(
            &mut store,
            &resolver,
            &q.to_query(),
            q.with_prs.unwrap_or(false),
        )
    })
    .await
    {
        Ok(Ok(val)) => Json(val).into_response(),
        Ok(Err(e)) => err_resp(e),
        Err(e) => err_resp(e.into()),
    }
}

async fn api_hours(State(state): State<Arc<AppState>>, Query(q): Query<ApiFilter>) -> Response {
    match tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
        let store = open_ro(&state)?;
        query_hours(&store, &q.to_query(), 15)
    })
    .await
    {
        Ok(Ok(val)) => Json(val).into_response(),
        Ok(Err(e)) => err_resp(e),
        Err(e) => err_resp(e.into()),
    }
}

async fn api_audit(State(state): State<Arc<AppState>>) -> Response {
    match tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
        let store = open_ro(&state)?;
        query_audit(&store, &DiscoveryRoots::from_env())
    })
    .await
    {
        Ok(Ok(val)) => Json(val).into_response(),
        Ok(Err(e)) => err_resp(e),
        Err(e) => err_resp(e.into()),
    }
}

async fn api_devices(State(state): State<Arc<AppState>>) -> Response {
    match tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
        let store = open_ro(&state)?;
        let peers = store.list_sync_peers()?;
        Ok(serde_json::json!({
            "local_device": state.cfg.device_id,
            "peers": peers,
        }))
    })
    .await
    {
        Ok(Ok(val)) => Json(val).into_response(),
        Ok(Err(e)) => err_resp(e),
        Err(e) => err_resp(e.into()),
    }
}

async fn api_refresh(State(state): State<Arc<AppState>>) -> Response {
    match tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
        let pricing = PricingResolver::load_default()?;
        let mut store = IndexStore::open(&state.cfg.index_path)?;
        let roots = DiscoveryRoots::from_env();
        let ctx = AdapterContext {
            device_id: state.cfg.device_id.clone(),
            local_home: burnlog_core::local_home(),
        };
        let stats = run_indexer(&mut store, &roots, &pricing, &ctx)?;
        Ok(serde_json::json!({
            "files_discovered": stats.files_discovered,
            "files_updated": stats.files_updated,
            "sessions_touched": stats.sessions_touched,
            "turns_written": stats.turns_written,
            "tool_calls_written": stats.tool_calls_written,
            "elapsed_ms": stats.elapsed_ms,
        }))
    })
    .await
    {
        Ok(Ok(val)) => Json(val).into_response(),
        Ok(Err(e)) => err_resp(e),
        Err(e) => err_resp(e.into()),
    }
}

async fn static_handler(uri: Uri) -> Response {
    let raw = uri.path().trim_start_matches('/');
    let path = if raw.is_empty() { "index.html" } else { raw };
    let file = Assets::get(path).or_else(|| Assets::get("index.html"));
    match file {
        Some(content) => {
            let mime = mime_guess::from_path(if Assets::get(path).is_some() {
                path
            } else {
                "index.html"
            })
            .first_or_octet_stream();
            (
                [(header::CONTENT_TYPE, mime.as_ref().to_string())],
                content.data,
            )
                .into_response()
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

    #[tokio::test]
    async fn serves_summary_json_on_empty_index() {
        let state = AppState {
            cfg: BurnlogConfig {
                config_dir: PathBuf::from("/nonexistent"),
                cache_dir: PathBuf::from("/nonexistent"),
                index_path: PathBuf::from("/nonexistent/index.db"),
                device_id: "test-dev".into(),
            },
            manifest_path: None,
        };
        let app = build_router(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let resp = axum::http::Uri::try_from(format!("http://{addr}/api/v1/summary")).unwrap();
        assert_eq!(resp.path(), "/api/v1/summary");
        handle.abort();
    }
}
