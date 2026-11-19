use anyhow::Result;
use sqlx::SqlitePool;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use std::path::Path;
use std::str::FromStr;

use crate::types::{MessageRow, SessionRow, StatsGroup, StatsRow};
#[cfg(feature = "web")]
use crate::types::{SessionMeta, StoredMessage};

/// One row per API response (see migration 0004), shared by the stats queries.
///
/// Every content-block line of a response repeats the same usage, so rows are
/// grouped by `message_id` and the counters are the max over the group. Forked
/// or resumed sessions copy history under new uuids with the same message id; a
/// response is attributed to the session that started first (`owner` sorts by
/// `started_at`), not to an arbitrary copy.
const DEDUP_CTE: &str = "WITH agg AS (
        SELECT COALESCE(m.message_id, m.uuid)                     AS mid,
               MIN(COALESCE(s.started_at, '') || '|' || m.session_id) AS owner,
               MIN(m.model)                 AS model,
               MIN(m.timestamp)             AS ts,
               MAX(m.input_tokens)          AS i,
               MAX(m.cache_creation_tokens) AS cc,
               MAX(m.cache_read_tokens)     AS cr,
               MAX(m.output_tokens)         AS o
        FROM messages m
        LEFT JOIN sessions s ON s.id = m.session_id
        WHERE m.type = 'assistant'
          AND m.input_tokens IS NOT NULL
          AND COALESCE(m.model, '') <> '<synthetic>'
        GROUP BY mid
     ), dedup AS (
        SELECT agg.*, substr(owner, instr(owner, '|') + 1) AS session_id FROM agg
     )";

#[derive(Clone)]
pub struct Db {
    pool: SqlitePool,
}

