//! The agent capability, independent of any user interface.
//!
//! An application starts one [`AgentClient`] and asks it for [`Agent`]s. An
//! agent is created on a [`ModelConfig`] and submits [`Submission`]s; the session
//! lifecycle, the model configuration, the transcript, the provider catalog and
//! the permission queue all live behind that handle.
//!
//! Nothing here knows about GPUI, windows or screens. Each accepted submission
//! returns a [`Turn`] for awaiting its outcome. Callers can independently observe
//! execution through [`Agent::subscribe`] or [`Agent::watch`], and use
//! [`AgentClient::subscribe`] for session listings.
//!
//! The wire protocol, the ACP connection and the request ids Goose assigns stay
//! inside this crate.

mod acp;
mod agent;
mod client;
mod model;
mod permission;
mod provider;
mod submission;
mod transcript;

pub use acp::{ConfigKey, Defaults, DeviceCode, Launch, PermissionId, Provider, TurnId};
pub use agent::{
    Agent, AgentError, AgentEvent, AgentEventReceiver, AgentSnapshot, AgentStatus,
    SubmissionRejection, Turn, TurnOutcome,
};
pub use client::{AgentClient, ClientEvent, ClientEventReceiver};
pub use model::ModelConfig;
pub use permission::{PermissionSnapshot, PermissionView, Permissions};
pub use provider::{
    Providers, ProvidersSnapshot, RequestState, editable_keys, needs_sign_in, uses_api_key,
    visible_in_models,
};
pub use submission::Submission;
pub use transcript::{Message, MessageContent, MessageId, Role, TranscriptChange};

/// A client over channels instead of a Goose process, for tests in this crate
/// and for an application's own tests (enable the `testing` feature).
#[cfg(any(test, feature = "testing"))]
pub mod testing;

/// The ACP data types a business or a view needs to name, re-exported so neither
/// has to depend on the protocol crate itself.
pub use agent_client_protocol::schema::v1::{
    AgentCapabilities, AudioContent, AvailableCommand, AvailableCommandInput, BlobResourceContents,
    ContentBlock, EmbeddedResource, EmbeddedResourceResource, ImageContent, ListSessionsRequest,
    ListSessionsResponse, McpCapabilities, PromptCapabilities, ResourceLink, SessionCapabilities,
    SessionCloseCapabilities, SessionConfigKind, SessionConfigOption, SessionConfigOptionValue,
    SessionConfigSelectOption, SessionConfigSelectOptions, SessionId, SessionInfo,
    SessionListCapabilities, TextResourceContents, ToolCall, ToolCallId, ToolCallStatus, ToolKind,
};
