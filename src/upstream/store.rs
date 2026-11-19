//! Storage behind the upstream server: SQLite (the same file layout the local
//! archiver and dashboard use) or PostgreSQL. Both run the same SQL; only the
//! connection and migrations differ.

use std::path::Path;

use anyhow::{Context, Result};
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;
use tracing::info;

use super::{Accepted, Batch};
use crate::db::Db;

// `$n` placeholders work on both backends. ON CONFLICT without a target ignores
// any unique-constraint violation (raw_events' unique index differs per backend).
const UPSERT_PROJECT: &str = "INSERT INTO projects(slug) VALUES($1) ON CONFLICT(slug) DO NOTHING";
const UPSERT_SESSION: &str = "INSERT INTO sessions(id, project, ai_title, cwd, started_at, origin)
     VALUES($1, $2, $3, $4, $5, $6)
     ON CONFLICT(id) DO UPDATE SET
       ai_title   = COALESCE(excluded.ai_title, sessions.ai_title),
       cwd        = COALESCE(excluded.cwd, sessions.cwd),
       started_at = COALESCE(sessions.started_at, excluded.started_at),
       origin     = COALESCE(sessions.origin, excluded.origin)";
const UPSERT_MESSAGE: &str = "INSERT INTO messages(
        uuid, session_id, parent_uuid, type, timestamp, content_json, is_sidechain,
        model, stop_reason, input_tokens, cache_creation_tokens, cache_read_tokens,
        output_tokens, message_id)
     VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14)
     ON CONFLICT(uuid) DO UPDATE SET
        message_id = COALESCE(excluded.message_id, messages.message_id)";
const INSERT_RAW_EVENT: &str = "INSERT INTO raw_events(session_id, event_type, raw_json)
     VALUES($1,$2,$3) ON CONFLICT DO NOTHING";
const INSERT_PLAN: &str = "INSERT INTO plan_files(origin, slug, content, modified_at)
     VALUES($1,$2,$3,$4) ON CONFLICT DO NOTHING";
const INSERT_MEMORY: &str = "INSERT INTO memory_files(origin, scope, name, content, modified_at)
     VALUES($1,$2,$3,$4,$5) ON CONFLICT DO NOTHING";

pub enum Store {
    Sqlite(Db),
    Postgres(PgPool),
}

/// Runs the whole batch in one transaction on whichever pool `$pool` is.
macro_rules! ingest_with {
    ($pool:expr, $batch:expr) => {{
        let batch: &Batch = $batch;
        let mut tx = $pool.begin().await?;
        for s in &batch.sessions {
            sqlx::query(UPSERT_PROJECT)
                .bind(&s.project)
                .execute(&mut *tx)
                .await?;
            sqlx::query(UPSERT_SESSION)
                .bind(&s.id)
                .bind(&s.project)
                .bind(&s.ai_title)
                .bind(&s.cwd)
                .bind(&s.started_at)
                .bind(&batch.origin)
                .execute(&mut *tx)
                .await?;
        }
        for m in &batch.messages {
            sqlx::query(UPSERT_MESSAGE)
                .bind(&m.uuid)
                .bind(&m.session_id)
                .bind(&m.parent_uuid)
                .bind(&m.msg_type)
                .bind(&m.timestamp)
                .bind(&m.content_json)
                .bind(m.is_sidechain as i64)
                .bind(&m.model)
                .bind(&m.stop_reason)
                .bind(m.input_tokens)
                .bind(m.cache_creation_tokens)
                .bind(m.cache_read_tokens)
                .bind(m.output_tokens)
                .bind(&m.message_id)
                .execute(&mut *tx)
                .await?;
        }
        for e in &batch.raw_events {
            sqlx::query(INSERT_RAW_EVENT)
                .bind(&e.session_id)
                .bind(&e.event_type)
                .bind(&e.raw_json)
                .execute(&mut *tx)
                .await?;
        }
        for p in &batch.plans {
            sqlx::query(INSERT_PLAN)
                .bind(&batch.origin)
                .bind(&p.slug)
                .bind(&p.content)
                .bind(p.modified_at)
                .execute(&mut *tx)
                .await?;
        }
        for m in &batch.memories {
            sqlx::query(INSERT_MEMORY)
                .bind(&batch.origin)
                .bind(&m.scope)
                .bind(&m.name)
                .bind(&m.content)
                .bind(m.modified_at)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
    }};
}

impl Store {
    /// PostgreSQL if `database_url` is given (`postgres://…`), else the SQLite
    /// file at `sqlite_path`.
    pub async fn open(database_url: Option<&str>, sqlite_path: &Path) -> Result<Self> {
        let Some(url) = database_url else {
            info!(db = %sqlite_path.display(), "upstream storage: SQLite");
            return Ok(Self::Sqlite(Db::open(sqlite_path).await?));
        };
        anyhow::ensure!(
            url.starts_with("postgres://") || url.starts_with("postgresql://"),
            "--database-url must be a postgres:// or postgresql:// URL \
             (omit it to use the SQLite file given by --db)"
        );
        // The URL holds the password, so it is never logged or put in an error.
        let pool = PgPoolOptions::new()
            .max_connections(8)
            .connect(url)
            .await
            .context("cannot connect to PostgreSQL (check --database-url)")?;
        sqlx::migrate!("./migrations_pg")
            .run(&pool)
            .await
            .context("PostgreSQL migration failed")?;
        info!("upstream storage: PostgreSQL");
        Ok(Self::Postgres(pool))
    }

    pub async fn ingest(&self, batch: &Batch) -> Result<Accepted> {
        match self {
            Self::Sqlite(db) => ingest_with!(db.pool(), batch),
            Self::Postgres(pool) => ingest_with!(pool, batch),
        }
        Ok(Accepted {
            sessions: batch.sessions.len(),
            messages: batch.messages.len(),
            raw_events: batch.raw_events.len(),
            plans: batch.plans.len(),
            memories: batch.memories.len(),
        })
    }

    pub async fn close(self) {
        match self {
            Self::Sqlite(db) => db.close().await,
            Self::Postgres(pool) => pool.close().await,
        }
    }
}
