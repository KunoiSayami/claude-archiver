-- Re-processing a source file used to re-insert all of its raw events, so the
-- table filled with exact copies. Collapse them (keeping the first of each),
-- then make the insert idempotent via a unique index + INSERT OR IGNORE.
-- Note: this deliberately drops "how many times an identical line repeated";
-- the source .jsonl files remain the only record of that.
DELETE FROM raw_events
 WHERE id NOT IN (
    SELECT MIN(id) FROM raw_events GROUP BY session_id, event_type, raw_json
 );

CREATE UNIQUE INDEX IF NOT EXISTS idx_raw_events_unique
    ON raw_events(session_id, event_type, raw_json);
