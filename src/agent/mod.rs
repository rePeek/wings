//! The agent capability: everything a business needs to use AI.
//!
//! Applications depend on two things here. [`AgentClient`] is the service the
//! application starts once; it owns the ACP connection, the providers and the
//! permission queue. [`Agent`] is the object a business holds and executes with.
//!
//! The wire protocol, the backend events, the request ids and the session ids
//! Goose assigns stay inside this module: a screen or a feature never sees them.

mod acp;
#[expect(
    clippy::module_inception,
    reason = "the capability and one agent read as agent/mod.rs and agent/agent.rs"
)]
mod agent;
mod client;
mod conversation;
mod model;
mod permission;
mod prompt;
mod provider;

pub(crate) use acp::{Backend, ConfigKey, PermissionId, Provider};
pub(crate) use agent::{Agent, AgentError, AgentEvent, AgentState, AgentStatus, ConfigOptionView};
pub(crate) use client::{AgentClient, AgentClientEvent};
#[cfg(test)]
pub(crate) use conversation::MessageId;
pub(crate) use conversation::{ConversationChange, Message, MessageContent, Role, ToolCard};
pub(crate) use model::ModelConfig;

pub(crate) use prompt::Prompt;
pub(crate) use provider::{
    Providers, editable_keys, needs_sign_in, uses_api_key, visible_in_models,
};

#[cfg(test)]
pub(crate) mod testing;