impl Db {
    pub async fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }

        let url = format!("sqlite://{}?mode=rwc", path.display());
        let options = SqliteConnectOptions::from_str(&url)?
            .journal_mode(SqliteJournalMode::Wal)
            .foreign_keys(true);
        let pool = SqlitePoolOptions::new().connect_with(options).await?;

        sqlx::migrate!("./migrations").run(&pool).await?;

        Ok(Self { pool })
    }

    #[allow(unused)]
    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    pub async fn close(self) {
        self.pool.close().await;
    }

    pub async fn upsert_project(&self, slug: &str, cwd: Option<&str>) -> Result<()> {
        sqlx::query(
            "INSERT INTO projects(slug, cwd) VALUES(?, ?)
             ON CONFLICT(slug) DO UPDATE SET cwd = excluded.cwd",
        )
        .bind(slug)
        .bind(cwd)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Whether the project already has a repository identity.
    #[cfg(feature = "upstream")]
    pub async fn project_has_identity(&self, slug: &str) -> Result<bool> {
        let row: Option<(Option<String>,)> =
            sqlx::query_as("SELECT repo_id FROM projects WHERE slug = ?")
                .bind(slug)
                .fetch_optional(&self.pool)
                .await?;
        Ok(matches!(row, Some((Some(_),))))
    }

    #[cfg(feature = "upstream")]
    pub async fn set_project_identity(
        &self,
        slug: &str,
        repo_id: &str,
        remote: Option<&str>,
    ) -> Result<()> {
        sqlx::query("UPDATE projects SET repo_id = ?, repo_remote = ? WHERE slug = ?")
            .bind(repo_id)
            .bind(remote)
            .bind(slug)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn upsert_session(
        &self,
        id: &str,
        project: &str,
        cwd: Option<&str>,
        started_at: Option<&str>,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO sessions(id, project, cwd, started_at)
             VALUES(?, ?, ?, ?)
             ON CONFLICT(id) DO UPDATE SET
               cwd        = COALESCE(excluded.cwd, sessions.cwd),
               started_at = COALESCE(sessions.started_at, excluded.started_at)",
        )
        .bind(id)
        .bind(project)
        .bind(cwd)
        .bind(started_at)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn update_session_title(&self, id: &str, title: &str) -> Result<()> {
        sqlx::query("UPDATE sessions SET ai_title = ? WHERE id = ?")
            .bind(title)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn upsert_message(&self, row: &MessageRow) -> Result<()> {
        let is_sidechain = row.is_sidechain as i64;
        sqlx::query(
            "INSERT OR IGNORE INTO messages(
                uuid, session_id, parent_uuid, type, timestamp,
                content_json, is_sidechain, model, stop_reason,
                input_tokens, cache_creation_tokens, cache_read_tokens, output_tokens,
                message_id
             ) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?)
             ON CONFLICT(uuid) DO UPDATE SET
                message_id = COALESCE(excluded.message_id, messages.message_id)",
        )
        .bind(&row.uuid)
        .bind(&row.session_id)
        .bind(&row.parent_uuid)
        .bind(&row.msg_type)
        .bind(&row.timestamp)
        .bind(&row.content_json)
        .bind(is_sidechain)
        .bind(&row.model)
        .bind(&row.stop_reason)
        .bind(row.input_tokens)
        .bind(row.cache_creation_tokens)
        .bind(row.cache_read_tokens)
        .bind(row.output_tokens)
        .bind(&row.message_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Token usage aggregated per group, deduplicated by API message id.
    ///
    /// Rows without a `message_id` (archived before migration 0004 and not yet
    /// re-processed) fall back to their own uuid, so they are not deduplicated.
    pub async fn token_stats(
        &self,
        group_by: StatsGroup,
        since: Option<&str>,
        until: Option<&str>,
    ) -> Result<Vec<StatsRow>> {
        let key = group_by.sql_expr();
        let sql = format!(
            "{DEDUP_CTE}
             SELECT COALESCE({key}, 'unknown') AS key,
                    COUNT(*) AS responses,
                    COALESCE(SUM(i), 0)  AS input,
                    COALESCE(SUM(cc), 0) AS cache_creation,
                    COALESCE(SUM(cr), 0) AS cache_read,
                    COALESCE(SUM(o), 0)  AS output
             FROM dedup
             LEFT JOIN sessions s ON s.id = dedup.session_id
             WHERE (?1 IS NULL OR ts >= ?1) AND (?2 IS NULL OR ts < ?2)
             GROUP BY 1
             ORDER BY 1"
        );
        // `key` is a fixed string from `StatsGroup::sql_expr`, never user input.
        let rows = sqlx::query_as::<_, StatsRow>(sqlx::AssertSqlSafe(sql))
            .bind(since)
            .bind(until)
            .fetch_all(&self.pool)
            .await?;
        Ok(rows)
    }

    /// Per-session usage within `[since, until)`, largest total input first.
    pub async fn session_stats(
        &self,
        since: Option<&str>,
        until: Option<&str>,
        limit: i64,
    ) -> Result<Vec<SessionRow>> {
        let sql = format!(
            "{DEDUP_CTE}
             SELECT dedup.session_id AS session_id,
                    s.project        AS project,
                    s.ai_title       AS title,
                    COUNT(*)         AS responses,
                    COALESCE(SUM(i), 0)  AS input,
                    COALESCE(SUM(cc), 0) AS cache_creation,
                    COALESCE(SUM(cr), 0) AS cache_read,
                    COALESCE(SUM(o), 0)  AS output,
                    MIN(ts) AS first_ts,
                    MAX(ts) AS last_ts
             FROM dedup
             JOIN sessions s ON s.id = dedup.session_id
             WHERE (?1 IS NULL OR ts >= ?1) AND (?2 IS NULL OR ts < ?2)
             GROUP BY dedup.session_id
             ORDER BY SUM(i + cc + cr) DESC
             LIMIT ?3"
        );
        // `DEDUP_CTE` is a constant; every value is bound.
        let rows = sqlx::query_as::<_, SessionRow>(sqlx::AssertSqlSafe(sql))
            .bind(since)
            .bind(until)
            .bind(limit)
            .fetch_all(&self.pool)
            .await?;
        Ok(rows)
    }

    /// Header data and usage totals of one session.
    #[cfg(feature = "web")]
    pub async fn session_meta(&self, id: &str) -> Result<Option<SessionMeta>> {
        let sql = format!(
            "{DEDUP_CTE}
             SELECT s.id AS id, s.project AS project, s.ai_title AS title, s.cwd AS cwd,
                    s.started_at AS started_at,
                    (SELECT COUNT(*) FROM messages mm WHERE mm.session_id = s.id) AS message_count,
                    COALESCE(u.responses, 0)      AS responses,
                    COALESCE(u.input, 0)          AS input,
                    COALESCE(u.cache_creation, 0) AS cache_creation,
                    COALESCE(u.cache_read, 0)     AS cache_read,
                    COALESCE(u.output, 0)         AS output,
                    u.first_ts AS first_ts,
                    u.last_ts  AS last_ts
             FROM sessions s
             LEFT JOIN (
                SELECT session_id, COUNT(*) AS responses, SUM(i) AS input, SUM(cc) AS cache_creation,
                       SUM(cr) AS cache_read, SUM(o) AS output, MIN(ts) AS first_ts, MAX(ts) AS last_ts
                FROM dedup WHERE session_id = ?1 GROUP BY session_id
             ) u ON u.session_id = s.id
             WHERE s.id = ?1"
        );
        // `DEDUP_CTE` is a constant; the id is bound.
        let row = sqlx::query_as::<_, SessionMeta>(sqlx::AssertSqlSafe(sql))
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row)
    }

    /// One page of a session's messages in conversation order, plus the total.
    #[cfg(feature = "web")]
    pub async fn session_messages(
        &self,
        id: &str,
        offset: i64,
        limit: i64,
    ) -> Result<(i64, Vec<StoredMessage>)> {
        let (total,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM messages WHERE session_id = ?")
            .bind(id)
            .fetch_one(&self.pool)
            .await?;
        let rows = sqlx::query_as::<_, StoredMessage>(
            "SELECT uuid, parent_uuid, type AS kind, timestamp, content_json, is_sidechain,
                    model, stop_reason, input_tokens, cache_creation_tokens,
                    cache_read_tokens, output_tokens, message_id
             FROM messages WHERE session_id = ?1
             ORDER BY timestamp, rowid LIMIT ?2 OFFSET ?3",
        )
        .bind(id)
        .bind(limit)
        .bind(offset)
        .fetch_all(&self.pool)
        .await?;
        Ok((total, rows))
    }

    /// A single message with its content untouched (for "show full" and images).
    #[cfg(feature = "web")]
    pub async fn message(&self, uuid: &str) -> Result<Option<StoredMessage>> {
        let row = sqlx::query_as::<_, StoredMessage>(
            "SELECT uuid, parent_uuid, type AS kind, timestamp, content_json, is_sidechain,
                    model, stop_reason, input_tokens, cache_creation_tokens,
                    cache_read_tokens, output_tokens, message_id
             FROM messages WHERE uuid = ?",
        )
        .bind(uuid)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row)
    }

    /// Assign reconstructed ids to assistant rows that still have no `message_id`.
    ///
    /// All content-block lines of one API response share the same usage, so rows
    /// of one session with the same model and usage counters are treated as one
    /// response. The `legacy:` prefix keeps these ids apart from real ones, and a
    /// later re-process of the source file replaces them with the real id.
    /// Returns the number of rows updated.
    pub async fn backfill_message_ids(&self) -> Result<u64> {
        let result = sqlx::query(
            "UPDATE messages SET message_id =
                'legacy:' || session_id || ':' || COALESCE(model, '') || ':' ||
                input_tokens || '/' || cache_creation_tokens || '/' ||
                cache_read_tokens || '/' || output_tokens
             WHERE type = 'assistant'
               AND input_tokens IS NOT NULL
               AND message_id IS NULL",
        )
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected())
    }

    /// Number of assistant rows that still lack a `message_id`.
    pub async fn count_missing_message_id(&self) -> Result<i64> {
        let (n,): (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM messages
             WHERE type = 'assistant' AND input_tokens IS NOT NULL AND message_id IS NULL",
        )
        .fetch_one(&self.pool)
        .await?;
        Ok(n)
    }

    pub async fn insert_raw_event(
        &self,
        session_id: &str,
        event_type: &str,
        raw_json: &str,
    ) -> Result<()> {
        // Idempotent: re-processing a file must not duplicate its events
        // (unique index from migration 0005). The key is every column, so there
        // is nothing to update. Naming the conflict target, unlike OR IGNORE,
        // still reports other constraint violations such as NOT NULL.
        sqlx::query(
            "INSERT INTO raw_events(session_id, event_type, raw_json) VALUES(?,?,?)
             ON CONFLICT(session_id, event_type, raw_json) DO NOTHING",
        )
        .bind(session_id)
        .bind(event_type)
        .bind(raw_json)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn is_file_known(&self, path: &str) -> Result<bool> {
        let row: Option<(i64,)> =
            sqlx::query_as("SELECT modified_at FROM processed_files WHERE path = ?")
                .bind(path)
                .fetch_optional(&self.pool)
                .await?;
        Ok(row.is_some())
    }

    pub async fn is_file_current(&self, path: &str, mtime: u64) -> Result<bool> {
        let mtime = mtime as i64;
        let row: Option<(i64,)> =
            sqlx::query_as("SELECT modified_at FROM processed_files WHERE path = ?")
                .bind(path)
                .fetch_optional(&self.pool)
                .await?;
        Ok(row.map(|(m,)| m) == Some(mtime))
    }

    pub async fn mark_file_processed(&self, path: &str, mtime: u64) -> Result<()> {
        let mtime = mtime as i64;
        sqlx::query(
            "INSERT INTO processed_files(path, modified_at) VALUES(?,?)
             ON CONFLICT(path) DO UPDATE SET modified_at = excluded.modified_at",
        )
        .bind(path)
        .bind(mtime)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn insert_plan_revision(&self, slug: &str, content: &str, mtime: u64) -> Result<()> {
        let mtime = mtime as i64;
        sqlx::query(
            "INSERT INTO plan_files(slug, content, modified_at) VALUES(?,?,?)
             ON CONFLICT(origin, slug, modified_at) DO NOTHING",
        )
        .bind(slug)
        .bind(content)
        .bind(mtime)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn is_plan_current(&self, slug: &str, mtime: u64) -> Result<bool> {
        let mtime = mtime as i64;
        let row: Option<(i64,)> = sqlx::query_as(
            "SELECT modified_at FROM plan_files WHERE origin = '' AND slug = ? AND modified_at = ?",
        )
        .bind(slug)
        .bind(mtime)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.is_some())
    }

    pub async fn insert_memory_revision(
        &self,
        scope: &str,
        name: &str,
        content: &str,
        mtime: u64,
    ) -> Result<()> {
        let mtime = mtime as i64;
        sqlx::query(
            "INSERT INTO memory_files(scope, name, content, modified_at) VALUES(?,?,?,?)
             ON CONFLICT(origin, scope, name, modified_at) DO NOTHING",
        )
        .bind(scope)
        .bind(name)
        .bind(content)
        .bind(mtime)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn is_memory_current(&self, scope: &str, name: &str, mtime: u64) -> Result<bool> {
        let mtime = mtime as i64;
        let row: Option<(i64,)> = sqlx::query_as(
            "SELECT modified_at FROM memory_files WHERE origin = '' AND scope = ? AND name = ? AND modified_at = ?",
        )
        .bind(scope)
        .bind(name)
        .bind(mtime)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.is_some())
    }
}
