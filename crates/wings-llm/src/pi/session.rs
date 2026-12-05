//! Pi v3 JSONL data and an explicitly non-executable raw-message-tree conversion.
use super::protocol::SessionEntry;
use serde_json::Value;
use std::{
    collections::HashMap,
    fs::File,
    io::{BufRead, BufReader},
    path::Path,
};
use wings_session::{Entry, EntryId, Message, Session, SessionConfig, Timestamp};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Pi session I/O: {0}")]
    Io(#[from] std::io::Error),
    #[error("unsupported Pi session version: {0}")]
    UnsupportedVersion(u64),
    #[error("invalid Pi JSONL at line {line}: {message}")]
    Line { line: usize, message: String },
    #[error("invalid Pi session: {0}")]
    Invalid(&'static str),
    #[error("Wings message tree conversion: {0}")]
    Conversion(#[from] wings_session::Error),
    #[error("invalid Pi JSON: {0}")]
    Json(#[from] serde_json::Error),
}

/// Owns the complete native history, including unknown entries and header fields.
/// No process execution or Context projection is performed.
#[derive(Clone, Debug, PartialEq)]
pub struct PiSession {
    header: Value,
    entries: Vec<SessionEntry>,
}
fn string<'a>(value: &'a Value, key: &str) -> Result<&'a str, Error> {
    value
        .get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or(Error::Invalid("missing or invalid header string"))
}
impl PiSession {
    pub fn load(path: impl AsRef<Path>) -> Result<Self, Error> {
        Self::decode(BufReader::new(File::open(path)?))
    }
    pub fn decode(reader: impl BufRead) -> Result<Self, Error> {
        let mut header = None;
        let mut entries = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for (index, line) in reader.lines().enumerate() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            let result = (|| {
                let value: Value = serde_json::from_str(&line)?;
                if header.is_none() {
                    if string(&value, "type")? != "session" {
                        return Err(Error::Invalid("first record must be header"));
                    }
                    let version = value
                        .get("version")
                        .and_then(Value::as_u64)
                        .ok_or(Error::Invalid("missing version"))?;
                    if version != 3 {
                        return Err(Error::UnsupportedVersion(version));
                    }
                    for key in ["id", "cwd", "timestamp"] {
                        string(&value, key)?;
                    }
                    header = Some(value);
                } else {
                    // Require parentId explicitly, unlike permissive RPC decoding.
                    if !matches!(value.get("parentId"), Some(Value::Null | Value::String(_))) {
                        return Err(Error::Invalid("missing or invalid parentId"));
                    }
                    let entry: SessionEntry = serde_json::from_value(value)?;
                    if entry.kind.is_empty()
                        || entry.id.is_empty()
                        || entry.timestamp.is_empty()
                        || entry.kind == "session"
                    {
                        return Err(Error::Invalid("invalid entry envelope or duplicate header"));
                    }
                    if let Some(parent) = &entry.parent_id
                        && !seen.contains(parent)
                    {
                        return Err(Error::Invalid("parent must precede child"));
                    }
                    if !seen.insert(entry.id.clone()) {
                        return Err(Error::Invalid("duplicate entry ID"));
                    }
                    entries.push(entry);
                }
                Ok::<_, Error>(())
            })();
            if let Err(error) = result {
                if matches!(error, Error::UnsupportedVersion(_)) {
                    return Err(error);
                }
                return Err(Error::Line {
                    line: index + 1,
                    message: error.to_string(),
                });
            }
        }
        Ok(Self {
            header: header.ok_or(Error::Invalid("empty session"))?,
            entries,
        })
    }
    pub fn header(&self) -> &Value {
        &self.header
    }
    pub fn entries(&self) -> &[SessionEntry] {
        &self.entries
    }

    /// Latest nonempty session_info name, otherwise a short first-user-text summary.
    /// Naming scans append order across all branches; it does not project Context.
    pub fn session_name(&self) -> String {
        if let Some(name) = self
            .entries
            .iter()
            .rev()
            .filter(|entry| entry.kind == "session_info")
            .filter_map(|entry| entry.data.get("name").and_then(Value::as_str))
            .map(str::trim)
            .find(|name| !name.is_empty())
        {
            return name.to_owned();
        }
        for entry in self.entries.iter().filter(|entry| entry.kind == "message") {
            let Some(message) = entry.data.get("message") else {
                continue;
            };
            if message.get("role").and_then(Value::as_str) != Some("user") {
                continue;
            }
            let text = match message.get("content") {
                Some(Value::String(text)) => text.clone(),
                Some(Value::Array(blocks)) => blocks
                    .iter()
                    .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
                    .filter_map(|block| block.get("text").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join(" "),
                _ => continue,
            };
            let summary = text.split_whitespace().collect::<Vec<_>>().join(" ");
            if summary.is_empty() {
                continue;
            }
            return if summary.chars().count() > 80 {
                format!("{}…", summary.chars().take(79).collect::<String>())
            } else {
                summary
            };
        }
        "Imported session".into()
    }

    /// Copies only native `message` entries from all branches, reconnecting each
    /// parent to its closest message ancestor. Other records are NOT projected:
    /// custom_message, compaction, edits, model/config changes are not applied.
    /// The resulting head follows the final native entry's message ancestry.
    /// This is not a lossless archive or executable Pi state restoration.
    pub fn to_session(&self) -> Result<Session, Error> {
        let mut session = Session::new(
            self.session_name(),
            SessionConfig::new(string(&self.header, "cwd")?),
        );
        session.set_created_at(Timestamp::Iso8601(
            string(&self.header, "timestamp")?.into(),
        ));
        let mut nearest: HashMap<&str, Option<EntryId>> = HashMap::new();
        let mut head = None;
        for entry in &self.entries {
            let parent = entry
                .parent_id
                .as_deref()
                .and_then(|id| nearest.get(id))
                .cloned()
                .flatten();
            head = if entry.kind == "message" {
                let payload = entry
                    .data
                    .get("message")
                    .ok_or(Error::Invalid("missing message payload"))?;
                let message: Message = serde_json::from_value(payload.clone())?;
                let id = EntryId::new(entry.id.clone())?;
                session.append_entry(Entry::new(
                    id.clone(),
                    parent,
                    Timestamp::Iso8601(entry.timestamp.clone()),
                    message,
                )?)?;
                Some(id)
            } else {
                parent
            };
            nearest.insert(&entry.id, head.clone());
        }
        session.set_head(head)?;
        Ok(session)
    }
    /// Consuming convenience; retain PiSession separately if native history is needed.
    pub fn into_session(self) -> Result<Session, Error> {
        self.to_session()
    }
}
