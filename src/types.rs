use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

/// Top-level discriminant — we first parse only the "type" field,
/// then branch to the concrete struct.
#[derive(Debug, Deserialize)]
pub struct EventKind {
    #[serde(rename = "type")]
    pub kind: String,
}

// ── User message ────────────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserEvent {
    pub uuid: String,
    #[serde(default)]
    pub parent_uuid: Option<String>,
    pub session_id: String,
    pub timestamp: String,
    #[serde(default)]
    pub is_sidechain: bool,
    pub message: UserMessage,
    #[serde(default)]
    pub cwd: Option<String>,
    #[allow(unused)]
    #[serde(default)]
    pub slug: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct UserMessage {
    #[serde(default, deserialize_with = "deserialize_content")]
    pub content: Vec<ContentBlock>,
}

/// `content` may be a JSON array of blocks OR a plain string.
/// Normalise a bare string into a single text ContentBlock.
fn deserialize_content<'de, D>(de: D) -> Result<Vec<ContentBlock>, D::Error>
where
    D: Deserializer<'de>,
{
    let v = Value::deserialize(de)?;
    match v {
        Value::Array(arr) => {
            serde_json::from_value(Value::Array(arr)).map_err(serde::de::Error::custom)
        }
        Value::String(s) => Ok(vec![ContentBlock {
            kind: "text".to_string(),
            text: Some(s),
            extra: serde_json::Map::new(),
        }]),
        Value::Null => Ok(vec![]),
        other => Err(serde::de::Error::custom(format!(
            "unexpected content type: {}",
            other
        ))),
    }
}

// ── Assistant message ────────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssistantEvent {
    pub uuid: String,
    #[serde(default)]
    pub parent_uuid: Option<String>,
    pub session_id: String,
    pub timestamp: String,
    #[serde(default)]
    pub is_sidechain: bool,
    pub message: AssistantMessage,
    #[serde(default)]
    pub cwd: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssistantMessage {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub content: Vec<ContentBlock>,
    #[serde(default)]
    pub stop_reason: Option<String>,
    #[serde(default)]
    pub usage: Option<Usage>,
}

// ── Content blocks ────────────────────────────────────────────────────────────

/// We store the whole content array as JSON, but we also need to be able
/// to serialize it back, so derive Serialize too.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContentBlock {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub text: Option<String>,
    // tool_use / tool_result fields kept as raw value to avoid schema churn
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

// ── Token usage ───────────────────────────────────────────────────────────────

#[derive(Debug, Deserialize, Default)]
pub struct Usage {
    #[serde(default)]
    pub input_tokens: i64,
    #[serde(default)]
    pub cache_creation_input_tokens: i64,
    #[serde(default)]
    pub cache_read_input_tokens: i64,
    #[serde(default)]
    pub output_tokens: i64,
}

// ── ai-title event ────────────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiTitleEvent {
    pub session_id: String,
    pub ai_title: String,
}

// ── Parsed row ready for DB insertion ────────────────────────────────────────

#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "upstream", derive(sqlx::FromRow))]
pub struct MessageRow {
    pub uuid: String,
    pub session_id: String,
    pub parent_uuid: Option<String>,
    pub msg_type: String,
    pub timestamp: String,
    pub content_json: String,
    pub is_sidechain: bool,
    pub message_id: Option<String>,
    pub model: Option<String>,
    pub stop_reason: Option<String>,
    pub input_tokens: Option<i64>,
    pub cache_creation_tokens: Option<i64>,
    pub cache_read_tokens: Option<i64>,
    pub output_tokens: Option<i64>,
    #[allow(unused)]
    pub cwd: Option<String>,
}

// ── Token stats ───────────────────────────────────────────────────────────────

#[derive(Debug, Default, Clone, Copy, clap::ValueEnum, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StatsGroup {
    #[default]
    Model,
    Day,
    Project,
    Session,
    /// `YYYY-MM-DDTHH` (UTC)
    Hour,
}

impl StatsGroup {
    /// SQL expression (over the `dedup` CTE joined with `sessions s`).
    /// Only ever one of these fixed strings, never user input.
    pub fn sql_expr(self) -> &'static str {
        match self {
            Self::Model => "dedup.model",
            Self::Day => "substr(dedup.ts, 1, 10)",
            Self::Project => "s.project",
            Self::Session => "dedup.session_id",
            Self::Hour => "substr(dedup.ts, 1, 13)",
        }
    }
}

#[derive(Debug, sqlx::FromRow, Serialize)]
pub struct StatsRow {
    key: String,
    responses: i64,
    input: i64,
    cache_creation: i64,
    cache_read: i64,
    output: i64,
}

