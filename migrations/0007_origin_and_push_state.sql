-- Multi-machine support for the upstream server (see README "Upstream server").
--
-- `origin` names the machine a row was pushed from; '' (or NULL for sessions)
-- means "archived locally". Plan and memory revisions are keyed by file name and
-- mtime, so two machines with e.g. a `global/MEMORY.md` would collide: the
-- origin becomes part of the unique key. SQLite cannot alter a UNIQUE
-- constraint, so both tables are rebuilt (ids are preserved).
ALTER TABLE sessions ADD COLUMN origin TEXT;

CREATE TABLE plan_files_new (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    origin      TEXT    NOT NULL DEFAULT '',
    slug        TEXT    NOT NULL,
    content     TEXT    NOT NULL,
    modified_at INTEGER NOT NULL,
    UNIQUE (origin, slug, modified_at)
);
INSERT INTO plan_files_new(id, slug, content, modified_at)
    SELECT id, slug, content, modified_at FROM plan_files;
DROP TABLE plan_files;
ALTER TABLE plan_files_new RENAME TO plan_files;

CREATE TABLE memory_files_new (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    origin      TEXT    NOT NULL DEFAULT '',
    scope       TEXT    NOT NULL,
    name        TEXT    NOT NULL,
    content     TEXT    NOT NULL,
    modified_at INTEGER NOT NULL,
    UNIQUE (origin, scope, name, modified_at)
);
INSERT INTO memory_files_new(id, scope, name, content, modified_at)
    SELECT id, scope, name, content, modified_at FROM memory_files;
DROP TABLE memory_files;
ALTER TABLE memory_files_new RENAME TO memory_files;

-- Per upstream URL, how far each table has been pushed (rowid / id cursors).
CREATE TABLE IF NOT EXISTS push_state (
    target  TEXT    NOT NULL,
    kind    TEXT    NOT NULL,
    last_id INTEGER NOT NULL,
    PRIMARY KEY (target, kind)
);
