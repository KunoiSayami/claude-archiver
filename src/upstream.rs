//! Central ingest server (feature `upstream`): archivers on other machines push
//! their sessions, messages, plans and memories here (see `push.rs`).
//!
//! Storage is chosen at startup: PostgreSQL (recommended) or SQLite. The API is
//! write-only; the read-only dashboard (`serve`) still reads a SQLite file only.

mod store;

use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::{DefaultBodyLimit, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use tracing::{error, info, warn};

use crate::types::MessageRow;
pub use store::Store;

/// Wire protocol version, bumped on incompatible changes to [`Batch`].
pub const PROTOCOL_VERSION: u32 = 2;

/// Largest request body accepted. One message can carry base64 images, so this
/// is generous; the client keeps batches around 8 MiB.
const MAX_BODY_BYTES: usize = 256 * 1024 * 1024;

const MIN_TOKEN_LEN: usize = 16;

/// A client project and, when known, which repository it is. The server merges
/// projects that share a `repo_id` (root commit hash) and keeps every project
/// without one separate per origin.
#[derive(Debug, Serialize, Deserialize)]
pub struct ProjectIn {
    pub slug: String,
    pub repo_id: Option<String>,
    pub repo_remote: Option<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct SessionIn {
    pub id: String,
    pub project: String,
    pub ai_title: Option<String>,
    pub cwd: Option<String>,
    pub started_at: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct RawEventIn {
    pub session_id: String,
    pub event_type: String,
    pub raw_json: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct PlanIn {
    pub slug: String,
    pub content: String,
    pub modified_at: i64,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct MemoryIn {
    pub scope: String,
    pub name: String,
    pub content: String,
    pub modified_at: i64,
}

/// One push. Every list is idempotent on the server, so a batch whose response
/// was lost can simply be sent again.
#[derive(Debug, Serialize, Deserialize)]
pub struct Batch {
    pub version: u32,
    /// Name of the sending machine. Self-reported (the token is shared), so it
    /// is a label, not an identity.
    pub origin: String,
    /// Projects the sessions below belong to, plus any whose identity was found
    /// since the last push. A session whose project is missing here is treated
    /// as unidentified.
    #[serde(default)]
    pub projects: Vec<ProjectIn>,
    #[serde(default)]
    pub sessions: Vec<SessionIn>,
    #[serde(default)]
    pub messages: Vec<MessageRow>,
    #[serde(default)]
    pub raw_events: Vec<RawEventIn>,
    #[serde(default)]
    pub plans: Vec<PlanIn>,
    #[serde(default)]
    pub memories: Vec<MemoryIn>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Accepted {
    pub projects: usize,
    pub sessions: usize,
    pub messages: usize,
    pub raw_events: usize,
    pub plans: usize,
    pub memories: usize,
}

struct AppState {
    store: Store,
    token: String,
}

/// Compares without an early exit so the response time does not leak how many
/// leading bytes of the token were right.
fn token_matches(expected: &str, given: &str) -> bool {
    let (a, b) = (expected.as_bytes(), given.as_bytes());
    let mut diff = a.len() ^ b.len();
    for (i, x) in a.iter().enumerate() {
        diff |= (x ^ b.get(i).copied().unwrap_or(0)) as usize;
    }
    diff == 0
}

fn authorized(state: &AppState, headers: &HeaderMap) -> bool {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .is_some_and(|given| token_matches(&state.token, given))
}

async fn healthz() -> &'static str {
    "ok"
}

async fn ingest(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(batch): Json<Batch>,
) -> Result<Json<Accepted>, (StatusCode, String)> {
    if !authorized(&state, &headers) {
        warn!("rejected ingest request: bad or missing token");
        return Err((StatusCode::UNAUTHORIZED, "invalid token".into()));
    }
    if batch.version != PROTOCOL_VERSION {
        return Err((
            StatusCode::BAD_REQUEST,
            format!(
                "unsupported protocol version {} (server speaks {PROTOCOL_VERSION})",
                batch.version
            ),
        ));
    }
    if batch.origin.is_empty() || batch.origin.len() > 128 {
        return Err((StatusCode::BAD_REQUEST, "origin must be 1-128 bytes".into()));
    }

    for p in &batch.projects {
        let bad = p.slug.is_empty()
            || p.slug.len() > 1024
            || p.repo_id
                .as_deref()
                .is_some_and(|id| !crate::identity::is_commit_hash(id))
            || p.repo_remote.as_deref().is_some_and(|r| r.len() > 2048);
        if bad {
            return Err((StatusCode::BAD_REQUEST, "invalid project entry".into()));
        }
    }

    match state.store.ingest(&batch).await {
        Ok(accepted) => {
            info!(origin = %batch.origin, ?accepted, "ingested batch");
            Ok(Json(accepted))
        }
        Err(e) => {
            // The cause (constraint, connection) stays in the log; the client
            // only needs to know to retry.
            error!(origin = %batch.origin, error = %format!("{e:#}"), "ingest failed");
            Err((StatusCode::INTERNAL_SERVER_ERROR, "ingest failed".into()))
        }
    }
}

/// Serve until `shutdown` completes. The caller owns closing the store.
pub async fn serve(
    store: Store,
    token: String,
    bind: SocketAddr,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        token.len() >= MIN_TOKEN_LEN,
        "the upstream token must be at least {MIN_TOKEN_LEN} characters"
    );
    if !bind.ip().is_loopback() {
        warn!(
            %bind,
            "not a loopback address: this server speaks plain HTTP, so the token and every \
             conversation pushed to it are readable on the wire; terminate TLS in a reverse \
             proxy in front of it"
        );
    }

    let state = Arc::new(AppState { store, token });
    let app = Router::new()
        .route("/healthz", get(healthz))
        .route("/api/ingest", post(ingest))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .with_state(Arc::clone(&state));

    let listener = tokio::net::TcpListener::bind(bind).await?;
    info!(%bind, "upstream server listening — press Ctrl-C to stop");
    let result = axum::serve(listener, app)
        .with_graceful_shutdown(shutdown)
        .await;
    // `axum::serve` consumed the router, so ours is the last reference.
    if let Some(state) = Arc::into_inner(state) {
        state.store.close().await;
    }
    Ok(result?)
}