impl StatsRow {
    pub fn key(&self) -> &str {
        &self.key
    }
    pub fn responses(&self) -> i64 {
        self.responses
    }
    pub fn input(&self) -> i64 {
        self.input
    }
    pub fn cache_creation(&self) -> i64 {
        self.cache_creation
    }
    pub fn cache_read(&self) -> i64 {
        self.cache_read
    }
    pub fn output(&self) -> i64 {
        self.output
    }
}

/// One session's usage within a time range (serialized to the dashboard).
#[derive(Debug, sqlx::FromRow, Serialize)]
pub struct SessionRow {
    session_id: String,
    project: String,
    title: Option<String>,
    responses: i64,
    input: i64,
    cache_creation: i64,
    cache_read: i64,
    output: i64,
    first_ts: String,
    last_ts: String,
}

// ── Conversation viewer (web feature) ─────────────────────────────────────────

/// A session's header data for the conversation page.
#[cfg(feature = "web")]
#[derive(Debug, sqlx::FromRow, Serialize)]
pub struct SessionMeta {
    id: String,
    project: String,
    title: Option<String>,
    cwd: Option<String>,
    started_at: Option<String>,
    message_count: i64,
    responses: i64,
    input: i64,
    cache_creation: i64,
    cache_read: i64,
    output: i64,
    first_ts: Option<String>,
    last_ts: Option<String>,
}

/// Strings longer than this (in chars) are cut in list responses.
#[cfg(feature = "web")]
pub const CONTENT_LIMIT: usize = 20_000;

/// One archived line as stored, before being shaped for the browser.
#[cfg(feature = "web")]
#[derive(Debug, sqlx::FromRow)]
pub struct StoredMessage {
    uuid: String,
    parent_uuid: Option<String>,
    kind: String,
    timestamp: String,
    content_json: String,
    is_sidechain: bool,
    model: Option<String>,
    stop_reason: Option<String>,
    input_tokens: Option<i64>,
    cache_creation_tokens: Option<i64>,
    cache_read_tokens: Option<i64>,
    output_tokens: Option<i64>,
    message_id: Option<String>,
}

#[cfg(feature = "web")]
#[derive(Debug, Serialize)]
pub struct MessageUsage {
    input: i64,
    cache_creation: i64,
    cache_read: i64,
    output: i64,
}

#[cfg(feature = "web")]
#[derive(Debug, Serialize)]
pub struct MessageOut {
    uuid: String,
    parent_uuid: Option<String>,
    kind: String,
    timestamp: String,
    message_id: Option<String>,
    model: Option<String>,
    stop_reason: Option<String>,
    is_sidechain: bool,
    usage: Option<MessageUsage>,
    content: Value,
    /// Some string in `content` was cut to `CONTENT_LIMIT` chars.
    truncated: bool,
}

#[cfg(feature = "web")]
impl StoredMessage {
    /// `limit`: cut strings longer than this and drop base64 payloads, so one
    /// huge tool result or image cannot bloat a page of messages. `None`
    /// returns the content untouched.
    pub fn into_output(self, limit: Option<usize>) -> MessageOut {
        let mut content: Value = serde_json::from_str(&self.content_json).unwrap_or(Value::Null);
        let truncated = limit.is_some_and(|limit| shrink(&mut content, limit));
        let usage = self.input_tokens.map(|input| MessageUsage {
            input,
            cache_creation: self.cache_creation_tokens.unwrap_or(0),
            cache_read: self.cache_read_tokens.unwrap_or(0),
            output: self.output_tokens.unwrap_or(0),
        });
        MessageOut {
            uuid: self.uuid,
            parent_uuid: self.parent_uuid,
            kind: self.kind,
            timestamp: self.timestamp,
            message_id: self.message_id,
            model: self.model,
            stop_reason: self.stop_reason,
            is_sidechain: self.is_sidechain,
            usage,
            content,
            truncated,
        }
    }
}

/// Cuts long strings and replaces `source.data` of image/document blocks with
/// its byte length. Returns whether anything was removed.
#[cfg(feature = "web")]
fn shrink(value: &mut Value, limit: usize) -> bool {
    let mut changed = false;
    match value {
        Value::String(s) => {
            if let Some((cut, _)) = s.char_indices().nth(limit) {
                s.truncate(cut);
                changed = true;
            }
        }
        Value::Array(items) => {
            for item in items {
                changed |= shrink(item, limit);
            }
        }
        Value::Object(map) => {
            let is_media = matches!(
                map.get("type").and_then(Value::as_str),
                Some("image" | "document")
            );
            if is_media
                && let Some(Value::Object(source)) = map.get_mut("source")
                && let Some(Value::String(data)) = source.get("data")
            {
                let bytes = data.len();
                source.insert("data".into(), Value::Null);
                source.insert("omitted_bytes".into(), bytes.into());
                changed = true;
            }
            for item in map.values_mut() {
                changed |= shrink(item, limit);
            }
        }
        _ => {}
    }
    changed
}
