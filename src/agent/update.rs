use crate::agent::AgentSnapshot;
use crate::agent::transcript::{Message, TranscriptChange, TranscriptSnapshot};
use std::sync::Arc;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct AgentChanges {
    pub state_changed: bool,
    pub transcript: Vec<TranscriptChange>,
}

impl AgentChanges {
    pub fn is_empty(&self) -> bool {
        !self.state_changed && self.transcript.is_empty()
    }

    pub(crate) fn merge(&mut self, other: Self) {
        self.state_changed |= other.state_changed;
        self.transcript.extend(other.transcript);
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct AgentUpdate {
    pub revision: u64,
    pub agent: Arc<AgentSnapshot>,
    pub transcript: Arc<TranscriptSnapshot>,
    pub changes: AgentChanges,
}

impl AgentUpdate {
    pub fn snapshot(&self) -> &AgentSnapshot {
        &self.agent
    }

    pub fn transcript(&self) -> &TranscriptSnapshot {
        &self.transcript
    }

    pub fn messages(&self) -> Arc<Vec<Message>> {
        self.transcript.messages()
    }

    pub fn follows(&self, previous: u64) -> bool {
        self.revision == previous + 1
    }
}
