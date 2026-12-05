use crate::{Error, Message};
use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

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

/// Metadata only; never used to order history.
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

/// An immutable discussion message node, independent of any agent's execution records.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    id: EntryId,
    #[serde(deserialize_with = "Option::<EntryId>::deserialize")]
    parent_id: Option<EntryId>,
    timestamp: Timestamp,
    message: Message,
}
impl Entry {
    pub fn new(
        id: EntryId,
        parent_id: Option<EntryId>,
        timestamp: Timestamp,
        message: Message,
    ) -> Result<Self, Error> {
        let entry = Self {
            id,
            parent_id,
            timestamp,
            message,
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
    pub fn message(&self) -> &Message {
        &self.message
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
        if self.message.role().is_empty() {
            return Err(Error::Invalid("empty message role"));
        }
        Ok(())
    }
}
