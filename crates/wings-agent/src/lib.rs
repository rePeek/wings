//! The agent capability, independent of any user interface.
//!
//! An application starts one [`AgentClient`] and asks it for [`Agent`]s. An
//! agent is created on a [`ModelConfig`] and executes [`Prompt`]s; the session
//! lifecycle, the model configuration, the transcript, the provider catalog and
//! the permission queue all live behind that handle.
//!
//! Nothing here knows about GPUI, windows or screens. Callers observe through
//! channels: [`Agent::subscribe`] for execution events, [`Agent::snapshot`] for
//! the current state, [`AgentClient::subscribe`] for session listings, and the
//! provider and permission handles for those flows.
//!
//! The wire protocol, the ACP connection and the request ids Goose assigns stay
//! inside this crate.

mod acp;
mod agent;
mod client;
mod conversation;
mod model;
mod permission;
mod prompt;
mod provider;

pub use acp::{
    ConfigKey, Defaults, DeviceCode, Launch, PermissionId, Provider, ProviderAction, ProviderSetup,
};
pub use agent::{
    Agent, AgentError, AgentEvent, AgentEventReceiver, AgentSnapshot, AgentStatus, ConfigOptionView,
};
pub use client::{AgentClient, ClientEvent, ClientEventReceiver, SessionSummary};
pub use conversation::{
    Conversation, ConversationChange, Message, MessageContent, MessageId, Role, ToolCard,
};
pub use model::ModelConfig;
pub use permission::{PermissionSnapshot, PermissionView, Permissions};
pub use prompt::Prompt;
pub use provider::{
    Providers, ProvidersSnapshot, RequestState, editable_keys, needs_sign_in, uses_api_key,
    visible_in_models,
};

/// A client over channels instead of a Goose process, for tests in this crate
/// and for an application's own tests (enable the `testing` feature).
#[cfg(any(test, feature = "testing"))]
pub mod testing;

/// The ACP content and tool types a transcript can contain, so a view can name
/// them without depending on the protocol crate itself.
pub use agent_client_protocol::schema::v1::{ContentBlock, ToolCallId, ToolCallStatus, ToolKind};
