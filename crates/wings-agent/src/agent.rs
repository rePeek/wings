use crate::client::ClientCommand;
use crate::content::Content;
use crate::model::ModelConfig;
use crate::options::{AgentOptions, McpServerConfig};
use crate::permission::PermissionView;
use crate::session::{Capabilities, Command, ConfigOption, SessionId};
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopReason {
    EndTurn,
    MaxTokens,
    MaxTurnRequests,
    Refusal,
    Cancelled,
}

impl StopReason {
    fn from_acp(reason: acp::StopReason) -> Self {
        match reason {
            acp::StopReason::EndTurn => Self::EndTurn,
            acp::StopReason::MaxTokens => Self::MaxTokens,
            acp::StopReason::MaxTurnRequests => Self::MaxTurnRequests,
            acp::StopReason::Refusal => Self::Refusal,
            acp::StopReason::Cancelled => Self::Cancelled,
            _ => Self::EndTurn,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct AgentId(u64);

impl AgentId {
    pub(crate) fn new(value: u64) -> Self {
        Self(value)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AgentStatus {
    #[default]
    Ready,
    Creating,
    Loading,
    Idle,
    Configuring,
    Executing,
    Cancelling,
    Disconnected,
}

impl AgentStatus {
    pub fn is_busy(self) -> bool {
        matches!(self, Self::Executing | Self::Cancelling)
    }

    pub fn is_cancelling(self) -> bool {
        self == Self::Cancelling
    }

    pub fn is_ready(self) -> bool {
        matches!(self, Self::Ready | Self::Idle | Self::Disconnected)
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
    Completed(StopReason),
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
    session_id: Option<SessionId>,
    config_options: Arc<Vec<ConfigOption>>,
    available_commands: Arc<Vec<Command>>,
    capabilities: Option<Arc<Capabilities>>,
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
            status: AgentStatus::Ready,
            session_id: None,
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

    pub fn session_id(&self) -> Option<&SessionId> {
        self.session_id.as_ref()
    }

    pub fn config_options(&self) -> Arc<Vec<ConfigOption>> {
        self.config_options.clone()
    }

    pub fn capabilities(&self) -> Option<&Capabilities> {
        self.capabilities.as_deref()
    }

    pub fn permission(&self) -> Option<&PermissionView> {
        self.permission.as_ref()
    }

    pub fn available_commands(&self) -> Arc<Vec<Command>> {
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

pub struct Turn {
    id: TurnId,
    outcome: oneshot::Receiver<TurnResult>,
    _lifetime: Arc<Lifetime>,
}

impl Turn {
    pub fn id(&self) -> TurnId {
        self.id
    }

    pub async fn result(self) -> Result<TurnResult, AgentError> {
        let Self {
            outcome, _lifetime, ..
        } = self;
        outcome
            .await
            .map_err(|_| AgentError::new("the agent runtime did not deliver the turn outcome"))
    }
}

impl fmt::Debug for Turn {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Turn")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

#[derive(Clone)]
pub struct Agent {
    id: AgentId,
    updates: watch::Receiver<Arc<AgentUpdate>>,
    _lifetime: Arc<Lifetime>,
}

impl Agent {
    pub fn id(&self) -> AgentId {
        self.id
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

    pub fn session_id(&self) -> Option<SessionId> {
        self.updates.borrow().agent.session_id.clone()
    }
    pub async fn resolve_permission(
        &self,
        id: crate::permission::PermissionId,
        selection: Option<String>,
    ) -> Result<(), AgentError> {
        let agent = self.id;
        crate::client::ask(&self.lifetime().commands, move |reply| {
            ClientCommand::ResolvePermission {
                agent,
                id,
                selection,
                reply,
            }
        })
        .await
    }

    pub async fn submit(&self, submission: impl Into<Submission>) -> Result<Turn, AgentError> {
        let submission = submission.into();
        let id = self.id;
        let receipt = crate::client::ask(&self.lifetime().commands, move |reply| {
            ClientCommand::Submit {
                agent: id,
                submission,
                reply,
            }
        })
        .await?;
        Ok(Turn {
            id: receipt.id,
            outcome: receipt.outcome,
            _lifetime: self._lifetime.clone(),
        })
    }

    pub async fn close(&self) -> Result<(), AgentError> {
        let id = self.id;
        crate::client::ask(&self.lifetime().commands, move |reply| {
            ClientCommand::CloseSession { agent: id, reply }
        })
        .await
    }

    pub async fn cancel(&self) -> Result<(), AgentError> {
        let id = self.id;
        crate::client::ask(&self.lifetime().commands, move |reply| {
            ClientCommand::Cancel { agent: id, reply }
        })
        .await
    }

    pub async fn set_config_choice(
        &self,
        config_id: String,
        value: String,
    ) -> Result<(), AgentError> {
        let id = self.id;
        crate::client::ask(&self.lifetime().commands, move |reply| {
            ClientCommand::SetConfigChoice {
                agent: id,
                config_id,
                value,
                reply,
            }
        })
        .await
    }

    pub async fn show_error(&self, message: String) {
        let _ = self
            .lifetime()
            .commands
            .send(ClientCommand::ShowError {
                agent: self.id,
                message,
            })
            .await;
    }

    pub fn watch(&self) -> watch::Receiver<Arc<AgentUpdate>> {
        self.updates.clone()
    }

    fn lifetime(&self) -> &Lifetime {
        &self._lifetime
    }

    pub(crate) fn new(
        id: AgentId,
        updates: watch::Receiver<Arc<AgentUpdate>>,
        lifetime: Arc<Lifetime>,
    ) -> Self {
        Self {
            id,
            updates,
            _lifetime: lifetime,
        }
    }
}

impl fmt::Debug for Agent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Agent")
            .field("id", &self.id)
            .field("status", &self.status())
            .finish()
    }
}

pub(crate) struct Lifetime {
    pub(crate) id: AgentId,
    pub(crate) commands: async_channel::Sender<ClientCommand>,
}

impl Drop for Lifetime {
    fn drop(&mut self) {
        let _ = self
            .commands
            .try_send(ClientCommand::Release { agent: self.id });
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Request {
    CreateSession,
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
        config_id: String,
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
    settlement: Option<(oneshot::Sender<TurnResult>, TurnResult)>,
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

    pub(crate) fn merge(&mut self, other: Transition) {
        self.changes.merge(other.changes);
        if other.request.is_some() {
            self.request = other.request;
        }
        if other.settlement.is_some() {
            debug_assert!(self.settlement.is_none());
            self.settlement = other.settlement;
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Step {
    id: &'static str,
    value: String,
    required: bool,
}

fn model_configuration_steps(model: &ModelConfig) -> Vec<Step> {
    let mut steps = Vec::new();
    if let Some(provider) = model.provider() {
        steps.push(Step {
            id: "provider",
            value: provider.to_owned(),
            required: true,
        });
    }
    if let Some(model) = model.model() {
        steps.push(Step {
            id: "model",
            value: model.to_owned(),
            required: true,
        });
    }
    if let Some(effort) = model.effort() {
        steps.push(Step {
            id: "thinking_effort",
            value: effort.to_owned(),
            required: false,
        });
    }
    steps
}

pub(crate) struct TurnReceipt {
    pub(crate) id: TurnId,
    pub(crate) outcome: oneshot::Receiver<TurnResult>,
}

struct ActiveTurn {
    id: TurnId,
    result: oneshot::Sender<TurnResult>,
    unsent: Option<Submission>,
    start: Option<usize>,
}

struct PendingConfigChoice {
    id: String,
    recovery_model: ModelConfig,
}

pub(crate) struct AgentState {
    id: AgentId,
    requested: ModelConfig,
    model: ModelConfig,
    session_id: Option<acp::SessionId>,
    transcript: Transcript,
    status: AgentStatus,
    active_turn: Option<ActiveTurn>,
    pending_config: Vec<Step>,
    pending_config_choice: Option<PendingConfigChoice>,
    config_options: Arc<Vec<acp::SessionConfigOption>>,
    available_commands: Arc<Vec<acp::AvailableCommand>>,
    capabilities: Option<Arc<acp::AgentCapabilities>>,
    permission: Option<PermissionView>,
    error: Option<AgentError>,
    model_refused: Option<AgentError>,
    rejection: Option<SubmissionRejection>,
    rejections: u64,
    completed_turns: u64,
    outcome: Option<TurnOutcome>,
    working_dir: PathBuf,
    mcp_servers: Vec<McpServerConfig>,
}

impl AgentState {
    pub(crate) fn new(id: AgentId, options: AgentOptions) -> Self {
        let model = options.model;
        Self {
            id,
            model: model.clone(),
            requested: model,
            session_id: None,
            transcript: Transcript::new(),
            status: AgentStatus::Ready,
            active_turn: None,
            pending_config: Vec::new(),
            pending_config_choice: None,
            config_options: Arc::default(),
            available_commands: Arc::default(),
            capabilities: None,
            permission: None,
            error: None,
            model_refused: None,
            rejection: None,
            rejections: 0,
            completed_turns: 0,
            outcome: None,
            working_dir: options.working_dir.unwrap_or_default(),
            mcp_servers: options.mcp_servers,
        }
    }

    pub(crate) fn loading(id: AgentId, options: AgentOptions) -> Self {
        let mut state = Self::new(id, options);
        state.status = AgentStatus::Loading;
        state
    }

    pub(crate) fn working_dir(&self) -> &std::path::Path {
        &self.working_dir
    }

    pub(crate) fn mcp_servers(&self) -> &[McpServerConfig] {
        &self.mcp_servers
    }

    pub(crate) fn id(&self) -> AgentId {
        self.id
    }

    pub(crate) fn session_id(&self) -> Option<&acp::SessionId> {
        self.session_id.as_ref()
    }

    pub(crate) fn set_session_id(&mut self, id: acp::SessionId) {
        self.session_id = Some(id);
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

    pub(crate) fn unbind(&mut self) -> Transition {
        debug_assert!(self.status.is_ready() && self.active_turn.is_none());
        self.session_id = None;
        self.transcript = Transcript::new();
        self.pending_config.clear();
        self.config_options = Arc::default();
        self.available_commands = Arc::default();
        self.model = self.requested.clone();
        self.model_refused = None;
        self.error = None;
        self.status_transition(AgentStatus::Ready)
            .transcript_change(TranscriptChange::Reset)
    }

    pub(crate) fn transcript(&self) -> &Transcript {
        &self.transcript
    }

    pub(crate) fn snapshot(&self) -> AgentSnapshot {
        AgentSnapshot {
            model: self.model.clone(),
            status: self.status,
            session_id: self.session_id.as_ref().map(SessionId::from_acp),
            config_options: Arc::new(
                self.config_options
                    .iter()
                    .filter_map(ConfigOption::from_acp)
                    .collect(),
            ),
            available_commands: Arc::new(
                self.available_commands
                    .iter()
                    .cloned()
                    .map(Command::from_acp)
                    .collect(),
            ),
            capabilities: self
                .capabilities
                .as_ref()
                .map(|caps| Arc::new(Capabilities::from_acp(caps))),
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
    ) -> Result<(TurnReceipt, Transition), AgentError> {
        if let Some(error) = &self.model_refused {
            return Err(error.clone());
        }
        let refusal = match self.status {
            AgentStatus::Ready | AgentStatus::Idle | AgentStatus::Disconnected => None,
            AgentStatus::Creating => Some("the agent is starting a session"),
            AgentStatus::Loading => Some("the agent is loading a session"),
            AgentStatus::Configuring => Some("a configuration change is in flight"),
            AgentStatus::Executing => Some("the agent is still answering"),
            AgentStatus::Cancelling => Some("the agent is still stopping"),
        };
        if let Some(message) = refusal {
            return Err(AgentError::new(message));
        }
        let unsupported = self.capabilities.as_ref().and_then(|caps| {
            let caps = &caps.prompt_capabilities;
            submission
                .input
                .iter()
                .chain(&submission.attachments)
                .find_map(|block| match block {
                    Content::Image(_) if !caps.image => Some("image"),
                    Content::Audio(_) if !caps.audio => Some("audio"),
                    Content::Resource(_) if !caps.embedded_context => Some("embedded resource"),
                    _ => None,
                })
        });
        debug_assert!(self.active_turn.is_none());
        let id = TurnId::next();
        let (result, outcome) = oneshot::channel();
        let receipt = TurnReceipt { id, outcome };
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
            return Ok((receipt, self.reject_unsent(error)));
        }
        let transition = match self.session_id.clone() {
            Some(session) if self.status == AgentStatus::Disconnected => self
                .status_transition(AgentStatus::Loading)
                .request(Request::LoadSession { session }),
            Some(session) => self.prepare_prompt_for(session),
            None => self
                .status_transition(AgentStatus::Creating)
                .request(Request::CreateSession),
        };
        Ok((receipt, transition))
    }

    pub(crate) fn bind(
        &mut self,
        id: acp::SessionId,
        config_options: Vec<acp::SessionConfigOption>,
    ) -> Transition {
        let mut transition = Transition::default();
        self.session_id = Some(id);
        self.replace_options(config_options);
        self.error = None;
        self.model_refused = None;
        self.pending_config = model_configuration_steps(&self.requested);
        transition.merge(self.status_transition(AgentStatus::Idle));
        transition.merge(self.advance_model_configuration());
        transition
    }

    pub(crate) fn restore(
        &mut self,
        id: acp::SessionId,
        transcript: Transcript,
        config_options: Vec<acp::SessionConfigOption>,
    ) -> Transition {
        self.session_id = Some(id);
        self.transcript = transcript;
        self.replace_options(config_options);
        self.error = None;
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
            let Some(session) = self.session_id.clone() else {
                self.pending_config.clear();
                transition.merge(self.prepare_pending_prompt());
                return transition;
            };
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
                config_id: step.id.to_owned(),
                value: acp::SessionConfigOptionValue::value_id(step.value),
            });
            return transition;
        }
    }

    fn reported_option_value(&self, id: &str) -> Option<String> {
        let option = self
            .config_options
            .iter()
            .find(|&option| option.id.to_string() == id)?;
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

    pub(crate) fn set_config_choice(
        &mut self,
        config_id: String,
        value: String,
    ) -> Result<Transition, AgentError> {
        if self.status != AgentStatus::Idle {
            return Err(AgentError::new("the agent is not idle"));
        }
        let Some(session) = self.session_id.clone() else {
            return Err(AgentError::new("the agent has no session yet"));
        };
        let option = self
            .config_options
            .iter()
            .find(|&option| option.id.to_string() == config_id);
        let boolean = matches!(
            option.map(|option| &option.kind),
            Some(acp::SessionConfigKind::Boolean(_))
        );
        if matches!(config_id.as_str(), "provider" | "model" | "thinking_effort") {
            self.pending_config_choice = Some(PendingConfigChoice {
                id: config_id.clone(),
                recovery_model: self.model_before_config_choice(),
            });
        }
        self.error = None;
        let value = if boolean {
            acp::SessionConfigOptionValue::boolean(value == "true")
        } else {
            acp::SessionConfigOptionValue::value_id(value)
        };
        let mut transition = self.status_transition(AgentStatus::Configuring);
        transition = transition.request(Request::SetConfigOption {
            session,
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

    pub(crate) fn abandon(&mut self, error: AgentError) -> Transition {
        self.error = Some(error.clone());
        self.pending_config.clear();
        let status = if self.session_id.is_some() {
            AgentStatus::Disconnected
        } else {
            AgentStatus::Ready
        };
        let mut transition = self.status_transition(status);
        transition.merge(self.reject_unsent(error));
        transition
    }

    pub(crate) fn disconnect(&mut self, error: Option<AgentError>) -> Transition {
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

    pub(crate) fn cancel(&mut self) -> Result<Transition, AgentError> {
        if self.status != AgentStatus::Executing {
            return Err(AgentError::new("the agent is not answering"));
        }
        let Some(session) = self.session_id.clone() else {
            return Err(AgentError::new("the agent has no session yet"));
        };
        let mut transition = Transition::default().request(Request::Cancel { session });
        transition.merge(self.status_transition(AgentStatus::Cancelling));
        Ok(transition)
    }

    pub(crate) fn replace_available_commands(&mut self, commands: Vec<acp::AvailableCommand>) {
        self.available_commands = Arc::new(commands);
    }

    pub(crate) fn apply(&mut self, update: acp::SessionUpdate) -> Transition {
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

    pub(crate) fn show_error(&mut self, message: String) -> Transition {
        self.error = Some(AgentError::new(message));
        Transition::default().state_changed()
    }

    pub(crate) fn finish(
        &mut self,
        turn: TurnId,
        result: Result<acp::PromptResponse, Error>,
    ) -> Transition {
        if self.active_turn.as_ref().map(|active| active.id) != Some(turn) {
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
            Ok(response) => TurnOutcome::Completed(StopReason::from_acp(response.stop_reason)),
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
            self.available_commands = Arc::default();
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
        let Some(session) = self.session_id.clone() else {
            return Transition::default();
        };
        self.prepare_prompt_for(session)
    }

    pub(crate) fn resume(&mut self) -> Transition {
        let Some(session) = self.session_id.clone() else {
            return Transition::default();
        };
        if self.status != AgentStatus::Disconnected {
            return Transition::default();
        }
        self.pending_config = model_configuration_steps(&self.requested);
        let mut transition = self.status_transition(AgentStatus::Loading);
        transition = transition.request(Request::LoadSession { session });
        transition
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
        self.config_options = Arc::new(options);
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
}

pub(crate) struct AgentEntry {
    pub(crate) state: AgentState,
    updates: watch::Sender<Arc<AgentUpdate>>,
    lifetime: Weak<Lifetime>,
}

impl AgentEntry {
    pub(crate) fn new(
        id: AgentId,
        options: AgentOptions,
        commands: async_channel::Sender<ClientCommand>,
    ) -> (Self, Agent) {
        Self::with_state(AgentState::new(id, options), commands)
    }

    pub(crate) fn loading(
        id: AgentId,
        options: AgentOptions,
        commands: async_channel::Sender<ClientCommand>,
    ) -> (Self, Agent) {
        Self::with_state(AgentState::loading(id, options), commands)
    }

    fn with_state(
        state: AgentState,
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
            id: state.id(),
            commands: commands.clone(),
        });
        let handle = Agent::new(state.id(), receiver, lifetime.clone());
        let entry = Self {
            state,
            updates,
            lifetime: Arc::downgrade(&lifetime),
        };
        (entry, handle)
    }

    pub(crate) fn handle(&self) -> Option<Agent> {
        let lifetime = self.lifetime.upgrade()?;
        Some(Agent::new(
            self.state.id(),
            self.updates.subscribe(),
            lifetime,
        ))
    }

    pub(crate) fn publish(&self, transition: Transition) {
        let previous = self.updates.borrow().clone();
        let state_changed = transition.changes.state_changed;
        let transcript_changed = !transition.changes.transcript.is_empty();

        debug_assert!(
            state_changed || self.state.snapshot() == *previous.agent,
            "the transition changed the agent state without reporting it"
        );
        debug_assert!(
            transcript_changed
                || Arc::ptr_eq(
                    &self.state.transcript().shared(),
                    &previous.transcript.messages(),
                ),
            "the transition changed the transcript without reporting a change"
        );

        if !state_changed && !transcript_changed {
            if let Some((result, settlement)) = transition.settlement {
                let _ = result.send(settlement);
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
            let _ = result.send(settlement);
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::agent::{AgentStatus, StopReason, Turn, TurnOutcome};
    use crate::model::ModelConfig;
    use crate::session::{SessionId, SessionQuery};
    use crate::submission::Submission;
    use crate::testing::{
        BackendEvent, Command, ConnectionEvent, SessionEvent, TestClient, fixtures,
    };
    use crate::update::AgentUpdate;
    use agent_client_protocol::schema::v1::{
        PromptResponse, SessionConfigOptionValue, SessionId as AcpSessionId,
        StopReason as AcpStopReason,
    };
    use std::sync::Arc;

    fn acp_select(
        id: &str,
        current: &str,
        choices: &[&str],
    ) -> agent_client_protocol::schema::v1::SessionConfigOption {
        use agent_client_protocol::schema::v1::{SessionConfigOption, SessionConfigSelectOption};
        SessionConfigOption::select(
            id.to_owned(),
            id.to_owned(),
            current.to_owned(),
            choices
                .iter()
                .map(|choice| {
                    SessionConfigSelectOption::new((*choice).to_owned(), (*choice).to_owned())
                })
                .collect::<Vec<_>>(),
        )
    }

    pub(super) async fn turn_result(turn: Turn) -> TurnOutcome {
        turn_result_full(turn).await.outcome
    }

    pub(super) async fn turn_result_full(turn: Turn) -> crate::TurnResult {
        tokio::time::timeout(std::time::Duration::from_secs(5), turn.result())
            .await
            .expect("the turn settled")
            .expect("the runtime delivered the outcome")
    }

    fn rejected(agent: &crate::Agent) -> Option<(String, String)> {
        let snapshot = agent.snapshot();
        snapshot.rejection().map(|rejection| {
            (
                rejection.submission.input_text(),
                rejection.error.message().to_owned(),
            )
        })
    }

    fn select(id: &str, current: &str, choices: &[&str]) -> crate::session::ConfigOption {
        use crate::session::{ConfigChoice, ConfigOptionKind};
        crate::session::ConfigOption {
            id: id.to_owned(),
            name: id.to_owned(),
            description: None,
            kind: ConfigOptionKind::Select {
                current: current.to_owned(),
                choices: choices
                    .iter()
                    .map(|choice| ConfigChoice {
                        value: (*choice).to_owned(),
                        label: (*choice).to_owned(),
                    })
                    .collect(),
            },
        }
    }

    fn model(provider: &str, model: &str, effort: Option<&str>) -> ModelConfig {
        ModelConfig {
            provider_id: provider.to_owned(),
            model_id: model.to_owned(),
            thinking_effort: effort.map(str::to_owned),
        }
    }

    #[tokio::test]
    async fn an_agent_exists_before_its_session_does() {
        let agents = TestClient::start();
        let agent = agents.create().await;
        assert_eq!(agent.status(), AgentStatus::Ready);
        assert!(agent.session_id().is_none());
        assert!(
            agents.commands().try_recv().is_err(),
            "nothing is spawned yet"
        );
    }

    #[tokio::test]
    async fn a_prompt_can_be_given_as_text_or_as_a_submission() {
        let agents = TestClient::start();
        let agent = agents.open_session("one").await;

        agent.submit("as str").await.unwrap();
        let Command::Prompt { content, .. } = agents.next().await else {
            panic!("expected a prompt");
        };
        assert_eq!(crate::testing::prompt_text(&content), "as str");
        agents.stream_then_finish(&[], Ok(PromptResponse::new(AcpStopReason::EndTurn)));
        agents.wait_status(&agent, AgentStatus::Idle).await;

        agent.submit("as owned".to_owned()).await.unwrap();
        let Command::Prompt { content, .. } = agents.next().await else {
            panic!("expected a prompt");
        };
        assert_eq!(crate::testing::prompt_text(&content), "as owned");
        agents.stream_then_finish(&[], Ok(PromptResponse::new(AcpStopReason::EndTurn)));
        agents.wait_status(&agent, AgentStatus::Idle).await;

        agent
            .submit(Submission::from("as submission"))
            .await
            .unwrap();
        let Command::Prompt { content, .. } = agents.next().await else {
            panic!("expected a prompt");
        };
        assert_eq!(crate::testing::prompt_text(&content), "as submission");
    }

    #[tokio::test]
    async fn a_default_model_config_leaves_every_choice_to_the_backend() {
        let agents = TestClient::start();
        let agent = agents.create_with(ModelConfig::default()).await;

        agents.prompt(&agent, "hello").await;
        let Command::New { .. } = agents.next().await else {
            panic!("expected a create request");
        };
        assert_eq!(agent.status(), AgentStatus::Creating);

        agents
            .feed(BackendEvent::Session(SessionEvent::Created {
                id: SessionId::new("one"),
                options: vec![
                    select("provider", "reported-provider", &["reported-provider"]),
                    select("model", "reported-model", &["reported-model"]),
                ],
            }))
            .await;

        let Command::Prompt { content, .. } = agents.next().await else {
            panic!("the prompt goes out without a configuration step");
        };
        assert_eq!(crate::testing::prompt_text(&content), "hello");
        assert_eq!(
            agent.snapshot().model().provider(),
            Some("reported-provider")
        );
        assert_eq!(agent.snapshot().model().model(), Some("reported-model"));
        assert!(agents.commands().try_recv().is_err());
    }

    #[tokio::test]
    async fn the_first_prompt_creates_a_session_and_is_sent_when_it_exists() {
        let agents = TestClient::start();
        let agent = agents.create().await;
        let updates = agents.record(&agent);

        agents.prompt(&agent, "hello").await;
        agents.create_request().await;
        agents.wait_status(&agent, AgentStatus::Creating).await;

        agents
            .feed(BackendEvent::Session(SessionEvent::Created {
                id: SessionId::new("one"),
                options: Vec::new(),
            }))
            .await;
        let Command::Prompt { session, content } = agents.next().await else {
            panic!("expected a prompt");
        };
        assert_eq!(session, SessionId::new("one"));
        assert_eq!(crate::testing::prompt_text(&content), "hello");
        agents.wait_status(&agent, AgentStatus::Executing).await;
        assert_eq!(agent.session_id(), Some(SessionId::new("one")));
        assert_eq!(agent.transcript().messages().len(), 1);
        let seen = updates.lock().expect("updates");
        let revisions: Vec<u64> = seen.iter().map(|update| update.revision).collect();
        assert!(
            revisions.windows(2).all(|pair| pair[0] < pair[1]),
            "revisions increase monotonically: {revisions:?}"
        );
        assert!(
            seen.iter()
                .any(|update| update.agent.status() == AgentStatus::Creating),
            "the creating state was published"
        );
    }

    #[tokio::test]
    async fn a_prompt_that_could_not_be_delivered_goes_back_to_the_caller() {
        let agents = TestClient::start();
        let agent = agents.create().await;
        let _events = agents.record(&agent);

        agents.prompt(&agent, "keep me").await;
        agents.create_request().await;
        agents
            .feed(BackendEvent::Session(SessionEvent::CreateFailed {
                message: "no provider".into(),
            }))
            .await;
        agents.wait_status(&agent, AgentStatus::Ready).await;

        let (_, error) = rejected(&agent).expect("the prompt came back");
        assert!(error.contains("no provider"), "{error}");
        let error = agent
            .snapshot()
            .error()
            .map(|error| error.message().to_owned())
            .unwrap_or_default();
        assert!(error.contains("no provider"), "{error}");
        assert!(agent.session_id().is_none());
    }

    #[tokio::test]
    async fn a_prompt_is_refused_while_the_agent_is_busy() {
        let agents = TestClient::start();
        let agent = agents.open_session("one").await;
        agents.prompt(&agent, "first").await;
        assert!(matches!(agents.next().await, Command::Prompt { .. }));

        let sent = agent.submit(Submission::text("second")).await;
        assert!(sent.is_err());
        assert!(agents.commands().try_recv().is_err());
    }

    #[tokio::test]
    async fn cancelling_stops_the_turn_once() {
        let agents = TestClient::start();
        let agent = agents.open_session("one").await;
        let turn = agent.submit(Submission::text("hello")).await.unwrap();
        assert!(matches!(agents.next().await, Command::Prompt { .. }));

        agent.cancel().await.expect("cancel is accepted");
        assert_eq!(agents.next().await, Command::Cancel("one".into()));
        agents.wait_status(&agent, AgentStatus::Cancelling).await;

        assert!(agent.cancel().await.is_err());
        assert!(agents.commands().try_recv().is_err());
        agents
            .feed(BackendEvent::Session(SessionEvent::Finished {
                id: SessionId::new("one"),
                result: Ok(PromptResponse::new(AcpStopReason::Cancelled)),
            }))
            .await;
        assert_eq!(turn_result(turn).await, TurnOutcome::Cancelled);
    }

    #[tokio::test]
    async fn a_turn_result_that_arrives_twice_finishes_the_turn_once() {
        let agents = TestClient::start();
        let agent = agents.open_session("one").await;
        agents.prompt(&agent, "hello").await;
        let Command::Prompt { .. } = agents.next().await else {
            panic!("expected a prompt");
        };

        agents
            .feed(BackendEvent::Session(SessionEvent::Finished {
                id: SessionId::new("one"),
                result: Ok(PromptResponse::new(AcpStopReason::EndTurn)),
            }))
            .await;
        agents.wait_status(&agent, AgentStatus::Idle).await;

        agents
            .feed(BackendEvent::Session(SessionEvent::Finished {
                id: SessionId::new("one"),
                result: Ok(PromptResponse::new(AcpStopReason::EndTurn)),
            }))
            .await;
        assert_eq!(agent.snapshot().completed_turns(), 1);
    }

    #[tokio::test]
    async fn a_disconnected_agent_resumes_its_own_session() {
        let agents = TestClient::start();
        let agent = agents.open_session("one").await;
        agents
            .feed(BackendEvent::Connection(ConnectionEvent::Disconnected))
            .await;
        agents.wait_status(&agent, AgentStatus::Disconnected).await;

        agents.prompt(&agent, "again").await;
        match agents.next().await {
            Command::Load { id, .. } => assert_eq!(id, SessionId::new("one")),
            other => panic!("expected a load request, got {other:?}"),
        }
        agents
            .feed(BackendEvent::Session(SessionEvent::Loaded {
                id: SessionId::new("one"),
                options: Vec::new(),
            }))
            .await;
        let Command::Prompt { session, content } = agents.next().await else {
            panic!("expected a prompt");
        };
        assert_eq!(session, SessionId::new("one"));
        assert_eq!(crate::testing::prompt_text(&content), "again");
    }

    #[tokio::test]
    async fn observers_are_told_when_the_agent_changes() {
        let agents = TestClient::start();
        let agent = agents.create().await;
        let mut watch = agent.watch();
        agents.prompt(&agent, "hello").await;
        tokio::time::timeout(std::time::Duration::from_secs(2), watch.changed())
            .await
            .expect("the observer sees the change")
            .expect("the agent is alive");
    }

    #[tokio::test]
    async fn a_prompt_can_carry_more_than_prose() {
        use crate::content::{Content, ResourceLink};

        let agents = TestClient::start();
        let agent = agents.open_session("one").await;
        let excerpt: Content = "Document excerpt".into();
        let link: Content = Content::ResourceLink(ResourceLink {
            name: "doc.pdf".into(),
            uri: "file:///doc.pdf".into(),
            description: None,
            mime_type: None,
            size: None,
            title: None,
        });
        agents.prompt_blocks(&agent, vec![excerpt, link]).await;

        let Command::Prompt { content, .. } = agents.next().await else {
            panic!("expected a prompt");
        };
        assert_eq!(content.len(), 2);
        assert_eq!(agent.transcript().messages().len(), 1);
        assert_eq!(agent.transcript().messages()[0].content.len(), 2);
    }

    #[tokio::test]
    async fn a_requested_provider_is_set_through_the_standard_config_option() {
        let agents = TestClient::start();
        let agent = agents.create_with(model("openai", "gpt-5", None)).await;
        agents.prompt(&agent, "hello").await;
        let Command::New { .. } = agents.next().await else {
            panic!("expected a create request");
        };

        agents
            .feed(BackendEvent::Session(SessionEvent::Created {
                id: SessionId::new("one"),
                options: vec![
                    select("provider", "google", &["google", "openai"]),
                    select("model", "gpt-5", &["gpt-5"]),
                ],
            }))
            .await;
        assert_eq!(
            agents.next().await,
            Command::SetConfigOption {
                session: "one".into(),
                config_id: "provider".into(),
                value: SessionConfigOptionValue::value_id("openai"),
            }
        );
        assert!(agents.commands().try_recv().is_err(), "the prompt waits");

        agents
            .feed(BackendEvent::Session(SessionEvent::ConfigOptions {
                id: SessionId::new("one"),
                options: vec![
                    select("provider", "openai", &["google", "openai"]),
                    select("model", "gpt-5", &["gpt-5"]),
                ],
            }))
            .await;
        let Command::Prompt { content, .. } = agents.next().await else {
            panic!("expected a prompt once the provider is reported");
        };
        assert_eq!(crate::testing::prompt_text(&content), "hello");
        assert_eq!(agent.snapshot().model().provider(), Some("openai"));
    }

    #[tokio::test]
    async fn a_provider_the_backend_cannot_offer_rejects_the_submission() {
        let agents = TestClient::start();
        let agent = agents.create_with(model("openai", "gpt-5", None)).await;
        let submission = Submission::text("hello");
        let turn = agent.submit(submission.clone()).await.unwrap();
        let Command::New { .. } = agents.next().await else {
            panic!("expected a create request");
        };

        agents
            .feed(BackendEvent::Session(SessionEvent::Created {
                id: SessionId::new("one"),
                options: vec![select("model", "gpt-5", &["gpt-5"])],
            }))
            .await;
        let TurnOutcome::Rejected(rejection) = turn_result(turn).await else {
            panic!("a missing provider option must reject the submission");
        };
        assert_eq!(rejection.submission, submission);
        assert!(rejection.error.message().contains("provider"));
        assert_eq!(agent.snapshot().rejection(), Some(&rejection));
        assert!(
            agent.submit(Submission::text("again")).await.is_err(),
            "later prompts are refused rather than run on another provider"
        );
        assert!(agents.commands().try_recv().is_err());
    }

    #[tokio::test]
    async fn the_model_is_applied_before_the_first_prompt() {
        let agents = TestClient::start();
        let agent = agents
            .create_with(model("openai", "gpt-5", Some("high")))
            .await;
        agents.prompt(&agent, "hello").await;

        let Command::New { .. } = agents.next().await else {
            panic!("expected a create request");
        };

        agents
            .feed(BackendEvent::Session(SessionEvent::Created {
                id: SessionId::new("one"),
                options: vec![
                    select("provider", "openai", &["openai"]),
                    select("model", "gpt-5-mini", &["gpt-5", "gpt-5-mini"]),
                    select("thinking_effort", "low", &["low", "high"]),
                ],
            }))
            .await;
        assert_eq!(
            agents.next().await,
            Command::SetConfigOption {
                session: "one".into(),
                config_id: "model".into(),
                value: SessionConfigOptionValue::value_id("gpt-5"),
            }
        );
        assert!(agents.commands().try_recv().is_err(), "the prompt waits");
        agents.wait_status(&agent, AgentStatus::Configuring).await;

        agents
            .feed(BackendEvent::Session(SessionEvent::ConfigOptions {
                id: SessionId::new("one"),
                options: vec![
                    select("provider", "openai", &["openai"]),
                    select("model", "gpt-5", &["gpt-5", "gpt-5-mini"]),
                    select("thinking_effort", "low", &["low", "high"]),
                ],
            }))
            .await;
        assert_eq!(
            agents.next().await,
            Command::SetConfigOption {
                session: "one".into(),
                config_id: "thinking_effort".into(),
                value: SessionConfigOptionValue::value_id("high"),
            }
        );

        agents
            .feed(BackendEvent::Session(SessionEvent::ConfigOptions {
                id: SessionId::new("one"),
                options: vec![
                    select("provider", "openai", &["openai"]),
                    select("model", "gpt-5", &["gpt-5", "gpt-5-mini"]),
                    select("thinking_effort", "high", &["low", "high"]),
                ],
            }))
            .await;
        let Command::Prompt { session, content } = agents.next().await else {
            panic!("expected a prompt");
        };
        assert_eq!(session, SessionId::new("one"));
        assert_eq!(crate::testing::prompt_text(&content), "hello");
        agents.wait_status(&agent, AgentStatus::Executing).await;
    }

    #[tokio::test]
    async fn a_model_the_session_does_not_offer_is_not_replaced_by_the_default() {
        let agents = TestClient::start();
        let agent = agents.create_with(model("openai", "gpt-5", None)).await;
        let _events = agents.record(&agent);
        agents.prompt(&agent, "keep me").await;
        let Command::New { .. } = agents.next().await else {
            panic!("expected a create request");
        };

        agents
            .feed(BackendEvent::Session(SessionEvent::Created {
                id: SessionId::new("one"),
                options: vec![select("provider", "openai", &["openai"])],
            }))
            .await;
        agents.wait_status(&agent, AgentStatus::Idle).await;
        let (_, error) = rejected(&agent).expect("the prompt came back");
        assert!(error.contains("no model option"), "{error}");
        assert!(
            agents.commands().try_recv().is_err(),
            "the prompt must not run on another model"
        );
        assert!(agent.snapshot().error().is_some());

        assert!(agent.submit(Submission::text("again")).await.is_err());
    }

    #[tokio::test]
    async fn a_rejected_model_is_reported_and_refuses_later_prompts() {
        let agents = TestClient::start();
        let agent = agents.create_with(model("openai", "gpt-5", None)).await;
        let _events = agents.record(&agent);
        let turn = agent.submit(Submission::text("keep me")).await.unwrap();
        let Command::New { .. } = agents.next().await else {
            panic!("expected a create request");
        };
        agents
            .feed(BackendEvent::Session(SessionEvent::Created {
                id: SessionId::new("one"),
                options: vec![
                    select("provider", "openai", &["openai"]),
                    select("model", "gpt-5-mini", &["gpt-5", "gpt-5-mini"]),
                ],
            }))
            .await;
        assert!(matches!(
            agents.next().await,
            Command::SetConfigOption { .. }
        ));

        agents
            .feed(BackendEvent::Session(SessionEvent::ConfigFailed {
                id: SessionId::new("one"),
                message: "no such model".into(),
            }))
            .await;
        let TurnOutcome::Rejected(rejection) = turn_result(turn).await else {
            panic!("configuration failure must reject the turn");
        };
        assert!(rejection.error.message().contains("no such model"));
        assert_eq!(agent.status(), AgentStatus::Idle);
        let (_, error) = rejected(&agent).expect("the prompt came back");
        assert!(error.contains("no such model"), "{error}");
        assert!(agent.submit(Submission::text("again")).await.is_err());
    }

    #[tokio::test]
    async fn an_effort_the_agent_does_not_offer_is_left_alone() {
        let agents = TestClient::start();
        let agent = agents
            .create_with(model("openai", "gpt-5", Some("high")))
            .await;
        agents.prompt(&agent, "hello").await;
        let Command::New { .. } = agents.next().await else {
            panic!("expected a create request");
        };
        agents
            .feed(BackendEvent::Session(SessionEvent::Created {
                id: SessionId::new("one"),
                options: vec![
                    select("provider", "openai", &["openai"]),
                    select("model", "gpt-5", &["gpt-5", "gpt-5-mini"]),
                ],
            }))
            .await;
        let Command::Prompt { session, .. } = agents.next().await else {
            panic!("expected a prompt");
        };
        assert_eq!(session, SessionId::new("one"));
        assert!(agent.snapshot().error().is_none());
    }

    #[tokio::test]
    async fn a_resumed_agent_keeps_the_model_the_session_stored() {
        let agents = TestClient::start();
        let agent = agents
            .open_session_with(
                "one",
                vec![
                    select("provider", "google", &["openai", "google"]),
                    select("model", "gemini", &["gemini"]),
                ],
            )
            .await;
        let snapshot = agent.snapshot();
        assert_eq!(snapshot.model().provider(), Some("google"));
        assert_eq!(snapshot.model().model(), Some("gemini"));
        assert_eq!(
            snapshot.config_options()[1],
            select("model", "gemini", &["gemini"])
        );
        agents.prompt(&agent, "hello").await;
        let Command::Prompt { session, .. } = agents.next().await else {
            panic!("expected a prompt, not a configuration change");
        };
        assert_eq!(session, SessionId::new("one"));
        agents.wait_status(&agent, AgentStatus::Executing).await;
    }

    #[tokio::test]
    async fn a_refused_manual_model_choice_is_not_retried_after_reconnecting() {
        let agents = TestClient::start();
        let session = SessionId::new("one");
        let options = || vec![select("model", "model-a", &["model-a", "model-b"])];
        let agent = agents.open_session_with("one", options()).await;
        agent
            .set_config_choice("model".into(), "model-b".into())
            .await
            .unwrap();
        assert_eq!(
            agents.next().await,
            Command::SetConfigOption {
                session: session.clone(),
                config_id: "model".into(),
                value: SessionConfigOptionValue::value_id("model-b"),
            }
        );
        agents
            .feed(BackendEvent::Session(SessionEvent::ConfigFailed {
                id: session.clone(),
                message: "model-b is not available".into(),
            }))
            .await;
        agents.wait_status(&agent, AgentStatus::Idle).await;
        assert_eq!(agent.snapshot().model().model(), Some("model-a"));
        assert!(
            agent
                .snapshot()
                .error()
                .unwrap()
                .message()
                .contains("not available")
        );

        let turn = agent
            .submit(Submission::text("still on model-a"))
            .await
            .unwrap();
        assert!(matches!(agents.next().await, Command::Prompt { .. }));
        agents.stream_then_finish(&[], Ok(PromptResponse::new(AcpStopReason::EndTurn)));
        assert_eq!(
            turn_result(turn).await,
            TurnOutcome::Completed(StopReason::EndTurn)
        );

        agents
            .feed(BackendEvent::Connection(ConnectionEvent::Disconnected))
            .await;
        agents.wait_status(&agent, AgentStatus::Disconnected).await;
        agents.prompt(&agent, "after reconnecting").await;
        agents.load_request().await;
        agents
            .feed(BackendEvent::Session(SessionEvent::Loaded {
                id: session,
                options: options(),
            }))
            .await;
        assert!(matches!(agents.next().await, Command::Prompt { .. }));
        assert_eq!(agent.snapshot().model().model(), Some("model-a"));
    }

    #[test]
    fn a_manual_provider_choice_uses_reported_values_and_clears_unavailable_effort() {
        use super::{AgentId, AgentState};

        let mut state = AgentState::new(
            AgentId::new(1),
            model("first", "model-a", Some("high")).into(),
        );
        state.bind(
            AcpSessionId::new("one"),
            vec![
                acp_select("provider", "first", &["first", "alias"]),
                acp_select("model", "model-a", &["model-a"]),
                acp_select("thinking_effort", "high", &["high"]),
            ],
        );
        assert_eq!(state.snapshot().model().effort(), Some("high"));
        state
            .set_config_choice("provider".into(), "alias".into())
            .unwrap();
        assert_eq!(state.requested.provider(), Some("first"));
        assert_eq!(state.requested.model(), Some("model-a"));

        let response = state.on_config_response(vec![
            acp_select("provider", "canonical", &["first", "canonical"]),
            acp_select("model", "model-b", &["model-b"]),
        ]);
        assert!(response.request.is_none());
        assert_eq!(state.status(), AgentStatus::Idle);
        assert_eq!(state.requested.provider(), Some("canonical"));
        assert_eq!(state.requested.model(), Some("model-b"));
        assert_eq!(state.requested.effort(), Some("high"));
        assert_eq!(state.snapshot().model().provider(), Some("canonical"));
        assert_eq!(state.snapshot().model().model(), Some("model-b"));
        assert_eq!(state.snapshot().model().effort(), None);
    }

    #[tokio::test]
    async fn an_unconfirmed_manual_choice_restores_the_last_reported_model_before_prompting() {
        let agents = TestClient::start();
        let session = SessionId::new("one");
        let options = |current| vec![select("model", current, &["model-a", "model-b"])];
        let agent = agents.open_session_with("one", options("model-a")).await;
        let old_mail = agents.connection_mail();
        agents.fail_next_config_callback().await;
        agent
            .set_config_choice("model".into(), "model-b".into())
            .await
            .unwrap();
        agents.wait_status(&agent, AgentStatus::Disconnected).await;

        let turn = agent
            .submit(Submission::text("use the last confirmed model"))
            .await
            .unwrap();
        assert!(old_mail.is_closed());
        let mut command = agents.next().await;
        if let Command::SetConfigOption { ref value, .. } = command {
            assert_eq!(value, &SessionConfigOptionValue::value_id("model-b"));
            command = agents.next().await;
        }
        assert!(matches!(command, Command::Load { id, .. } if id == session));
        agents
            .feed(BackendEvent::Session(SessionEvent::Loaded {
                id: session.clone(),
                options: options("model-b"),
            }))
            .await;
        assert_eq!(
            agents.next().await,
            Command::SetConfigOption {
                session: session.clone(),
                config_id: "model".into(),
                value: SessionConfigOptionValue::value_id("model-a"),
            }
        );
        assert_eq!(agent.status(), AgentStatus::Configuring);
        assert!(agents.commands().is_empty());
        agents
            .feed(BackendEvent::Session(SessionEvent::ConfigOptions {
                id: session,
                options: options("model-a"),
            }))
            .await;
        assert!(matches!(agents.next().await, Command::Prompt { .. }));
        assert_eq!(agent.snapshot().model().model(), Some("model-a"));
        agents.stream_then_finish(&[], Ok(PromptResponse::new(AcpStopReason::EndTurn)));
        assert_eq!(
            turn_result(turn).await,
            TurnOutcome::Completed(StopReason::EndTurn)
        );
    }

    #[tokio::test]
    async fn an_unobservable_configuration_rejects_the_unsent_prompt_and_recovers_on_retry() {
        let agents = TestClient::start();
        let agent = agents
            .create_with(model("target-provider", "target-model", None))
            .await;
        let session = SessionId::new("stored");
        let options = |provider, model| {
            vec![
                select(
                    "provider",
                    provider,
                    &["original-provider", "target-provider"],
                ),
                select("model", model, &["original-model", "target-model"]),
            ]
        };
        let submission = Submission {
            input: vec!["question".into()],
            attachments: vec!["context".into()],
        };

        agents.fail_next_config_callback().await;
        let turn = agent.submit(submission.clone()).await.unwrap();
        agents.create_request().await;
        let old_mail = agents.connection_mail();
        agents
            .feed(BackendEvent::Session(SessionEvent::Created {
                id: session.clone(),
                options: options("original-provider", "original-model"),
            }))
            .await;
        let TurnOutcome::Rejected(rejection) = turn_result(turn).await else {
            panic!("an unconfirmed configuration must reject the unsent prompt");
        };
        assert_eq!(rejection.submission, submission);
        assert!(
            rejection
                .error
                .message()
                .contains("configuration result callback")
        );
        assert!(agent.transcript().messages().is_empty());

        let retry = agent.submit(rejection.submission).await.unwrap();
        assert!(old_mail.is_closed());
        assert_eq!(agents.connection_count(), 2);
        let mut command = agents.next().await;
        if let Command::SetConfigOption { ref config_id, .. } = command {
            assert_eq!(config_id, "provider");
            command = agents.next().await;
        }
        assert!(matches!(command, Command::Load { id, .. } if id == session));
        agents
            .feed(BackendEvent::Session(SessionEvent::Loaded {
                id: session.clone(),
                options: options("target-provider", "original-model"),
            }))
            .await;
        assert_eq!(
            agents.next().await,
            Command::SetConfigOption {
                session: session.clone(),
                config_id: "model".into(),
                value: SessionConfigOptionValue::value_id("target-model"),
            }
        );
        assert_eq!(agent.snapshot().model().model(), Some("original-model"));
        assert!(agents.commands().is_empty());

        agents
            .feed(BackendEvent::Session(SessionEvent::ConfigOptions {
                id: session.clone(),
                options: options("target-provider", "target-model"),
            }))
            .await;
        assert_eq!(
            agents.next().await,
            Command::Prompt {
                session,
                content: vec!["question".into(), "context".into()],
            }
        );
        agents.stream_then_finish(&[], Ok(PromptResponse::new(AcpStopReason::EndTurn)));
        assert_eq!(
            turn_result(retry).await,
            TurnOutcome::Completed(StopReason::EndTurn)
        );
        assert_eq!(agent.snapshot().model().model(), Some("target-model"));
        assert_eq!(agent.snapshot().completed_turns(), 2);
    }

    #[tokio::test]
    async fn two_agents_keep_their_own_sessions_and_messages() {
        let agents = TestClient::start();
        let first = agents.create().await;
        let second = agents.create().await;

        let first_turn = first.submit(Submission::text("for one")).await.unwrap();
        let second_turn = second.submit(Submission::text("for two")).await.unwrap();
        assert_ne!(first_turn.id(), second_turn.id());
        let Command::New { .. } = agents.next().await else {
            panic!("expected a create request");
        };
        let Command::New { .. } = agents.next().await else {
            panic!("expected a create request");
        };

        agents
            .feed(BackendEvent::Session(SessionEvent::Created {
                id: SessionId::new("one"),
                options: Vec::new(),
            }))
            .await;
        agents.wait_status(&first, AgentStatus::Executing).await;
        let Command::Prompt { session, content } = agents.next().await else {
            panic!("expected a prompt");
        };
        assert_eq!(session, SessionId::new("one"));
        assert_eq!(crate::testing::prompt_text(&content), "for one");

        agents
            .feed(BackendEvent::Session(SessionEvent::Created {
                id: SessionId::new("two"),
                options: Vec::new(),
            }))
            .await;
        agents.wait_status(&second, AgentStatus::Executing).await;
        let Command::Prompt { session, content } = agents.next().await else {
            panic!("expected a prompt");
        };
        assert_eq!(session, SessionId::new("two"));
        assert_eq!(crate::testing::prompt_text(&content), "for two");

        agents.feed(history("two", "answer two")).await;
        agents
            .wait(&second, |update| update.messages().len() == 2)
            .await;
        assert_eq!(first.transcript().messages().len(), 1);
        assert_eq!(second.transcript().messages()[1].text(), "answer two");

        agents.stream_then_finish(&[], Ok(PromptResponse::new(AcpStopReason::EndTurn)));
        assert_eq!(
            turn_result(first_turn).await,
            TurnOutcome::Completed(StopReason::EndTurn)
        );
        assert_eq!(second.status(), AgentStatus::Executing);
        agents.stream_then_finish(&[], Err(agent_client_protocol::Error::method_not_found()));
        assert!(matches!(
            turn_result(second_turn).await,
            TurnOutcome::Failed(_)
        ));
        assert!(second.snapshot().rejection().is_none());
    }

    fn history(session: &str, text: &str) -> BackendEvent {
        BackendEvent::Session(SessionEvent::Update(Box::new(
            agent_client_protocol::schema::v1::SessionNotification::new(
                AcpSessionId::new(session.to_owned()),
                agent_client_protocol::schema::v1::SessionUpdate::AgentMessageChunk(
                    agent_client_protocol::schema::v1::ContentChunk::new(text.to_owned().into()),
                ),
            ),
        )))
    }

    #[tokio::test]
    async fn a_create_answer_nobody_waits_on_opens_nothing() {
        let agents = TestClient::start();
        let agent = agents.create().await;

        agents
            .feed(BackendEvent::Session(SessionEvent::Created {
                id: SessionId::new("ghost"),
                options: Vec::new(),
            }))
            .await;
        assert_eq!(agent.status(), AgentStatus::Ready);
        assert!(agent.session_id().is_none());
        assert!(agents.commands().try_recv().is_err());
    }

    #[tokio::test]
    async fn a_listing_answers_the_page_request() {
        let agents = TestClient::start();
        let client = agents.client().clone();
        let fetch =
            tokio::spawn(async move { client.list_sessions_page(SessionQuery::new()).await });
        let Command::List = agents.next().await else {
            panic!("expected a listing request");
        };
        let info = crate::session::SessionInfo {
            session_id: SessionId::new("one"),
            cwd: std::path::PathBuf::from("/"),
            title: Some("First chat".into()),
            additional_directories: Vec::new(),
        };
        agents
            .feed(BackendEvent::Session(SessionEvent::Listed {
                sessions: vec![info.clone()],
            }))
            .await;
        let page = tokio::time::timeout(std::time::Duration::from_secs(2), fetch)
            .await
            .expect("an answer")
            .expect("the task finished")
            .expect("the listing succeeded");
        assert_eq!(page.sessions, vec![info]);
        assert!(page.next_cursor.is_none());
        assert!(agents.commands().try_recv().is_err());
    }

    #[tokio::test]
    async fn a_prompt_that_never_left_a_dropped_connection_comes_back() {
        let agents = TestClient::start();
        let agent = agents.create().await;
        let _events = agents.record(&agent);
        agents.prompt(&agent, "keep me").await;
        agents.create_request().await;

        agents
            .feed(BackendEvent::Connection(ConnectionEvent::Disconnected))
            .await;
        agents.wait_status(&agent, AgentStatus::Ready).await;
        assert_eq!(
            rejected(&agent).map(|(text, _)| text),
            Some("keep me".to_owned())
        );
        assert!(agent.snapshot().error().is_some());
    }

    #[tokio::test]
    async fn a_load_can_finish_when_the_backend_waits_for_permission_denial() {
        let backend = TestClient::start();
        let agent = backend.request_session("stored").await;
        backend.load_request().await;
        backend.finish_load_after_permission_denial();
        backend.wait_status(&agent, AgentStatus::Idle).await;
        assert!(agent.snapshot().permission().is_none());
    }

    #[tokio::test]
    async fn an_update_reuses_the_snapshot_it_did_not_change() {
        let backend = TestClient::start();
        let agent = backend.open_session("one").await;
        let updates = backend.record(&agent);
        let turn = agent.submit(Submission::text("hello")).await.unwrap();
        assert!(matches!(backend.next().await, Command::Prompt { .. }));
        backend.stream_then_finish(&[], Ok(PromptResponse::new(AcpStopReason::EndTurn)));
        turn_result(turn).await;
        backend.wait_status(&agent, AgentStatus::Idle).await;

        let seen = updates.lock().expect("updates");
        let mut previous: Option<&Arc<AgentUpdate>> = None;
        for update in seen.iter() {
            if let Some(before) = previous
                && update.follows(before.revision)
            {
                assert_eq!(
                    update.changes.state_changed,
                    !Arc::ptr_eq(&update.agent, &before.agent),
                    "a contiguous update rebuilds the snapshot only when the state changed"
                );
                assert_eq!(
                    !update.changes.transcript.is_empty(),
                    !Arc::ptr_eq(&update.transcript, &before.transcript),
                    "a contiguous update rebuilds the transcript only when a change was reported"
                );
            }
            previous = Some(update);
        }
    }

    #[tokio::test]
    async fn closing_a_session_publishes_a_transcript_reset() {
        let backend = TestClient::start();
        let agent = backend.open_session("one").await;
        agent.submit(Submission::text("hello")).await.unwrap();
        assert!(matches!(backend.next().await, Command::Prompt { .. }));
        backend.stream_then_finish(&[], Ok(PromptResponse::new(AcpStopReason::EndTurn)));
        backend.wait_status(&agent, AgentStatus::Idle).await;
        assert_eq!(agent.transcript().len(), 1);
        let updates = backend.record(&agent);

        agent.close().await.unwrap();
        backend.next().await;
        backend.wait_status(&agent, AgentStatus::Ready).await;

        assert!(agent.transcript().is_empty());
        let seen = updates.lock().expect("updates");
        let reset = seen
            .iter()
            .find(|update| update.transcript.is_empty())
            .expect("the reset was published");
        assert_eq!(
            reset.changes.transcript,
            vec![crate::TranscriptChange::Reset]
        );
        assert!(
            reset.changes.state_changed,
            "the close publishes both at once"
        );
    }

    #[tokio::test]
    async fn permissions_are_queued_only_for_sessions_an_agent_holds() {
        let agents = TestClient::start();
        let (unknown, mut unknown_reply) = fixtures::permission("nobody");
        agents
            .feed(BackendEvent::Permission(Box::new(unknown)))
            .await;
        unknown_reply.assert_cancelled();

        let agent = agents.open_session("one").await;
        let (known, mut known_reply) = fixtures::permission("one");
        agents.feed(BackendEvent::Permission(Box::new(known))).await;
        let permission = wait_permission(&agent).await;
        known_reply.assert_pending();
        agent
            .resolve_permission(permission.id, Some("allow".into()))
            .await
            .expect("the answer is accepted");
        known_reply.assert_selected("allow");
        wait_permission_idle(&agent).await;
    }

    #[tokio::test]
    async fn only_the_owning_agent_can_answer_the_active_permission() {
        let backend = TestClient::start();
        let first = backend.open_session("one").await;
        let second = backend.open_session("two").await;
        let (one, mut one_reply) = fixtures::permission("one");
        let (two, mut two_reply) = fixtures::permission("two");
        backend.feed(BackendEvent::Permission(Box::new(one))).await;
        backend.feed(BackendEvent::Permission(Box::new(two))).await;
        let active = wait_permission(&first).await;
        assert!(second.snapshot().permission().is_none());
        assert!(second.resolve_permission(active.id, None).await.is_err());
        one_reply.assert_pending();
        two_reply.assert_pending();
        first.resolve_permission(active.id, None).await.unwrap();
        one_reply.assert_cancelled();
        let promoted = wait_permission(&second).await;
        assert!(first.snapshot().permission().is_none());
        second
            .resolve_permission(promoted.id, Some("allow".into()))
            .await
            .unwrap();
        two_reply.assert_selected("allow");
    }

    async fn wait_permission(agent: &crate::Agent) -> crate::PermissionView {
        let mut watch = agent.watch();
        for _ in 0..500 {
            if let Some(active) = watch.borrow_and_update().agent.permission().cloned() {
                return active;
            }
            if tokio::time::timeout(std::time::Duration::from_millis(20), watch.changed())
                .await
                .is_err()
            {
                continue;
            }
        }
        panic!("the agent never observed its permission");
    }

    async fn wait_permission_idle(agent: &crate::Agent) {
        let mut watch = agent.watch();
        for _ in 0..500 {
            if watch.borrow_and_update().agent.permission().is_none() {
                return;
            }
            let _ =
                tokio::time::timeout(std::time::Duration::from_millis(20), watch.changed()).await;
        }
        panic!("the permission queue never emptied");
    }

    #[tokio::test]
    async fn dropping_the_last_handle_releases_the_agent() {
        let agents = TestClient::start();
        let agent = agents.open_session("one").await;

        drop(agent);

        assert_eq!(agents.next().await, Command::Close("one".into()));
    }

    #[tokio::test]
    async fn opening_the_same_session_twice_returns_one_agent() {
        let agents = TestClient::start();
        let first = agents.client().open("one").await.expect("an agent");
        let second = agents.client().open("one").await.expect("the same agent");

        assert_eq!(first.id(), second.id());
        let Command::Load { .. } = agents.next().await else {
            panic!("expected one load request");
        };
        assert!(
            agents.commands().try_recv().is_err(),
            "the second open joins the load instead of starting another"
        );

        agents
            .feed(BackendEvent::Session(SessionEvent::Loaded {
                id: SessionId::new("one"),
                options: Vec::new(),
            }))
            .await;
        agents.wait_status(&first, AgentStatus::Idle).await;
        assert_eq!(first.id(), second.id());
    }

    #[tokio::test]
    async fn a_model_the_agent_does_not_report_is_refused() {
        let agents = TestClient::start();
        let agent = agents.create_with(model("openai", "gpt-5", None)).await;
        agents.prompt(&agent, "keep me").await;
        let Command::New { .. } = agents.next().await else {
            panic!("expected a create request");
        };
        agents
            .feed(BackendEvent::Session(SessionEvent::Created {
                id: SessionId::new("one"),
                options: vec![
                    select("provider", "openai", &["openai"]),
                    select("model", "gpt-5-mini", &["gpt-5", "gpt-5-mini"]),
                ],
            }))
            .await;
        assert!(matches!(
            agents.next().await,
            Command::SetConfigOption { .. }
        ));

        agents
            .feed(BackendEvent::Session(SessionEvent::ConfigOptions {
                id: SessionId::new("one"),
                options: vec![
                    select("provider", "openai", &["openai"]),
                    select("model", "gpt-5-mini", &["gpt-5", "gpt-5-mini"]),
                ],
            }))
            .await;
        agents.wait_status(&agent, AgentStatus::Idle).await;
        let (_, error) = rejected(&agent).expect("the prompt came back");
        assert!(error.contains("gpt-5-mini"), "{error}");
        assert!(agents.commands().try_recv().is_err(), "no prompt is sent");
        assert!(agent.submit(Submission::text("again")).await.is_err());
    }

    #[tokio::test]
    async fn a_disconnected_agent_reports_loading_before_it_reloads() {
        let agents = TestClient::start();
        let agent = agents.open_session("one").await;
        agents
            .feed(BackendEvent::Connection(ConnectionEvent::Disconnected))
            .await;
        agents.wait_status(&agent, AgentStatus::Disconnected).await;

        let again = agents.client().open("one").await.expect("the agent");
        assert_eq!(again.id(), agent.id());
        assert_eq!(again.status(), AgentStatus::Loading);
        let Command::Load { id, .. } = agents.next().await else {
            panic!("expected a load request");
        };
        assert_eq!(id, SessionId::new("one"));
    }

    #[tokio::test]
    async fn a_late_subscriber_reads_the_latest_state_and_sees_the_gap() {
        let agents = TestClient::start();
        let agent = agents.open_session("one").await;
        let mut watch = agent.watch();
        let start = watch.borrow_and_update().revision;

        for ix in 0..300 {
            agents.feed(history("one", &format!(" {ix}"))).await;
        }
        tokio::time::timeout(std::time::Duration::from_secs(2), watch.changed())
            .await
            .expect("an update")
            .expect("the agent is alive");
        let update = watch.borrow_and_update().clone();
        assert!(
            !update.follows(start),
            "intermediate revisions were coalesced into one update"
        );
        assert_eq!(update.transcript.messages().len(), 1);
        assert_eq!(
            update.transcript.messages()[0].text(),
            agent.transcript().messages()[0].text()
        );
        assert_eq!(update.revision, agent.current().revision);
    }

    #[tokio::test]
    async fn a_finished_turn_reports_its_outcome_in_the_snapshot() {
        let agents = TestClient::start();
        let agent = agents.open_session("one").await;
        agents.prompt(&agent, "hello").await;
        let Command::Prompt { .. } = agents.next().await else {
            panic!("expected a prompt");
        };

        agents
            .feed(BackendEvent::Session(SessionEvent::Finished {
                id: SessionId::new("one"),
                result: Err(agent_client_protocol::Error::internal_error()),
            }))
            .await;
        agents.wait_status(&agent, AgentStatus::Idle).await;
        let snapshot = agent.snapshot();
        assert_eq!(snapshot.completed_turns(), 1);
        assert!(
            snapshot
                .outcome()
                .is_some_and(|outcome| outcome.is_failure())
        );
    }

    #[tokio::test]
    async fn a_turns_chunks_arrive_before_the_response_that_ends_it() {
        let agents = TestClient::start();
        let agent = agents.open_session("one").await;
        let updates = agents.record(&agent);
        let turn = agent.submit(Submission::text("hello")).await.unwrap();
        assert!(matches!(agents.next().await, Command::Prompt { .. }));

        agents.stream_then_finish(
            &["first ", "answer"],
            Ok(PromptResponse::new(AcpStopReason::EndTurn)),
        );
        let completed = TurnOutcome::Completed(StopReason::EndTurn);
        assert_eq!(turn_result(turn).await, completed);
        let snapshot = agent.snapshot();
        assert_eq!(snapshot.status(), AgentStatus::Idle);
        assert_eq!(snapshot.outcome(), Some(&completed));

        let messages = agent.transcript().messages();
        assert_eq!(
            messages.last().map(|message| message.text()),
            Some("first answer".to_owned())
        );
        let seen = updates.lock().expect("updates");
        assert!(
            seen.iter().any(
                |update| !update.changes.transcript.is_empty() && !update.changes.state_changed
            ),
            "a chunk publishes a transcript change without a state change"
        );
        let finished = seen
            .iter()
            .find(|update| update.agent.outcome() == Some(&completed))
            .expect("the completion was published");
        assert!(
            finished.changes.state_changed,
            "a completion publishes a state change"
        );
        assert_eq!(
            finished.transcript.messages().last().map(|m| m.text()),
            Some("first answer".to_owned()),
            "the last chunk is already in the transcript when the outcome is visible"
        );
    }

    #[tokio::test]
    async fn a_dropped_connection_ends_the_running_turn_as_interrupted() {
        let agents = TestClient::start();
        let agent = agents.open_session("one").await;
        let updates = agents.record(&agent);
        let turn = agent.submit(Submission::text("hello")).await.unwrap();
        assert!(matches!(agents.next().await, Command::Prompt { .. }));

        agents
            .feed(BackendEvent::Connection(ConnectionEvent::Disconnected))
            .await;
        assert_eq!(turn_result(turn).await, TurnOutcome::Interrupted);
        agents.wait_status(&agent, AgentStatus::Disconnected).await;

        let snapshot = agent.snapshot();
        assert_eq!(snapshot.completed_turns(), 1);
        assert!(
            snapshot.rejection().is_none(),
            "an observed prompt is not safe to retry"
        );
        assert!(
            snapshot
                .outcome()
                .is_some_and(|outcome| outcome.is_unknown())
        );
        assert!(updates.lock().expect("updates").iter().any(|update| {
            update.changes.state_changed
                && update
                    .agent
                    .outcome()
                    .is_some_and(|outcome| outcome.is_unknown())
        }));
    }

    #[tokio::test]
    async fn a_turn_keeps_its_agent_alive_while_awaiting_the_result() {
        let agents = TestClient::start();
        let agent = agents.create().await;
        let turn = agent
            .submit(Submission::text("keep running"))
            .await
            .unwrap();
        drop(agent);
        agents.create_request().await;
        let session = SessionId::new("owned-by-turn");
        agents
            .feed(BackendEvent::Session(SessionEvent::Created {
                id: session.clone(),
                options: Vec::new(),
            }))
            .await;
        assert!(matches!(agents.next().await, Command::Prompt { .. }));
        agents.stream_then_finish(&[], Ok(PromptResponse::new(AcpStopReason::EndTurn)));
        assert_eq!(
            turn_result(turn).await,
            TurnOutcome::Completed(StopReason::EndTurn)
        );
        assert_eq!(agents.next().await, Command::Close(session));
    }

    #[tokio::test]
    async fn a_prompt_not_dispatched_is_settled_once_even_if_the_connection_then_drops() {
        use super::{AgentEntry, AgentError, AgentId};

        let (commands, _) = async_channel::unbounded();
        let (mut entry, agent) =
            AgentEntry::new(AgentId::new(1), ModelConfig::default().into(), commands);
        let transition = entry.state.bind(AcpSessionId::new("one"), Vec::new());
        entry.publish(transition);
        let submission = Submission::text("keep me");
        let (mut receipt, transition) = entry.state.submit(submission.clone()).unwrap();
        let request = transition.request.unwrap();
        let transition = entry
            .state
            .on_dispatch_failure(&request, AgentError::new("could not dispatch"));
        entry.publish(transition);
        let transition = entry.state.disconnect(None);
        entry.publish(transition);
        let transition = entry
            .state
            .finish(receipt.id, Ok(PromptResponse::new(AcpStopReason::EndTurn)));
        entry.publish(transition);

        let TurnOutcome::Rejected(rejection) = receipt.outcome.try_recv().unwrap().outcome else {
            panic!("the original submission should be recovered");
        };
        assert_eq!(rejection.submission, submission);
        let snapshot = agent.snapshot();
        assert_eq!(snapshot.completed_turns(), 1);
        assert_eq!(snapshot.rejections(), 1);
        assert_eq!(snapshot.outcome(), Some(&TurnOutcome::Rejected(rejection)));
        assert!(agent.transcript().messages().is_empty());
    }
}

#[cfg(test)]
mod closing_tests {
    use crate::agent::{AgentStatus, StopReason, TurnOutcome};
    use crate::session::SessionId;
    use crate::submission::Submission;
    use crate::testing::{BackendEvent, Command, ConnectionEvent, SessionEvent, TestClient};
    use agent_client_protocol::schema::v1::{
        ContentChunk, PromptResponse, SessionId as AcpSessionId, SessionNotification,
        SessionUpdate, StopReason as AcpStopReason, ToolCall,
    };

    async fn turn_result_full(turn: crate::agent::Turn) -> crate::TurnResult {
        tokio::time::timeout(std::time::Duration::from_secs(5), turn.result())
            .await
            .expect("the turn settled")
            .expect("the runtime delivered the outcome")
    }

    #[tokio::test]
    async fn a_session_made_for_a_released_agent_is_closed() {
        let agents = TestClient::start();
        let agent = agents.create().await;
        agents.prompt(&agent, "hello").await;
        assert!(matches!(agents.next().await, Command::New { .. }));

        drop(agent);
        agents
            .feed(BackendEvent::Session(SessionEvent::Created {
                id: SessionId::new("one"),
                options: Vec::new(),
            }))
            .await;

        assert_eq!(
            agents.next().await,
            Command::Close(SessionId::new("one")),
            "the session nobody owns is closed"
        );
    }

    #[tokio::test]
    async fn a_turn_that_finished_before_the_drop_keeps_its_outcome() {
        let agents = TestClient::start();
        let agent = agents.open_session("one").await;
        agents.prompt(&agent, "hello").await;
        assert!(matches!(agents.next().await, Command::Prompt { .. }));

        agents
            .feed(BackendEvent::Session(SessionEvent::Finished {
                id: SessionId::new("one"),
                result: Ok(PromptResponse::new(AcpStopReason::EndTurn)),
            }))
            .await;
        agents.wait_status(&agent, AgentStatus::Idle).await;

        agents
            .feed(BackendEvent::Connection(ConnectionEvent::Disconnected))
            .await;
        agents.wait_status(&agent, AgentStatus::Disconnected).await;

        let snapshot = agent.snapshot();
        assert_eq!(snapshot.completed_turns(), 1, "the turn ended once");
        assert_eq!(
            snapshot.outcome(),
            Some(&TurnOutcome::Completed(StopReason::EndTurn))
        );
    }

    #[tokio::test]
    async fn a_session_reopened_while_loading_waits_for_the_first_load() {
        let agents = TestClient::start();
        let first = agents.request_session("one").await;
        assert!(matches!(agents.next().await, Command::Load { .. }));
        agents.feed(chunk("one", "old")).await;

        drop(first);
        let second = agents.request_session("one").await;
        let joined = agents.request_session("one").await;
        assert_eq!(joined.id(), second.id(), "callers share the waiting load");
        assert!(
            agents.commands().try_recv().is_err(),
            "a second load must not start while the first is still streaming"
        );

        agents.feed(chunk("one", "old too")).await;

        agents
            .feed(BackendEvent::Session(SessionEvent::Loaded {
                id: SessionId::new("one"),
                options: Vec::new(),
            }))
            .await;
        assert!(matches!(agents.next().await, Command::Load { .. }));

        agents.feed(chunk("one", "new")).await;
        agents
            .feed(BackendEvent::Session(SessionEvent::Loaded {
                id: SessionId::new("one"),
                options: Vec::new(),
            }))
            .await;
        agents.wait_status(&second, AgentStatus::Idle).await;

        let messages = second.transcript().messages();
        assert_eq!(
            messages
                .iter()
                .map(|message| message.text())
                .collect::<Vec<_>>(),
            ["new"],
            "the released agent's history is not mixed into the new transcript"
        );
    }

    #[tokio::test]
    async fn a_turn_result_carries_only_its_own_messages() {
        fn update(session: &str, update: SessionUpdate) -> BackendEvent {
            BackendEvent::Session(SessionEvent::Update(Box::new(SessionNotification::new(
                AcpSessionId::new(session),
                update,
            ))))
        }

        let agents = TestClient::start();
        let agent = agents.open_session("one").await;

        let first = agent.submit(Submission::text("first")).await.unwrap();
        let first_id = first.id();
        assert!(matches!(agents.next().await, Command::Prompt { .. }));
        agents
            .feed(update(
                "one",
                SessionUpdate::AgentThoughtChunk(ContentChunk::new("thinking".into())),
            ))
            .await;
        agents
            .feed(update(
                "one",
                SessionUpdate::ToolCall(ToolCall::new("read-1", "Read")),
            ))
            .await;
        agents.stream_then_finish(
            &["first ", "answer"],
            Ok(PromptResponse::new(AcpStopReason::EndTurn)),
        );
        let first = turn_result_full(first).await;
        assert_eq!(first.id, first_id);
        assert_eq!(first.outcome, TurnOutcome::Completed(StopReason::EndTurn));
        assert_eq!(first.messages.len(), 2);
        assert_eq!(first.messages[0].text(), "first");
        assert_eq!(first.messages[1].role, crate::Role::Assistant);
        assert_eq!(first.answer(), "first answer");

        let second = agent.submit(Submission::text("second")).await.unwrap();
        let second_id = second.id();
        assert!(matches!(agents.next().await, Command::Prompt { .. }));
        agents.stream_then_finish(
            &["second answer"],
            Ok(PromptResponse::new(AcpStopReason::EndTurn)),
        );
        let second = turn_result_full(second).await;
        assert_ne!(second.id, first_id);
        assert_eq!(second.id, second_id);
        assert_eq!(second.messages.len(), 2);
        assert_eq!(second.messages[0].text(), "second");
        assert_eq!(second.messages[1].text(), "second answer");
        assert_eq!(second.answer(), "second answer");
        assert_eq!(agent.transcript().messages().len(), 4);
    }

    #[tokio::test]
    async fn a_resumed_turn_reports_only_the_new_turn_messages() {
        let agents = TestClient::start();
        let agent = agents.open_session("one").await;
        agents
            .feed(BackendEvent::Connection(ConnectionEvent::Disconnected))
            .await;
        agents.wait_status(&agent, AgentStatus::Disconnected).await;

        let turn = agent.submit(Submission::text("again")).await.unwrap();
        assert!(matches!(agents.next().await, Command::Load { .. }));
        agents
            .feed(BackendEvent::Session(SessionEvent::Loaded {
                id: SessionId::new("one"),
                options: Vec::new(),
            }))
            .await;
        assert!(matches!(agents.next().await, Command::Prompt { .. }));
        agents.stream_then_finish(
            &["fresh answer"],
            Ok(PromptResponse::new(AcpStopReason::EndTurn)),
        );

        let result = turn_result_full(turn).await;
        assert_eq!(result.outcome, TurnOutcome::Completed(StopReason::EndTurn));
        assert_eq!(result.messages.len(), 2);
        assert_eq!(result.messages[0].text(), "again");
        assert_eq!(result.answer(), "fresh answer");
    }

    fn chunk(session: &str, text: &str) -> BackendEvent {
        BackendEvent::Session(SessionEvent::Update(Box::new(SessionNotification::new(
            AcpSessionId::new(session),
            SessionUpdate::AgentMessageChunk(ContentChunk::new(text.to_owned().into())),
        ))))
    }
}

#[cfg(test)]
mod submission_tests {
    use super::*;
    use crate::content::{Content, Image, ResourceLink};
    use crate::session::SessionId;
    use crate::submission::Submission;
    use crate::testing::{BackendEvent, Command, SessionEvent, TestClient};

    fn block(text: &str) -> Content {
        text.to_owned().into()
    }

    #[tokio::test]
    async fn a_submission_sends_input_before_attachments() {
        let agents = TestClient::start();
        let agent = agents.open_session("one").await;

        let submission = Submission {
            input: vec![block("the question")],
            attachments: vec![
                block("the file"),
                Content::Image(Image {
                    data: "iVBORw0KGgo=".into(),
                    mime_type: "image/png".into(),
                    uri: None,
                }),
                Content::ResourceLink(ResourceLink {
                    name: "doc.pdf".into(),
                    uri: "file:///doc.pdf".into(),
                    description: None,
                    mime_type: None,
                    size: None,
                    title: None,
                }),
            ],
        };
        agent
            .submit(submission.clone())
            .await
            .expect("the submission is accepted");

        let Command::Prompt { content, .. } = agents.next().await else {
            panic!("expected a prompt");
        };
        assert_eq!(
            content,
            vec![
                block("the question"),
                block("the file"),
                Content::Image(Image {
                    data: "iVBORw0KGgo=".into(),
                    mime_type: "image/png".into(),
                    uri: None,
                }),
                Content::ResourceLink(ResourceLink {
                    name: "doc.pdf".into(),
                    uri: "file:///doc.pdf".into(),
                    description: None,
                    mime_type: None,
                    size: None,
                    title: None,
                }),
            ]
        );

        let message = &agent.transcript().messages()[0];
        assert_eq!(message.text(), "the questionthe file");
        assert_eq!(message.submission.as_deref(), Some(&submission));
    }

    #[tokio::test]
    async fn a_rejected_submission_restores_only_the_input() {
        let agents = TestClient::start();
        let agent = agents.create().await;

        let submission = Submission {
            input: vec![block("my question")],
            attachments: vec![block("supporting material")],
        };
        let turn = agent
            .submit(submission.clone())
            .await
            .expect("accepted, then reported");
        assert!(matches!(agents.next().await, Command::New { .. }));

        agents
            .feed(BackendEvent::Session(SessionEvent::CreateFailed {
                message: "no provider".into(),
            }))
            .await;
        let crate::TurnOutcome::Rejected(rejection) = super::tests::turn_result(turn).await else {
            panic!("session creation failure must reject the turn");
        };
        assert_eq!(agent.status(), AgentStatus::Ready);
        assert_eq!(agent.snapshot().rejection(), Some(&rejection));
        assert_eq!(rejection.submission.input_text(), "my question");
        assert_eq!(rejection.submission, submission);
    }

    #[tokio::test]
    async fn the_full_submission_waits_for_the_first_session() {
        let agents = TestClient::start();
        let agent = agents.create().await;

        let submission = Submission {
            input: vec![block("question")],
            attachments: vec![block("file")],
        };
        agent.submit(submission.clone()).await.expect("accepted");
        let Command::New { .. } = agents.next().await else {
            panic!("expected a create");
        };

        agents
            .feed(BackendEvent::Session(SessionEvent::Created {
                id: SessionId::new("one"),
                options: Vec::new(),
            }))
            .await;

        let Command::Prompt { content, .. } = agents.next().await else {
            panic!("expected a prompt");
        };
        assert_eq!(content, vec![block("question"), block("file")]);
        let message = &agent.transcript().messages()[0];
        assert_eq!(message.submission.as_deref(), Some(&submission));
    }

    #[tokio::test]
    async fn replayed_history_has_no_submission_origin() {
        let agents = TestClient::start();
        let agent = agents.request_session("one").await;
        assert!(matches!(agents.next().await, Command::Load { .. }));
        agents
            .feed(BackendEvent::Session(SessionEvent::Update(Box::new(
                agent_client_protocol::schema::v1::SessionNotification::new(
                    agent_client_protocol::schema::v1::SessionId::new("one"),
                    agent_client_protocol::schema::v1::SessionUpdate::UserMessageChunk(
                        agent_client_protocol::schema::v1::ContentChunk::new(
                            "replayed".to_owned().into(),
                        ),
                    ),
                ),
            ))))
            .await;
        agents
            .feed(BackendEvent::Session(SessionEvent::Loaded {
                id: SessionId::new("one"),
                options: Vec::new(),
            }))
            .await;
        agents.wait_status(&agent, AgentStatus::Idle).await;

        let messages = agent.transcript().messages();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].text(), "replayed");
        assert!(
            messages[0].submission.is_none(),
            "history has no origin split"
        );
    }
}

#[cfg(test)]
mod multimodal_submission_tests {
    use crate::content::{Content, Image};
    use crate::submission::Submission;
    use crate::testing::{Command, TestClient};

    #[tokio::test]
    async fn an_image_input_survives_assembly() {
        let agents = TestClient::start();
        let agent = agents.open_session("one").await;
        let image = Content::Image(Image {
            data: "iVBORw0KGgo=".into(),
            mime_type: "image/png".into(),
            uri: None,
        });
        let expected = image.clone();

        agent
            .submit(Submission {
                input: vec![Content::from("tell me"), image],
                ..Submission::default()
            })
            .await
            .expect("the submission is accepted");

        let Command::Prompt { content, .. } = agents.next().await else {
            panic!("expected a prompt");
        };
        assert_eq!(content.len(), 2);
        assert_eq!(content.last(), Some(&expected));
    }
}

#[cfg(test)]
mod available_command_tests {
    use super::AgentStatus;
    use crate::session::Command as SlashCommand;
    use crate::testing::{BackendEvent, Command, ConnectionEvent, SessionEvent, TestClient};
    use agent_client_protocol::schema::v1::{
        AvailableCommand, AvailableCommandsUpdate, SessionNotification, SessionUpdate,
    };

    async fn report(agents: &TestClient, session: &str, commands: Vec<SlashCommand>) {
        let commands = commands
            .into_iter()
            .map(|command| AvailableCommand::new(command.name, command.description))
            .collect();
        agents
            .feed(BackendEvent::Session(SessionEvent::Update(Box::new(
                SessionNotification::new(
                    session.to_owned(),
                    SessionUpdate::AvailableCommandsUpdate(AvailableCommandsUpdate::new(commands)),
                ),
            ))))
            .await;
    }

    fn command(name: &str) -> SlashCommand {
        SlashCommand {
            name: name.to_owned(),
            description: "A test command".to_owned(),
            input_hint: None,
        }
    }

    #[tokio::test]
    async fn live_commands_are_replaced_and_cleared_on_disconnect() {
        let agents = TestClient::start();
        let agent = agents.open_session("one").await;
        let other = agents.open_session("two").await;
        let mut watch = agent.watch();
        report(&agents, "one", vec![command("first")]).await;
        watch.changed().await.unwrap();
        assert_eq!(
            watch
                .borrow_and_update()
                .agent
                .available_commands()
                .as_slice(),
            [command("first")]
        );
        report(&agents, "one", vec![command("second")]).await;
        assert_eq!(
            agent.snapshot().available_commands().as_slice(),
            [command("second")]
        );
        assert!(other.snapshot().available_commands().is_empty());
        report(&agents, "one", vec![]).await;
        assert!(agent.snapshot().available_commands().is_empty());
        report(&agents, "one", vec![command("third")]).await;
        agents
            .feed(BackendEvent::Connection(ConnectionEvent::Disconnected))
            .await;
        agents.wait_status(&agent, AgentStatus::Disconnected).await;
        assert!(agent.snapshot().available_commands().is_empty());
    }

    #[tokio::test]
    async fn commands_reported_during_load_are_published_with_the_session() {
        let agents = TestClient::start();
        let agent = agents.request_session("one").await;
        assert!(matches!(agents.next().await, Command::Load { .. }));
        report(&agents, "one", vec![command("old")]).await;
        report(&agents, "one", vec![command("loaded")]).await;
        assert!(agent.snapshot().available_commands().is_empty());
        agents
            .feed(BackendEvent::Session(SessionEvent::Loaded {
                id: "one".into(),
                options: vec![],
            }))
            .await;
        agents.wait_status(&agent, AgentStatus::Idle).await;
        assert_eq!(
            agent.snapshot().available_commands().as_slice(),
            [command("loaded")]
        );
    }

    #[tokio::test]
    async fn commands_reported_before_create_response_are_kept() {
        let agents = TestClient::start();
        let agent = agents.create().await;
        agents.prompt(&agent, "hello").await;
        assert!(matches!(agents.next().await, Command::New { .. }));
        report(&agents, "one", vec![command("created")]).await;
        agents
            .feed(BackendEvent::Session(SessionEvent::Created {
                id: "one".into(),
                options: vec![],
            }))
            .await;
        assert!(matches!(agents.next().await, Command::Prompt { .. }));
        assert_eq!(
            agent.snapshot().available_commands().as_slice(),
            [command("created")]
        );
    }
}
