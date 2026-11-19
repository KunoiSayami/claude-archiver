-- API message id (message.id). Claude Code writes one JSONL line per content
-- block, and every line of one API response repeats the same usage, so token
-- stats must be deduplicated by this id. NULL for rows archived before this
-- migration until their source file is re-processed (--force).
ALTER TABLE messages ADD COLUMN message_id TEXT;
CREATE INDEX IF NOT EXISTS idx_messages_message_id ON messages(message_id);
