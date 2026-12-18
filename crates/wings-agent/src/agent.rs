use crate::client::{ClientCommand, ask};
use crate::model::ModelConfig;
use crate::options::AgentOptions;
use crate::permission::{PermissionId, PermissionView};
use crate::submission::Submission;
use crate::transcript::{Message, Role, Transcript, TranscriptChange, TranscriptSnapshot};
use crate::update::{AgentChanges, AgentUpdate};
use agent_client_protocol::Error;
use agent_client_protocol::schema::v1 as acp;
use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, Weak};
use tokio::sync::{oneshot, watch};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TurnId(u64);

impl TurnId {
    pub(crate) fn next() -> Self {
        static TURNS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        Self(TURNS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AgentStatus {
    Loading,
    #[default]
    Idle,
    Configuring,
    Executing,
    Cancelling,
    Disconnected,
    Closed,
}

impl AgentStatus {
    pub fn is_busy(self) -> bool {
        matches!(self, Self::Executing | Self::Cancelling)
    }

    pub fn is_cancelling(self) -> bool {
        self == Self::Cancelling
    }

    pub fn is_ready(self) -> bool {
        matches!(self, Self::Idle | Self::Disconnected)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentError(String);

impl AgentError {
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }

    pub fn message(&self) -> &str {
        &self.0
    }

    pub(crate) fn from_any(error: impl fmt::Display) -> Self {
        Self::new(error.to_string())
    }
}

impl fmt::Display for AgentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for AgentError {}

#[derive(Clone, Debug, PartialEq)]
pub struct SubmissionRejection {
    pub submission: Submission,
    pub error: AgentError,
}

#[derive(Clone, Debug, PartialEq)]
pub enum TurnOutcome {
    Completed(acp::StopReason),
    Cancelled,
    Rejected(SubmissionRejection),
    Failed(AgentError),
    Interrupted,
}

impl TurnOutcome {
    pub fn is_failure(&self) -> bool {
        matches!(self, Self::Rejected(_) | Self::Failed(_))
    }

    pub fn error(&self) -> Option<&AgentError> {
        match self {
            Self::Rejected(rejection) => Some(&rejection.error),
            Self::Failed(error) => Some(error),
            _ => None,
        }
    }

    pub fn is_unknown(&self) -> bool {
        matches!(self, Self::Interrupted)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct TurnResult {
    pub id: TurnId,
    pub outcome: TurnOutcome,
    pub messages: Vec<Message>,
}

impl TurnResult {
    pub fn answer(&self) -> String {
        self.messages
            .iter()
            .filter(|message| message.role == Role::Assistant)
            .map(Message::text)
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join("\n")
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct AgentSnapshot {
    model: ModelConfig,
    status: AgentStatus,
    session_id: acp::SessionId,
    config_options: Arc<Vec<acp::SessionConfigOption>>,
    available_commands: Arc<Vec<acp::AvailableCommand>>,
    capabilities: Option<Arc<acp::AgentCapabilities>>,
    permission: Option<PermissionView>,
    error: Option<AgentError>,
    rejection: Option<SubmissionRejection>,
    rejections: u64,
    completed_turns: u64,
    outcome: Option<TurnOutcome>,
}

impl Default for AgentSnapshot {
    fn default() -> Self {
        Self {
            model: ModelConfig::default(),
            status: AgentStatus::Closed,
            session_id: acp::SessionId::new(""),
            config_options: Arc::default(),
            available_commands: Arc::default(),
            capabilities: None,
            permission: None,
            error: None,
            rejection: None,
            rejections: 0,
            completed_turns: 0,
            outcome: None,
        }
    }
}

impl AgentSnapshot {
    pub fn model(&self) -> &ModelConfig {
        &self.model
    }

    pub fn status(&self) -> AgentStatus {
        self.status
    }

    pub fn session_id(&self) -> &acp::SessionId {
        &self.session_id
    }

    pub fn config_options(&self) -> Arc<Vec<acp::SessionConfigOption>> {
        self.config_options.clone()
    }

    pub fn capabilities(&self) -> Option<&acp::AgentCapabilities> {
        self.capabilities.as_deref()
    }

    pub fn permission(&self) -> Option<&PermissionView> {
        self.permission.as_ref()
    }

    pub fn available_commands(&self) -> Arc<Vec<acp::AvailableCommand>> {
        self.available_commands.clone()
    }

    pub fn is_configuring(&self) -> bool {
        self.status == AgentStatus::Configuring
    }

    pub fn error(&self) -> Option<&AgentError> {
        self.error.as_ref()
    }

    pub fn rejection(&self) -> Option<&SubmissionRejection> {
        self.rejection.as_ref()
    }

    pub fn rejections(&self) -> u64 {
        self.rejections
    }

    pub fn completed_turns(&self) -> u64 {
        self.completed_turns
    }

    pub fn outcome(&self) -> Option<&TurnOutcome> {
        self.outcome.as_ref()
    }
}

#[derive(Clone)]
pub struct Agent {
    session_id: acp::SessionId,
    generation: u64,
    updates: watch::Receiver<Arc<AgentUpdate>>,
    lifetime: Arc<Lifetime>,
}

impl Agent {
    pub fn session_id(&self) -> &acp::SessionId {
        &self.session_id
    }

    pub fn current(&self) -> Arc<AgentUpdate> {
        self.updates.borrow().clone()
    }

    pub fn snapshot(&self) -> Arc<AgentSnapshot> {
        self.current().agent.clone()
    }

    pub fn transcript(&self) -> Arc<TranscriptSnapshot> {
        self.current().transcript.clone()
    }

    pub fn status(&self) -> AgentStatus {
        self.updates.borrow().agent.status
    }

    pub async fn resolve_permission(
        &self,
        id: PermissionId,
        selection: Option<acp::PermissionOptionId>,
    ) -> Result<(), AgentError> {
        let selection = selection.map(|option| option.0.to_string());
        ask(&self.lifetime.commands, |reply| {
            ClientCommand::ResolvePermission {
                session_id: self.session_id.clone(),
                generation: self.generation,
                id,
                selection,
                reply,
            }
        })
        .await
    }

    pub async fn submit(
        &self,
        submission: impl Into<Submission>,
    ) -> Result<TurnResult, AgentError> {
        let submission = submission.into();
        ask(&self.lifetime.commands, |reply| ClientCommand::Submit {
            session_id: self.session_id.clone(),
            generation: self.generation,
            submission,
            reply,
        })
        .await
    }

    pub async fn close(&self) -> Result<(), AgentError> {
        ask(&self.lifetime.commands, |reply| {
            ClientCommand::CloseSession {
                session_id: self.session_id.clone(),
                generation: self.generation,
                reply,
            }
        })
        .await
    }

    pub async fn cancel(&self) -> Result<(), AgentError> {
        ask(&self.lifetime.commands, |reply| ClientCommand::Cancel {
            session_id: self.session_id.clone(),
            generation: self.generation,
            reply,
        })
        .await
    }

    pub async fn set_config_option(
        &self,
        id: acp::SessionConfigId,
        value: acp::SessionConfigOptionValue,
    ) -> Result<(), AgentError> {
        ask(&self.lifetime.commands, |reply| {
            ClientCommand::SetConfigOption {
                session_id: self.session_id.clone(),
                generation: self.generation,
                id,
                value,
                reply,
            }
        })
        .await
    }

    pub fn watch(&self) -> watch::Receiver<Arc<AgentUpdate>> {
        self.updates.clone()
    }

    pub(crate) fn new(
        session_id: acp::SessionId,
        generation: u64,
        updates: watch::Receiver<Arc<AgentUpdate>>,
        lifetime: Arc<Lifetime>,
    ) -> Self {
        Self {
            session_id,
            generation,
            updates,
            lifetime,
        }
    }
}

impl fmt::Debug for Agent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Agent")
            .field("session_id", &self.session_id)
            .field("status", &self.status())
            .finish()
    }
}

pub(crate) struct Lifetime {
    pub(crate) session_id: acp::SessionId,
    pub(crate) generation: u64,
    pub(crate) commands: async_channel::Sender<ClientCommand>,
}

impl Drop for Lifetime {
    fn drop(&mut self) {
        let _ = self.commands.try_send(ClientCommand::Release {
            session_id: self.session_id.clone(),
            generation: self.generation,
        });
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Request {
    LoadSession {
        session: acp::SessionId,
    },
    Prompt {
        session: acp::SessionId,
        turn: TurnId,
        content: Vec<acp::ContentBlock>,
    },
    SetConfigOption {
        session: acp::SessionId,
        config_id: acp::SessionConfigId,
        value: acp::SessionConfigOptionValue,
    },
    Cancel {
        session: acp::SessionId,
    },
}

#[derive(Debug, Default)]
pub(crate) struct Transition {
    pub(crate) changes: AgentChanges,
    pub(crate) request: Option<Request>,
    settlement: Option<(oneshot::Sender<Result<TurnResult, AgentError>>, TurnResult)>,
}

impl Transition {
    pub(crate) fn state_changed(mut self) -> Self {
        self.changes.state_changed = true;
        self
    }

    pub(crate) fn transcript_change(mut self, change: TranscriptChange) -> Self {
        self.changes.transcript.push(change);
        self
    }

    pub(crate) fn request(mut self, request: Request) -> Self {
        self.request = Some(request);
        self
    }

    pub(crate) fn merge(&mut self, other: Self) {
        self.changes.merge(other.changes);
        if other.request.is_some() {
            self.request = other.request;
        }
        if other.settlement.is_some() {
            self.settlement = other.settlement;
        }
    }
}

#[derive(Clone)]
struct ConfigStep {
    id: &'static str,
    value: String,
    required: bool,
}

fn model_configuration_steps(model: &ModelConfig) -> Vec<ConfigStep> {
    let mut steps = Vec::new();
    if let Some(provider) = model.provider() {
        steps.push(ConfigStep {
            id: "provider",
            value: provider.to_owned(),
            required: true,
        });
    }
    if let Some(id) = model.model() {
        steps.push(ConfigStep {
            id: "model",
            value: id.to_owned(),
            required: true,
        });
    }
    if let Some(effort) = model.effort() {
        steps.push(ConfigStep {
            id: "thinking_effort",
            value: effort.to_owned(),
            required: false,
        });
    }
    steps
}

struct ActiveTurn {
    id: TurnId,
    result: oneshot::Sender<Result<TurnResult, AgentError>>,
    unsent: Option<Submission>,
    start: Option<usize>,
}

struct PendingConfigChoice {
    id: String,
    recovery_model: ModelConfig,
}

pub(crate) struct SessionState {
    session_id: acp::SessionId,
    working_dir: PathBuf,
    mcp_servers: Vec<acp::McpServer>,
    requested: ModelConfig,
    model: ModelConfig,
    model_refused: Option<AgentError>,
    config_options: Vec<acp::SessionConfigOption>,
    available_commands: Vec<acp::AvailableCommand>,
    capabilities: Option<Arc<acp::AgentCapabilities>>,
    permission: Option<PermissionView>,
    status: AgentStatus,
    transcript: Transcript,
    active_turn: Option<ActiveTurn>,
    pending_config: Vec<ConfigStep>,
    pending_config_choice: Option<PendingConfigChoice>,
    error: Option<AgentError>,
    rejection: Option<SubmissionRejection>,
    rejections: u64,
    completed_turns: u64,
    outcome: Option<TurnOutcome>,
    pending_close: bool,
}

impl SessionState {
    pub(crate) fn loading(session_id: acp::SessionId, options: AgentOptions) -> Self {
        Self {
            session_id,
            working_dir: options.working_dir.unwrap_or_default(),
            mcp_servers: options.mcp_servers,
            requested: options.model,
            model: ModelConfig::default(),
            model_refused: None,
            config_options: Vec::new(),
            available_commands: Vec::new(),
            capabilities: None,
            permission: None,
            status: AgentStatus::Loading,
            transcript: Transcript::new(),
            active_turn: None,
            pending_config: Vec::new(),
            pending_config_choice: None,
            error: None,
            rejection: None,
            rejections: 0,
            completed_turns: 0,
            outcome: None,
            pending_close: false,
        }
    }

    pub(crate) fn created(
        session_id: acp::SessionId,
        options: AgentOptions,
        capabilities: Option<Arc<acp::AgentCapabilities>>,
    ) -> Self {
        let mut state = Self::loading(session_id, options);
        state.capabilities = capabilities;
        state
    }

    pub(crate) fn working_dir(&self) -> &std::path::Path {
        &self.working_dir
    }

    pub(crate) fn mcp_servers(&self) -> &[acp::McpServer] {
        &self.mcp_servers
    }

    pub(crate) fn session_id(&self) -> &acp::SessionId {
        &self.session_id
    }

    pub(crate) fn set_capabilities(&mut self, capabilities: Option<Arc<acp::AgentCapabilities>>) {
        self.capabilities = capabilities;
    }

    pub(crate) fn set_permission(&mut self, permission: Option<PermissionView>) {
        self.permission = permission;
    }

    pub(crate) fn status(&self) -> AgentStatus {
        self.status
    }

    pub(crate) fn pending_close(&self) -> bool {
        self.pending_close
    }

    pub(crate) fn set_pending_close(&mut self, pending: bool) {
        self.pending_close = pending;
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.status == AgentStatus::Closed
    }

    pub(crate) fn transcript(&self) -> &Transcript {
        &self.transcript
    }

    pub(crate) fn snapshot(&self) -> AgentSnapshot {
        AgentSnapshot {
            model: self.model.clone(),
            status: self.status,
            session_id: self.session_id.clone(),
            config_options: Arc::new(self.config_options.clone()),
            available_commands: Arc::new(self.available_commands.clone()),
            capabilities: self.capabilities.clone(),
            permission: self.permission.clone(),
            error: self.error.clone(),
            rejection: self.rejection.clone(),
            rejections: self.rejections,
            completed_turns: self.completed_turns,
            outcome: self.outcome.clone(),
        }
    }

    pub(crate) fn submit(
        &mut self,
        submission: Submission,
        result: oneshot::Sender<Result<TurnResult, AgentError>>,
    ) -> Result<Transition, AgentError> {
        if let Some(error) = &self.model_refused {
            let _ = result.send(Err(error.clone()));
            return Err(error.clone());
        }
        if self.status == AgentStatus::Closed {
            let error = AgentError::new("the agent is closed");
            let _ = result.send(Err(error.clone()));
            return Err(error);
        }
        if self.pending_close {
            let error = AgentError::new("the session is closing");
            let _ = result.send(Err(error.clone()));
            return Err(error);
        }
        let refusal = match self.status {
            AgentStatus::Closed => Some("the agent is closed"),
            AgentStatus::Loading => Some("the agent is loading a session"),
            AgentStatus::Configuring if self.active_turn.is_some() => {
                Some("a configuration change is in flight")
            }
            AgentStatus::Executing => Some("the agent is still answering"),
            AgentStatus::Cancelling => Some("the agent is still stopping"),
            _ => None,
        };
        if let Some(message) = refusal {
            let error = AgentError::new(message);
            let _ = result.send(Err(error.clone()));
            return Err(error);
        }
        let unsupported = self.capabilities.as_ref().and_then(|caps| {
            let caps = &caps.prompt_capabilities;
            submission
                .input
                .iter()
                .chain(&submission.attachments)
                .find_map(|block| match block {
                    acp::ContentBlock::Image(_) if !caps.image => Some("image"),
                    acp::ContentBlock::Audio(_) if !caps.audio => Some("audio"),
                    acp::ContentBlock::Resource(_) if !caps.embedded_context => {
                        Some("embedded resource")
                    }
                    _ => None,
                })
        });
        debug_assert!(self.active_turn.is_none());
        let id = TurnId::next();
        self.active_turn = Some(ActiveTurn {
            id,
            result,
            unsent: Some(submission),
            start: None,
        });
        if let Some(kind) = unsupported {
            let error = AgentError::new(format!(
                "the backend does not advertise support for {kind} content in prompts"
            ));
            return Ok(self.reject_unsent(error));
        }
        let transition = if self.status == AgentStatus::Disconnected {
            let session = self.session_id.clone();
            self.status_transition(AgentStatus::Loading)
                .request(Request::LoadSession { session })
        } else if self.status == AgentStatus::Configuring {
            Transition::default()
        } else {
            self.prepare_prompt_for(self.session_id.clone())
        };
        Ok(transition)
    }

    pub(crate) fn activate(
        &mut self,
        config_options: Vec<acp::SessionConfigOption>,
        commands: Vec<acp::AvailableCommand>,
        early: Vec<acp::SessionUpdate>,
    ) -> Transition {
        self.replace_available_commands(commands);
        for update in early {
            match update {
                acp::SessionUpdate::AvailableCommandsUpdate(update) => {
                    self.replace_available_commands(update.available_commands);
                }
                acp::SessionUpdate::ConfigOptionUpdate(update) => {
                    self.config_options = update.config_options;
                }
                update => {
                    self.transcript.apply(update);
                }
            }
        }
        self.replace_options(config_options);
        self.error = None;
        self.model_refused = None;
        self.pending_config = model_configuration_steps(&self.requested);
        let mut transition = self.status_transition(AgentStatus::Idle);
        transition.merge(self.advance_model_configuration());
        transition
    }

    pub(crate) fn restore(
        &mut self,
        config_options: Vec<acp::SessionConfigOption>,
        commands: Vec<acp::AvailableCommand>,
        transcript: Transcript,
    ) -> Transition {
        self.transcript = transcript;
        self.replace_available_commands(commands);
        self.replace_options(config_options);
        self.error = None;
        self.model_refused = None;
        self.pending_config = if self.requested_model_is_applied() {
            Vec::new()
        } else {
            model_configuration_steps(&self.requested)
        };
        let mut transition = Transition::default().transcript_change(TranscriptChange::Reset);
        transition.merge(self.status_transition(AgentStatus::Idle));
        transition.merge(self.advance_model_configuration());
        transition
    }

    fn advance_model_configuration(&mut self) -> Transition {
        let mut transition = Transition::default();
        loop {
            let Some(step) = self.pending_config.first().cloned() else {
                if self.requested_model_is_applied() {
                    self.model_refused = None;
                }
                transition.merge(self.prepare_pending_prompt());
                return transition;
            };
            let current = self.reported_option_value(step.id);
            if current.as_deref() == Some(step.value.as_str()) {
                self.pending_config.remove(0);
                continue;
            }
            let session = self.session_id.clone();
            if current.is_none() {
                self.pending_config.remove(0);
                if step.required {
                    let error = AgentError::new(format!(
                        "the agent offers no {} option, so the model configuration cannot be applied",
                        step.id
                    ));
                    transition.merge(self.refuse_model(error));
                    return transition;
                }
                continue;
            }
            transition.merge(self.status_transition(AgentStatus::Configuring));
            transition = transition.request(Request::SetConfigOption {
                session,
                config_id: acp::SessionConfigId::new(step.id),
                value: acp::SessionConfigOptionValue::value_id(step.value),
            });
            return transition;
        }
    }

    fn reported_option_value(&self, id: &str) -> Option<String> {
        let option = self
            .config_options
            .iter()
            .find(|option| option.id.to_string() == id)?;
        Some(match &option.kind {
            acp::SessionConfigKind::Select(select) => select.current_value.to_string(),
            acp::SessionConfigKind::Boolean(boolean) => boolean.current_value.to_string(),
            _ => String::new(),
        })
    }

    fn requested_model_is_applied(&self) -> bool {
        model_configuration_steps(&self.requested)
            .iter()
            .all(|step| {
                !step.required
                    || self.reported_option_value(step.id).as_deref() == Some(step.value.as_str())
            })
    }

    pub(crate) fn on_config_response(
        &mut self,
        options: Vec<acp::SessionConfigOption>,
    ) -> Transition {
        if self.is_closed() {
            return Transition::default();
        }
        let step = self.pending_config.first().cloned();
        self.replace_options(options);
        let mut transition = self.status_transition(AgentStatus::Idle);
        if let Some(choice) = self.pending_config_choice.take() {
            self.commit_config_choice(&choice.id);
        }
        let Some(step) = step else {
            transition.merge(self.advance_model_configuration());
            return transition;
        };
        self.pending_config.remove(0);
        if self.reported_option_value(step.id).as_deref() != Some(step.value.as_str()) {
            let reported = self
                .reported_option_value(step.id)
                .unwrap_or_else(|| "nothing".to_owned());
            let error = AgentError::new(format!(
                "the agent reports {} '{reported}' after being asked for '{}'",
                step.id, step.value
            ));
            if step.required {
                transition.merge(self.refuse_model(error));
                return transition;
            }
            self.error = Some(error);
        }
        transition.merge(self.advance_model_configuration());
        transition
    }

    pub(crate) fn on_config_failure(&mut self, message: String) -> Transition {
        if self.is_closed() {
            return Transition::default();
        }
        self.pending_config_choice = None;
        let error = AgentError::new(message);
        self.error = Some(error.clone());
        let mut transition = self.status_transition(AgentStatus::Idle);
        let step = self.pending_config.first().cloned();
        if let Some(step) = step {
            self.pending_config.remove(0);
            if step.required {
                let error = AgentError::new(format!(
                    "the agent refused the {} '{}': {error}",
                    step.id, step.value
                ));
                transition.merge(self.refuse_model(error));
                return transition;
            }
        }
        transition.merge(self.advance_model_configuration());
        transition
    }

    pub(crate) fn set_config_option(
        &mut self,
        config_id: acp::SessionConfigId,
        value: acp::SessionConfigOptionValue,
    ) -> Result<Transition, AgentError> {
        if self.status != AgentStatus::Idle {
            return Err(AgentError::new("the agent is not idle"));
        }
        if self.pending_close {
            return Err(AgentError::new("the session is closing"));
        }
        let id = config_id.to_string();
        let option = self
            .config_options
            .iter()
            .find(|option| option.id == config_id);
        let boolean = matches!(
            option.map(|option| &option.kind),
            Some(acp::SessionConfigKind::Boolean(_))
        );
        let value = match value {
            acp::SessionConfigOptionValue::Boolean { value } if boolean => {
                acp::SessionConfigOptionValue::boolean(value)
            }
            acp::SessionConfigOptionValue::Boolean { value } => {
                acp::SessionConfigOptionValue::value_id(value.to_string())
            }
            acp::SessionConfigOptionValue::ValueId { value } => {
                if boolean {
                    acp::SessionConfigOptionValue::boolean(value.to_string() == "true")
                } else {
                    acp::SessionConfigOptionValue::value_id(value)
                }
            }
            other => other,
        };
        if matches!(id.as_str(), "provider" | "model" | "thinking_effort") {
            self.pending_config_choice = Some(PendingConfigChoice {
                id: id.clone(),
                recovery_model: self.model_before_config_choice(),
            });
        }
        self.error = None;
        let transition =
            self.status_transition(AgentStatus::Configuring)
                .request(Request::SetConfigOption {
                    session: self.session_id.clone(),
                    config_id,
                    value,
                });
        Ok(transition)
    }

    fn model_before_config_choice(&self) -> ModelConfig {
        let mut model = self.requested.clone();
        if model.provider().is_none()
            && let Some(provider) = self.reported_option_value("provider")
        {
            model.provider_id = provider;
        }
        if model.model().is_none()
            && let Some(id) = self.reported_option_value("model")
        {
            model.model_id = id;
        }
        if model.effort().is_none() {
            model.thinking_effort = self.reported_option_value("thinking_effort");
        }
        model
    }

    fn commit_config_choice(&mut self, id: &str) {
        let Some(reported) = self.reported_option_value(id) else {
            self.error = Some(AgentError::new(format!(
                "the agent did not confirm option '{id}'"
            )));
            return;
        };
        match id {
            "provider" => {
                self.requested.provider_id = reported;
                if let Some(model) = self.reported_option_value("model") {
                    self.requested.model_id = model;
                }
            }
            "model" => {
                self.requested.model_id = reported;
                if let Some(provider) = self.reported_option_value("provider") {
                    self.requested.provider_id = provider;
                }
            }
            "thinking_effort" => {
                self.requested.thinking_effort = (!reported.is_empty()).then_some(reported);
            }
            _ => {}
        }
    }

    pub(crate) fn abandon_load(&mut self, error: AgentError) -> Transition {
        self.error = Some(error.clone());
        self.pending_config.clear();
        let mut transition = self.status_transition(AgentStatus::Disconnected);
        transition.merge(self.reject_unsent(error));
        transition
    }

    pub(crate) fn disconnect(&mut self, error: Option<AgentError>) -> Transition {
        if self.is_closed() {
            return Transition::default();
        }
        if let Some(choice) = self.pending_config_choice.take() {
            self.requested = choice.recovery_model;
        }
        self.pending_config.clear();
        self.model_refused = None;
        let mut transition = self.status_transition(AgentStatus::Disconnected);
        if let Some(active) = &self.active_turn {
            let reason = error.unwrap_or_else(|| AgentError::new("the connection dropped"));
            let settlement = if active.unsent.is_some() {
                self.reject_unsent(reason)
            } else {
                self.error = Some(AgentError::new(format!("{reason}; the answer is unknown")));
                self.settle(TurnOutcome::Interrupted)
            };
            transition.merge(settlement);
        } else if let Some(error) = error {
            self.error = Some(error);
        }
        transition
    }

    pub(crate) fn resume(&mut self) -> Transition {
        if self.status != AgentStatus::Disconnected {
            return Transition::default();
        }
        self.status_transition(AgentStatus::Loading)
            .request(Request::LoadSession {
                session: self.session_id.clone(),
            })
    }

    pub(crate) fn close_local(&mut self) -> Transition {
        if self.is_closed() {
            return Transition::default();
        }
        self.pending_config.clear();
        self.pending_config_choice = None;
        self.pending_close = false;
        self.status_transition(AgentStatus::Closed)
    }

    pub(crate) fn cancel(&mut self) -> Result<Transition, AgentError> {
        if self.status != AgentStatus::Executing {
            return Err(AgentError::new("the agent is not answering"));
        }
        let transition = self
            .status_transition(AgentStatus::Cancelling)
            .request(Request::Cancel {
                session: self.session_id.clone(),
            });
        Ok(transition)
    }

    pub(crate) fn apply(&mut self, update: acp::SessionUpdate) -> Transition {
        if self.is_closed() {
            return Transition::default();
        }
        let update = match update {
            acp::SessionUpdate::AvailableCommandsUpdate(update) => {
                if self.status == AgentStatus::Disconnected {
                    return Transition::default();
                }
                self.replace_available_commands(update.available_commands);
                return Transition::default().state_changed();
            }
            acp::SessionUpdate::ConfigOptionUpdate(update) => {
                self.replace_options(update.config_options);
                return Transition::default().state_changed();
            }
            update => update,
        };
        let mut transition = Transition::default();
        for change in self.transcript.apply(update) {
            transition = transition.transcript_change(change);
        }
        transition
    }

    pub(crate) fn finish(
        &mut self,
        turn: TurnId,
        result: Result<acp::PromptResponse, Error>,
    ) -> Transition {
        if self.is_closed() || self.active_turn.as_ref().map(|active| active.id) != Some(turn) {
            return Transition::default();
        }
        let mut transition = Transition::default();
        let outcome = match result {
            Err(error) => {
                let error = AgentError::from_any(error);
                self.error = Some(error.clone());
                TurnOutcome::Failed(error)
            }
            Ok(response) if response.stop_reason == acp::StopReason::Cancelled => {
                let replied = self
                    .transcript
                    .shared()
                    .last()
                    .is_some_and(|message| message.role != Role::User);
                let change = self.transcript.push_stopped(replied);
                transition = transition.transcript_change(change);
                TurnOutcome::Cancelled
            }
            Ok(response) => TurnOutcome::Completed(response.stop_reason),
        };
        transition.merge(self.status_transition(AgentStatus::Idle));
        transition.merge(self.settle(outcome));
        transition
    }

    pub(crate) fn interrupt(&mut self, turn: TurnId) -> Transition {
        if self.active_turn.as_ref().map(|active| active.id) != Some(turn) {
            return Transition::default();
        }
        self.disconnect(None)
    }

    pub(crate) fn on_dispatch_failure(
        &mut self,
        request: &Request,
        error: AgentError,
    ) -> Transition {
        match request {
            Request::Cancel { .. } => {
                self.error = Some(error);
                self.status_transition(AgentStatus::Executing)
            }
            Request::SetConfigOption { .. } => {
                self.pending_config_choice = None;
                self.disconnect(Some(error))
            }
            _ => self.disconnect(Some(error)),
        }
    }

    pub(crate) fn record_prompt_handoff(&mut self, request: &Request) -> Transition {
        let Request::Prompt { turn, content, .. } = request else {
            return Transition::default();
        };
        let Some(active) = self
            .active_turn
            .as_mut()
            .filter(|active| active.id == *turn)
        else {
            return Transition::default();
        };
        let Some(submission) = active.unsent.take() else {
            return Transition::default();
        };
        let change = self.transcript.push_submission(submission, content);
        if let TranscriptChange::Appended { index } = change {
            active.start = Some(index);
        }
        Transition::default().transcript_change(change)
    }

    fn status_transition(&mut self, status: AgentStatus) -> Transition {
        if status == AgentStatus::Disconnected && !self.available_commands.is_empty() {
            self.available_commands.clear();
        }
        if self.status == status {
            return Transition::default();
        }
        self.status = status;
        Transition::default().state_changed()
    }

    fn prepare_prompt_for(&mut self, session: acp::SessionId) -> Transition {
        let Some(active) = &self.active_turn else {
            return Transition::default();
        };
        let Some(submission) = &active.unsent else {
            return Transition::default();
        };
        let request = Request::Prompt {
            session,
            turn: active.id,
            content: submission.assemble(),
        };
        self.error = None;
        self.status_transition(AgentStatus::Executing)
            .request(request)
    }

    fn prepare_pending_prompt(&mut self) -> Transition {
        self.prepare_prompt_for(self.session_id.clone())
    }

    fn refuse_model(&mut self, error: AgentError) -> Transition {
        self.pending_config.clear();
        self.model_refused = Some(error.clone());
        self.error = Some(error.clone());
        let mut transition = self.status_transition(AgentStatus::Idle);
        transition.merge(self.reject_unsent(error));
        transition
    }

    fn reject_unsent(&mut self, error: AgentError) -> Transition {
        let Some(submission) = self
            .active_turn
            .as_mut()
            .and_then(|turn| turn.unsent.take())
        else {
            return Transition::default();
        };
        self.error = Some(error.clone());
        self.settle(TurnOutcome::Rejected(SubmissionRejection {
            submission,
            error,
        }))
    }

    fn settle(&mut self, outcome: TurnOutcome) -> Transition {
        let Some(active) = self.active_turn.take() else {
            return Transition::default();
        };
        if let TurnOutcome::Rejected(rejection) = &outcome {
            self.rejections += 1;
            self.rejection = Some(rejection.clone());
        }
        let messages = active
            .start
            .map(|start| self.transcript.shared()[start..].to_vec())
            .unwrap_or_default();
        self.completed_turns += 1;
        self.outcome = Some(outcome.clone());
        let result = TurnResult {
            id: active.id,
            outcome,
            messages,
        };
        let mut transition = Transition::default().state_changed();
        transition.settlement = Some((active.result, result));
        transition
    }

    fn replace_options(&mut self, options: Vec<acp::SessionConfigOption>) {
        self.config_options = options;
        self.sync_model();
    }

    fn sync_model(&mut self) {
        if let Some(provider) = self.reported_option_value("provider") {
            self.model.provider_id = provider;
        }
        if let Some(model) = self.reported_option_value("model") {
            self.model.model_id = model;
        }
        self.model.thinking_effort = self.reported_option_value("thinking_effort");
        if self.model_refused.is_some() && self.requested_model_is_applied() {
            self.model_refused = None;
        }
    }

    fn replace_available_commands(&mut self, commands: Vec<acp::AvailableCommand>) {
        self.available_commands = commands;
    }
}

pub(crate) struct SessionEntry {
    pub(crate) state: SessionState,
    updates: watch::Sender<Arc<AgentUpdate>>,
    lifetime: Weak<Lifetime>,
    generation: u64,
}

impl SessionEntry {
    pub(crate) fn new(
        state: SessionState,
        generation: u64,
        commands: async_channel::Sender<ClientCommand>,
    ) -> (Self, Agent) {
        let initial = AgentUpdate {
            revision: 0,
            agent: Arc::new(state.snapshot()),
            transcript: Arc::new(TranscriptSnapshot::new(0, state.transcript().shared())),
            changes: AgentChanges::default(),
        };
        let (updates, receiver) = watch::channel(Arc::new(initial));
        let lifetime = Arc::new(Lifetime {
            session_id: state.session_id().clone(),
            generation,
            commands,
        });
        let handle = Agent::new(
            state.session_id().clone(),
            generation,
            receiver,
            lifetime.clone(),
        );
        (
            Self {
                state,
                updates,
                lifetime: Arc::downgrade(&lifetime),
                generation,
            },
            handle,
        )
    }

    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    pub(crate) fn handle(&self) -> Option<Agent> {
        let lifetime = self.lifetime.upgrade()?;
        Some(Agent::new(
            self.state.session_id().clone(),
            self.generation,
            self.updates.subscribe(),
            lifetime,
        ))
    }

    pub(crate) fn is_alive(&self) -> bool {
        self.lifetime.strong_count() > 0
    }

    pub(crate) fn publish(&self, transition: Transition) {
        let previous = self.updates.borrow().clone();
        let state_changed = transition.changes.state_changed;
        let transcript_changed = !transition.changes.transcript.is_empty();

        if !state_changed && !transcript_changed {
            if let Some((result, settlement)) = transition.settlement {
                let _ = result.send(Ok(settlement));
            }
            return;
        }
        let revision = previous.revision + 1;
        let agent = if state_changed {
            Arc::new(self.state.snapshot())
        } else {
            previous.agent.clone()
        };
        let transcript = if transcript_changed {
            Arc::new(TranscriptSnapshot::new(
                revision,
                self.state.transcript().shared(),
            ))
        } else {
            previous.transcript.clone()
        };
        self.updates.send_replace(Arc::new(AgentUpdate {
            revision,
            agent,
            transcript,
            changes: transition.changes,
        }));
        if let Some((result, settlement)) = transition.settlement {
            let _ = result.send(Ok(settlement));
        }
    }
}
