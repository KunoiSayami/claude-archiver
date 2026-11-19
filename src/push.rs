//! Client side of the upstream protocol (feature `upstream`): sends what the
//! local archive gained since the last successful push to an upstream server.
//!
//! Progress is a per-upstream cursor per table (`push_state`: the messages
//! rowid, or the id of raw events, plans and memories), advanced only after the
//! server acknowledged a batch. The local database is only read, never changed,
//! apart from those cursors, so it stays a complete standalone backup.
//! Known gap: a session title or message id that changes on an already-pushed
//! row is not re-sent until that session gets a new message.

use std::collections::HashMap;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use sqlx::FromRow;
use tracing::{debug, info};

use crate::db::Db;
use crate::types::MessageRow;
use crate::upstream::{
    Batch, MemoryIn, PROTOCOL_VERSION, PlanIn, ProjectIn, RawEventIn, SessionIn,
};

const MESSAGES_PER_BATCH: i64 = 200;
const RAW_EVENTS_PER_BATCH: i64 = 500;
const FILES_PER_BATCH: i64 = 50;
/// Soft cap on the payload of one request; a single larger row is still sent.
const BATCH_BYTES: usize = 8 * 1024 * 1024;

pub struct PushConfig {
    endpoint: String,
    target: String,
    token: String,
    origin: String,
    client: reqwest::Client,
}

impl PushConfig {
    pub fn new(base_url: &str, token: String, origin: String) -> Result<Self> {
        let base = base_url.trim_end_matches('/');
        anyhow::ensure!(
            base.starts_with("http://") || base.starts_with("https://"),
            "--push-url must start with http:// or https://"
        );
        anyhow::ensure!(!origin.is_empty(), "--origin must not be empty");
        if base.starts_with("http://") && !is_loopback_url(base) {
            tracing::warn!(
                "--push-url uses plain http to a non-loopback host: the token and your \
                 conversations are sent unencrypted"
            );
        }
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(300))
            .user_agent("claude-archiver")
            .build()?;
        Ok(Self {
            endpoint: format!("{base}/api/ingest"),
            target: base.to_string(),
            token,
            origin,
            client,
        })
    }
}

fn is_loopback_url(url: &str) -> bool {
    let host = url
        .split("://")
        .nth(1)
        .and_then(|r| r.split('/').next())
        .unwrap_or("");
    host.starts_with("localhost") || host.starts_with("127.") || host.starts_with("[::1]")
}

/// Machine name sent as `origin` unless `--origin` is given.
pub fn default_origin() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var("HOSTNAME").ok().filter(|s| !s.is_empty()))
        .unwrap_or_else(|| "unknown".to_string())
}

/// `projects` columns sent upstream: slug, repo_id, repo_remote.
type ProjectColumns = (String, Option<String>, Option<String>);

/// `sessions` columns sent upstream: id, project, ai_title, cwd, started_at.
type SessionColumns = (
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
);

#[derive(FromRow)]
struct PendingMessage {
    cursor: i64,
    #[sqlx(flatten)]
    row: MessageRow,
}

async fn cursor(db: &Db, target: &str, kind: &str) -> Result<i64> {
    let row: Option<(i64,)> =
        sqlx::query_as("SELECT last_id FROM push_state WHERE target = ? AND kind = ?")
            .bind(target)
            .bind(kind)
            .fetch_optional(db.pool())
            .await?;
    Ok(row.map_or(0, |(n,)| n))
}

/// Keeps the longest prefix within `budget` bytes (at least one item).
fn within_budget<T>(items: &mut Vec<T>, budget: usize, size: impl Fn(&T) -> usize) {
    let mut used = 0usize;
    let keep = items
        .iter()
        .take_while(|item| {
            let fits = used == 0 || used + size(item) <= budget;
            used += size(item);
            fits
        })
        .count();
    items.truncate(keep.max(1).min(items.len()));
}

