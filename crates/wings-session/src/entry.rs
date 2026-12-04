use crate::{Error, Message, ModelId};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

/// String identity accepts imported short IDs; new Wings entries use UUID strings.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct EntryId(String);

impl EntryId {
    pub fn new(value: impl Into<String>) -> Result<Self, Error> {
        let value = value.into();
        if value.is_empty() {
            return Err(Error::Invalid("empty entry ID"));
        }
        Ok(Self(value))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
    pub(crate) fn generate() -> Self {
        Self(Uuid::new_v4().to_string())
    }
}

/// Native timestamps use Unix milliseconds. Imported ISO timestamps can be retained
/// without lossy parsing. Neither form should be used to determine history order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Timestamp {
    UnixMillis(u64),
    Iso8601(String),
}

impl Timestamp {
    pub fn now() -> Self {
        Self::UnixMillis(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis()
                .min(u64::MAX as u128) as u64,
        )
    }
}

/// Wings storage representation, not Pi's wire enum. Opaque records retain their
/// complete payload but have no executable projection until explicitly supported.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
#[non_exhaustive]
pub enum EntryKind {
    Message(Message),
    ModelChange(ModelId),
    ThinkingLevelChange(String),
    Opaque {
        type_name: String,
        fields: Map<String, Value>,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    id: EntryId,
    parent: Option<EntryId>,
    timestamp: Timestamp,
    kind: EntryKind,
}

impl Entry {
    /// Explicit identity for imports and offline construction. Session::append_entry
    /// validates identity and parent references before accepting the record.
    pub fn new(
        id: EntryId,
        parent: Option<EntryId>,
        timestamp: Timestamp,
        kind: EntryKind,
    ) -> Self {
        Self {
            id,
            parent,
            timestamp,
            kind,
        }
    }
    pub fn id(&self) -> &EntryId {
        &self.id
    }
    pub fn parent(&self) -> Option<&EntryId> {
        self.parent.as_ref()
    }
    pub fn timestamp(&self) -> &Timestamp {
        &self.timestamp
    }
    pub fn kind(&self) -> &EntryKind {
        &self.kind
    }
}
