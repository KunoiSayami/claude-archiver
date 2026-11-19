-- PostgreSQL schema for the upstream server. Mirrors the SQLite archive
-- (migrations/0001..0007) so a dashboard/stats port can reuse the same queries.
-- Timestamps stay TEXT (ISO-8601 as written by Claude Code), like SQLite.
-- slug is the upstream's own key: the first-seen slug of a repository, or
-- "<origin>:<slug>" when the repository could not be identified.
-- repo_id is the repository's root commit hash.
CREATE TABLE projects (
    slug        TEXT PRIMARY KEY,
    cwd         TEXT,
    repo_id     TEXT,
    repo_remote TEXT
);
CREATE UNIQUE INDEX idx_projects_repo_id ON projects(repo_id) WHERE repo_id IS NOT NULL;

CREATE TABLE sessions (
    id         TEXT PRIMARY KEY,
    project    TEXT NOT NULL REFERENCES projects(slug),
    ai_title   TEXT,
    cwd        TEXT,
    started_at TEXT,
    origin     TEXT
);

CREATE TABLE messages (
    uuid                  TEXT PRIMARY KEY,
    session_id            TEXT NOT NULL REFERENCES sessions(id),
    parent_uuid           TEXT,
    type                  TEXT NOT NULL,
    timestamp             TEXT NOT NULL,
    content_json          TEXT NOT NULL,
    is_sidechain          BIGINT NOT NULL DEFAULT 0,
    model                 TEXT,
    stop_reason           TEXT,
    input_tokens          BIGINT,
    cache_creation_tokens BIGINT,
    cache_read_tokens     BIGINT,
    output_tokens         BIGINT,
    message_id            TEXT
);
CREATE INDEX idx_messages_message_id ON messages(message_id);
CREATE INDEX idx_messages_session_ts ON messages(session_id, timestamp);

CREATE TABLE raw_events (
    id         BIGSERIAL PRIMARY KEY,
    session_id TEXT NOT NULL,
    event_type TEXT NOT NULL,
    raw_json   TEXT NOT NULL
);
-- md5(): a btree entry is limited to ~2.7 kB, raw events can be much larger.
CREATE UNIQUE INDEX idx_raw_events_unique ON raw_events(session_id, event_type, md5(raw_json));

CREATE TABLE plan_files (
    id          BIGSERIAL PRIMARY KEY,
    origin      TEXT   NOT NULL DEFAULT '',
    slug        TEXT   NOT NULL,
    content     TEXT   NOT NULL,
    modified_at BIGINT NOT NULL,
    UNIQUE (origin, slug, modified_at)
);

CREATE TABLE memory_files (
    id          BIGSERIAL PRIMARY KEY,
    origin      TEXT   NOT NULL DEFAULT '',
    scope       TEXT   NOT NULL,
    name        TEXT   NOT NULL,
    content     TEXT   NOT NULL,
    modified_at BIGINT NOT NULL,
    UNIQUE (origin, scope, name, modified_at)
);