/// Sends everything not yet acknowledged. Returns the number of messages,
/// raw events, plans and memories pushed; on error the cursors stay where the
/// last acknowledged batch left them, so the next call resumes.
pub async fn push_pending(db: &Db, cfg: &PushConfig) -> Result<usize> {
    let target = cfg.target.as_str();
    let mut total = 0usize;

    loop {
        let (c_msg, c_raw, c_plan, c_mem) = (
            cursor(db, target, "messages").await?,
            cursor(db, target, "raw_events").await?,
            cursor(db, target, "plans").await?,
            cursor(db, target, "memories").await?,
        );

        let mut messages: Vec<PendingMessage> = sqlx::query_as(
            "SELECT rowid AS cursor, uuid, session_id, parent_uuid, type AS msg_type, timestamp,
                    content_json, is_sidechain, message_id, model, stop_reason, input_tokens,
                    cache_creation_tokens, cache_read_tokens, output_tokens, NULL AS cwd
             FROM messages WHERE rowid > ? ORDER BY rowid LIMIT ?",
        )
        .bind(c_msg)
        .bind(MESSAGES_PER_BATCH)
        .fetch_all(db.pool())
        .await?;
        within_budget(&mut messages, BATCH_BYTES, |m| m.row.content_json.len());

        let mut raw: Vec<(i64, String, String, String)> = sqlx::query_as(
            "SELECT id, session_id, event_type, raw_json FROM raw_events
             WHERE id > ? ORDER BY id LIMIT ?",
        )
        .bind(c_raw)
        .bind(RAW_EVENTS_PER_BATCH)
        .fetch_all(db.pool())
        .await?;
        within_budget(&mut raw, BATCH_BYTES, |r| r.3.len());

        let mut plans: Vec<(i64, String, String, i64)> = sqlx::query_as(
            "SELECT id, slug, content, modified_at FROM plan_files
             WHERE origin = '' AND id > ? ORDER BY id LIMIT ?",
        )
        .bind(c_plan)
        .bind(FILES_PER_BATCH)
        .fetch_all(db.pool())
        .await?;
        within_budget(&mut plans, BATCH_BYTES, |p| p.2.len());

        let mut memories: Vec<(i64, String, String, String, i64)> = sqlx::query_as(
            "SELECT id, scope, name, content, modified_at FROM memory_files
             WHERE origin = '' AND id > ? ORDER BY id LIMIT ?",
        )
        .bind(c_mem)
        .bind(FILES_PER_BATCH)
        .fetch_all(db.pool())
        .await?;
        within_budget(&mut memories, BATCH_BYTES, |m| m.3.len());

        // Projects whose repository identity the upstream has not seen yet (found
        // later than their sessions, e.g. after --force) are sent on their own.
        let pushed: HashMap<String, String> =
            sqlx::query_as("SELECT slug, repo_id FROM push_projects WHERE target = ?")
                .bind(target)
                .fetch_all(db.pool())
                .await?
                .into_iter()
                .collect();
        let identified: Vec<ProjectColumns> = sqlx::query_as(
            "SELECT slug, repo_id, repo_remote FROM projects WHERE repo_id IS NOT NULL",
        )
        .fetch_all(db.pool())
        .await?;
        let unsynced: Vec<ProjectColumns> = identified
            .into_iter()
            .filter(|(slug, repo_id, _)| pushed.get(slug) != repo_id.as_ref())
            .collect();

        if messages.is_empty()
            && raw.is_empty()
            && plans.is_empty()
            && memories.is_empty()
            && unsynced.is_empty()
        {
            return Ok(total);
        }

        // Sessions the batch refers to (the server needs them for its foreign keys).
        let mut session_ids: Vec<&str> = messages
            .iter()
            .map(|m| m.row.session_id.as_str())
            .chain(raw.iter().map(|r| r.1.as_str()))
            .collect();
        session_ids.sort_unstable();
        session_ids.dedup();
        let session_rows: Vec<SessionColumns> = sqlx::query_as(
            "SELECT id, project, ai_title, cwd, started_at FROM sessions
                 WHERE id IN (SELECT value FROM json_each(?))",
        )
        .bind(serde_json::to_string(&session_ids)?)
        .fetch_all(db.pool())
        .await?;

        // The projects of this batch's sessions (identified or not), plus the unsynced.
        let mut project_slugs: Vec<&str> = session_rows.iter().map(|s| s.1.as_str()).collect();
        project_slugs.sort_unstable();
        project_slugs.dedup();
        let mut project_rows: Vec<ProjectColumns> = sqlx::query_as(
            "SELECT slug, repo_id, repo_remote FROM projects
             WHERE slug IN (SELECT value FROM json_each(?))",
        )
        .bind(serde_json::to_string(&project_slugs)?)
        .fetch_all(db.pool())
        .await?;
        let newly_synced = unsynced.len();
        for p in unsynced {
            if !project_rows.iter().any(|q| q.0 == p.0) {
                project_rows.push(p);
            }
        }

        let next = (
            messages.last().map_or(c_msg, |m| m.cursor),
            raw.last().map_or(c_raw, |r| r.0),
            plans.last().map_or(c_plan, |p| p.0),
            memories.last().map_or(c_mem, |m| m.0),
        );
        let count = messages.len() + raw.len() + plans.len() + memories.len() + newly_synced;

        let batch = Batch {
            version: PROTOCOL_VERSION,
            origin: cfg.origin.clone(),
            projects: project_rows
                .iter()
                .map(|(slug, repo_id, repo_remote)| ProjectIn {
                    slug: slug.clone(),
                    repo_id: repo_id.clone(),
                    repo_remote: repo_remote.clone(),
                })
                .collect(),
            sessions: session_rows
                .into_iter()
                .map(|(id, project, ai_title, cwd, started_at)| SessionIn {
                    id,
                    project,
                    ai_title,
                    cwd,
                    started_at,
                })
                .collect(),
            messages: messages.into_iter().map(|m| m.row).collect(),
            raw_events: raw
                .into_iter()
                .map(|(_, session_id, event_type, raw_json)| RawEventIn {
                    session_id,
                    event_type,
                    raw_json,
                })
                .collect(),
            plans: plans
                .into_iter()
                .map(|(_, slug, content, modified_at)| PlanIn {
                    slug,
                    content,
                    modified_at,
                })
                .collect(),
            memories: memories
                .into_iter()
                .map(|(_, scope, name, content, modified_at)| MemoryIn {
                    scope,
                    name,
                    content,
                    modified_at,
                })
                .collect(),
        };

        let response = cfg
            .client
            .post(&cfg.endpoint)
            .bearer_auth(&cfg.token)
            .json(&batch)
            .send()
            .await
            .context("could not reach the upstream server")?;
        let status = response.status();
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            bail!(
                "upstream rejected the batch: {status} {}",
                body.chars().take(200).collect::<String>()
            );
        }

        let mut tx = db.pool().begin().await?;
        for (slug, repo_id, _) in &project_rows {
            if let Some(repo_id) = repo_id {
                sqlx::query(
                    "INSERT INTO push_projects(target, slug, repo_id) VALUES(?,?,?)
                     ON CONFLICT(target, slug) DO UPDATE SET repo_id = excluded.repo_id",
                )
                .bind(target)
                .bind(slug)
                .bind(repo_id)
                .execute(&mut *tx)
                .await?;
            }
        }
        for (kind, last) in [
            ("messages", next.0),
            ("raw_events", next.1),
            ("plans", next.2),
            ("memories", next.3),
        ] {
            sqlx::query(
                "INSERT INTO push_state(target, kind, last_id) VALUES(?,?,?)
                 ON CONFLICT(target, kind) DO UPDATE SET last_id = excluded.last_id",
            )
            .bind(target)
            .bind(kind)
            .bind(last)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;

        debug!(count, "pushed batch");
        total += count;
        if total == count {
            info!(origin = %cfg.origin, "pushing to upstream");
        }
    }
}
