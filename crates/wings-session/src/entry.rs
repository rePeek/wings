use crate::{Error, Message};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

/// Imported identities are preserved; newly generated entries use UUID strings.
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

/// Metadata only, never used to order history. ISO syntax is not validated.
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

/// Pi-compatible envelope with lossless, uninterpreted business fields.
/// Unknown types are data, not a promise of executable Context support.
/// Fields are immutable after construction; Session validates the history graph.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    id: EntryId,
    parent_id: Option<EntryId>,
    timestamp: Timestamp,
    #[serde(rename = "type")]
    kind: String,
    #[serde(flatten)]
    data: Map<String, Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredEntry {
    id: EntryId,
    #[serde(deserialize_with = "Option::<EntryId>::deserialize")]
    parent_id: Option<EntryId>,
    timestamp: Timestamp,
    #[serde(rename = "type")]
    kind: String,
    #[serde(flatten)]
    data: Map<String, Value>,
}
impl<'de> Deserialize<'de> for Entry {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let stored = StoredEntry::deserialize(deserializer)?;
        Self::new(
            stored.id,
            stored.parent_id,
            stored.timestamp,
            stored.kind,
            stored.data,
        )
        .map_err(serde::de::Error::custom)
    }
}
impl Entry {
    pub fn new(
        id: EntryId,
        parent_id: Option<EntryId>,
        timestamp: Timestamp,
        kind: impl Into<String>,
        data: Map<String, Value>,
    ) -> Result<Self, Error> {
        let entry = Self {
            id,
            parent_id,
            timestamp,
            kind: kind.into(),
            data,
        };
        entry.validate()?;
        Ok(entry)
    }
    pub fn id(&self) -> &EntryId {
        &self.id
    }
    pub fn parent_id(&self) -> Option<&EntryId> {
        self.parent_id.as_ref()
    }
    pub fn timestamp(&self) -> &Timestamp {
        &self.timestamp
    }
    pub fn kind(&self) -> &str {
        &self.kind
    }
    pub fn data(&self) -> &Map<String, Value> {
        &self.data
    }

    /// Optional typed view; never rewrites or normalizes the stored payload.
    pub fn message(&self) -> Result<Option<Message>, Error> {
        if self.kind != "message" {
            return Ok(None);
        }
        let value = self
            .data
            .get("message")
            .ok_or(Error::Invalid("missing message payload"))?;
        let message: Message = serde_json::from_value(value.clone())?;
        if message.role().is_empty() {
            return Err(Error::Invalid("empty message role"));
        }
        Ok(Some(message))
    }
    pub(crate) fn validate(&self) -> Result<(), Error> {
        if self.id.as_str().is_empty() {
            return Err(Error::Invalid("empty entry ID"));
        }
        if self
            .parent_id
            .as_ref()
            .is_some_and(|id| id.as_str().is_empty())
        {
            return Err(Error::Invalid("empty parent ID"));
        }
        if self.kind.is_empty() {
            return Err(Error::Invalid("empty entry type"));
        }
        if ["id", "parentId", "timestamp", "type"]
            .iter()
            .any(|key| self.data.contains_key(*key))
        {
            return Err(Error::Invalid(
                "entry data contains reserved envelope field",
            ));
        }
        Ok(())
    }
}
