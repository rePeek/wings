mod acp;
mod agent;
mod client;
mod model;
mod options;
mod permission;
mod submission;
mod transcript;
mod update;

pub use agent_client_protocol::schema::v1 as schema;

pub use agent::{
    Agent, AgentError, AgentSnapshot, AgentStatus, SubmissionRejection, TurnId, TurnOutcome,
    TurnResult,
};
pub use client::{AgentClient, Launch};
pub use model::ModelConfig;
pub use options::AgentOptions;
pub use permission::{PermissionId, PermissionView};
pub use submission::Submission;
pub use transcript::{
    Message, MessageContent, MessageId, Role, TranscriptChange, TranscriptSnapshot,
};
pub use update::{AgentChanges, AgentUpdate};

#[cfg(any(test, feature = "testing"))]
pub mod testing;
