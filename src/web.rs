//! Local web dashboard for token usage stats (feature `web`).

use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::Html;
use axum::routing::get;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use tracing::{error, info, warn};

use crate::db::Db;
use crate::types::{CONTENT_LIMIT, MessageOut, SessionMeta, SessionRow, StatsGroup, StatsRow};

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

#[derive(Deserialize)]
struct MessagesQuery {
    #[serde(default)]
    offset: i64,
    limit: Option<i64>,
}

const DEFAULT_PAGE: i64 = 200;
const MAX_PAGE: i64 = 500;

#[derive(Serialize)]
struct MessagesResponse {
    total: i64,
    offset: i64,
    messages: Vec<MessageOut>,
}

async fn api_session(
    State(db): State<Arc<Db>>,
    Path(id): Path<String>,
) -> Result<Json<SessionMeta>, StatusCode> {
    match db.session_meta(&id).await.map_err(internal_error)? {
        Some(meta) => Ok(Json(meta)),
        None => Err(StatusCode::NOT_FOUND),
    }
}

async fn api_session_messages(
    State(db): State<Arc<Db>>,
    Path(id): Path<String>,
    Query(query): Query<MessagesQuery>,
) -> Result<Json<MessagesResponse>, StatusCode> {
    let offset = query.offset.max(0);
    let limit = query.limit.unwrap_or(DEFAULT_PAGE).clamp(1, MAX_PAGE);
    let (total, rows) = db
        .session_messages(&id, offset, limit)
        .await
        .map_err(internal_error)?;
    Ok(Json(MessagesResponse {
        total,
        offset,
        messages: rows
            .into_iter()
            .map(|m| m.into_output(Some(CONTENT_LIMIT)))
            .collect(),
    }))
}

/// Full, untruncated message (including image data) for "show full".
async fn api_message(
    State(db): State<Arc<Db>>,
    Path(uuid): Path<String>,
) -> Result<Json<MessageOut>, StatusCode> {
    match db.message(&uuid).await.map_err(internal_error)? {
        Some(m) => Ok(Json(m.into_output(None))),
        None => Err(StatusCode::NOT_FOUND),
    }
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
             exposes usage, project names and full conversation contents \
             (prompts, code, tool output) to anyone who can reach it"
        );
    }

    let db = Arc::new(db);
    let app = Router::new()
        .route("/", get(index))
        .route("/api/stats", get(api_stats))
        .route("/api/sessions", get(api_sessions))
        .route("/api/session/{id}", get(api_session))
        .route("/api/session/{id}/messages", get(api_session_messages))
        .route("/api/message/{uuid}", get(api_message))
        .with_state(Arc::clone(&db));

    let listener = tokio::net::TcpListener::bind(bind).await?;
    info!(url = %format!("http://{bind}/"), "serving dashboard — press Ctrl-C to stop");
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown)
        .await?;
    Ok(())
}
