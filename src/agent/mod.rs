#![allow(clippy::module_inception)]
#![allow(dead_code)]
mod acp;
mod agent;
mod client;
mod model;
mod options;
mod permission;
mod submission;
mod transcript;
mod update;

pub use agent_client_protocol::v1::schema;

pub use agent::{Agent, AgentError, AgentSnapshot, AgentStatus};
pub use client::{AgentClient, Launch};
pub use model::ModelConfig;
pub use permission::{PermissionId, PermissionView};
pub use submission::Submission;
#[cfg(test)]
pub use transcript::MessageId;
pub use transcript::{Message, MessageContent, Role, TranscriptChange};
pub use update::AgentUpdate;

#[cfg(test)]
pub mod testing;

#[cfg(test)]
mod api_tests;
#[cfg(test)]
mod session_and_capabilities;
