use crate::{Entry, EntryId, Error, SessionConfig, Timestamp};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SessionId(Uuid);

impl SessionId {
    pub fn as_uuid(&self) -> &Uuid {
        &self.0
    }
}

/// Owns persisted data only. Entries are immutable after append; head may move.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Session {
    id: SessionId,
    name: String,
    created_at: Timestamp,
    config: SessionConfig,
    entries: Vec<Entry>,
    head: Option<EntryId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    source: Option<serde_json::Value>,
}

// All deserialization goes through validation, including direct serde_json use.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredSession {
    id: SessionId,
    name: String,
    created_at: Timestamp,
    config: SessionConfig,
    entries: Vec<Entry>,
    #[serde(deserialize_with = "Option::<EntryId>::deserialize")]
    head: Option<EntryId>,
    #[serde(default)]
    source: Option<serde_json::Value>,
}

impl<'de> Deserialize<'de> for Session {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let stored = StoredSession::deserialize(deserializer)?;
        let session = Self {
            id: stored.id,
            name: stored.name,
            created_at: stored.created_at,
            config: stored.config,
            entries: stored.entries,
            head: stored.head,
            source: stored.source,
        };
        session.validate().map_err(serde::de::Error::custom)?;
        Ok(session)
    }
}

impl Session {
    pub fn new(name: impl Into<String>, config: SessionConfig) -> Self {
        Self {
            id: SessionId(Uuid::new_v4()),
            name: name.into(),
            created_at: Timestamp::now(),
            config,
            entries: Vec::new(),
            head: None,
            source: None,
        }
    }
    /// Original import header, retained as JSON data only; never used by history operations.
    pub fn source(&self) -> Option<&serde_json::Value> {
        self.source.as_ref()
    }
    pub(crate) fn set_import_source(&mut self, source: serde_json::Value, created_at: Timestamp) {
        self.source = Some(source);
        self.created_at = created_at;
    }
    pub fn id(&self) -> SessionId {
        self.id
    }
    pub fn name(&self) -> &str {
        &self.name
    }
    pub fn set_name(&mut self, name: impl Into<String>) {
        self.name = name.into();
    }
    pub fn created_at(&self) -> &Timestamp {
        &self.created_at
    }
    pub fn config(&self) -> &SessionConfig {
        &self.config
    }
    pub fn set_config(&mut self, config: SessionConfig) {
        self.config = config;
    }
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }
    pub fn head(&self) -> Option<&EntryId> {
        self.head.as_ref()
    }
    pub fn entry(&self, id: &EntryId) -> Option<&Entry> {
        self.entries.iter().find(|entry| entry.id() == id)
    }
    pub fn set_head(&mut self, head: Option<EntryId>) -> Result<(), Error> {
        if let Some(id) = &head {
            self.require(id)?;
        }
        self.head = head;
        Ok(())
    }
    fn require(&self, id: &EntryId) -> Result<&Entry, Error> {
        self.entry(id)
            .ok_or_else(|| Error::UnknownEntry(id.as_str().to_owned()))
    }
    pub fn append(
        &mut self,
        kind: impl Into<String>,
        data: serde_json::Map<String, serde_json::Value>,
    ) -> Result<EntryId, Error> {
        let entry = Entry::new(
            EntryId::generate(),
            self.head.clone(),
            Timestamp::now(),
            kind,
            data,
        )?;
        let id = entry.id().clone();
        self.append_entry(entry)?;
        Ok(id)
    }
    /// Parent must already exist. This topological append rule prevents cycles.
    /// Explicit parent supports preserving branches; successful append moves head.
    pub fn append_entry(&mut self, entry: Entry) -> Result<(), Error> {
        entry.validate()?;
        if self.entry(entry.id()).is_some() {
            return Err(Error::DuplicateEntry(entry.id().as_str().to_owned()));
        }
        if let Some(parent) = entry.parent_id() {
            self.require(parent)?;
        }
        self.head = Some(entry.id().clone());
        self.entries.push(entry);
        Ok(())
    }
    /// None explicitly means the empty path, not the last appended record.
    pub fn path_to(&self, head: Option<&EntryId>) -> Result<Vec<&Entry>, Error> {
        let mut path = Vec::new();
        let mut current = head;
        while let Some(id) = current {
            let entry = self.require(id)?;
            path.push(entry);
            current = entry.parent_id();
        }
        path.reverse();
        Ok(path)
    }
    pub fn history_path(&self) -> Result<Vec<&Entry>, Error> {
        self.path_to(self.head())
    }
    pub fn validate(&self) -> Result<(), Error> {
        let mut seen = HashSet::new();
        for entry in &self.entries {
            entry.validate()?;
            if let Some(parent) = entry.parent_id()
                && !seen.contains(parent)
            {
                return Err(Error::Invalid("parent must precede child"));
            }
            if !seen.insert(entry.id()) {
                return Err(Error::DuplicateEntry(entry.id().as_str().to_owned()));
            }
        }
        if let Some(head) = &self.head {
            self.require(head)?;
        }
        Ok(())
    }
}
