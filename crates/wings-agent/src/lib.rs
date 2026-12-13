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

#[cfg(any(test, feature = "testing"))]
pub mod testing;

pub use agent_client_protocol::schema::v1::{
    AgentCapabilities, AudioContent, AvailableCommand, AvailableCommandInput, BlobResourceContents,
    ContentBlock, EmbeddedResource, EmbeddedResourceResource, ImageContent, ListSessionsRequest,
    ListSessionsResponse, McpCapabilities, PromptCapabilities, ResourceLink, SessionCapabilities,
    SessionCloseCapabilities, SessionConfigKind, SessionConfigOption, SessionConfigOptionValue,
    SessionConfigSelectOption, SessionConfigSelectOptions, SessionId, SessionInfo,
    SessionListCapabilities, StopReason, TextResourceContents, ToolCall, ToolCallId,
    ToolCallStatus, ToolKind,
};
