-- Lets the web UI page through one session's messages without scanning the table.
CREATE INDEX IF NOT EXISTS idx_messages_session_ts ON messages(session_id, timestamp);
