use crate::chat::AgentSnapshot;
use crate::chat::transcript::{Message, TranscriptChange, TranscriptSnapshot};
use std::sync::Arc;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct AgentChanges {
    pub state_changed: bool,
    pub transcript: Vec<TranscriptChange>,
}

impl AgentChanges {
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
    pub fn messages(&self) -> Arc<Vec<Arc<Message>>> {
        self.transcript.messages()
    }

    pub fn follows(&self, previous: u64) -> bool {
        self.revision == previous + 1
    }
}
