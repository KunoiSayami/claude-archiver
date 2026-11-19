//! Local web dashboard for token usage stats (feature `web`).

use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::Html;
use axum::routing::get;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use tracing::{error, info, warn};

use crate::db::Db;
use crate::types::{SessionRow, StatsGroup, StatsRow};

const INDEX_HTML: &str = include_str!("web/index.html");

#[derive(Deserialize)]
struct StatsQuery {
    #[serde(default)]
    by: StatsGroup,
    since: Option<String>,
    /// Exclusive upper bound (`YYYY-MM-DD` or a full timestamp).
    until: Option<String>,
}

#[derive(Deserialize)]
struct SessionsQuery {
    since: Option<String>,
    until: Option<String>,
}

const SESSION_LIMIT: i64 = 500;

#[derive(Serialize)]
struct StatsResponse {
    rows: Vec<StatsRow>,
    /// Assistant rows without a message id; totals are overcounted while > 0.
    missing_message_id: i64,
}

async fn index() -> Html<&'static str> {
    Html(INDEX_HTML)
}

async fn api_stats(
    State(db): State<Arc<Db>>,
    Query(query): Query<StatsQuery>,
) -> Result<Json<StatsResponse>, StatusCode> {
    let rows = db
        .token_stats(query.by, query.since.as_deref(), query.until.as_deref())
        .await
        .map_err(internal_error)?;
    let missing_message_id = db
        .count_missing_message_id()
        .await
        .map_err(internal_error)?;
    Ok(Json(StatsResponse {
        rows,
        missing_message_id,
    }))
}

async fn api_sessions(
    State(db): State<Arc<Db>>,
    Query(query): Query<SessionsQuery>,
) -> Result<Json<Vec<SessionRow>>, StatusCode> {
    db.session_stats(
        query.since.as_deref(),
        query.until.as_deref(),
        SESSION_LIMIT,
    )
    .await
    .map(Json)
    .map_err(internal_error)
}

fn internal_error(e: anyhow::Error) -> StatusCode {
    error!(error = %e, "request failed");
    StatusCode::INTERNAL_SERVER_ERROR
}

/// Serve until `shutdown` completes. The caller owns closing the database.
pub async fn serve(
    db: Db,
    bind: SocketAddr,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> anyhow::Result<()> {
    if !bind.ip().is_loopback() {
        warn!(
            %bind,
            "not a loopback address: the dashboard has no authentication and \
             exposes project names and usage to anyone who can reach it"
        );
    }

    let db = Arc::new(db);
    let app = Router::new()
        .route("/", get(index))
        .route("/api/stats", get(api_stats))
        .route("/api/sessions", get(api_sessions))
        .with_state(Arc::clone(&db));

    let listener = tokio::net::TcpListener::bind(bind).await?;
    info!(url = %format!("http://{bind}/"), "serving dashboard — press Ctrl-C to stop");
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown)
        .await?;
    Ok(())
}
