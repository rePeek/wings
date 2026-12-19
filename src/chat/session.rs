use crate::acp::{AcpConnection, Connection};
use crate::chat::Chat;
use crate::chat::model::ModelConfig;
use crate::chat::options::AgentOptions;
use crate::chat::runner::{DispatchItem, dispatch_items};
use crate::chat::submission::Submission;
use crate::chat::transcript::{Role, Transcript, TranscriptChange};
use agent_client_protocol::v1::schema as acp;
use agent_client_protocol::v1::{ActiveSession, SessionMessage};
use agent_client_protocol::{Agent as AgentRole, Error};
use std::fmt;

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

#[derive(Debug)]
pub(crate) enum SessionCommand {
    Prompt {
        turn: TurnId,
        content: Vec<acp::ContentBlock>,
    },
    SetConfigOption {
        config_id: acp::SessionConfigId,
        value: acp::SessionConfigOptionValue,
    },
    Cancel,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SessionKind {
    New,
    Loaded,
    Resumed,
}

pub(crate) struct SessionSetup {
    pub(crate) session: ActiveSession<'static, AgentRole>,
    pub(crate) connection: Connection,
    pub(crate) config_options: Vec<acp::SessionConfigOption>,
    pub(crate) kind: SessionKind,
    pub(crate) replay: Vec<DispatchItem>,
}

#[derive(Debug, Default)]
pub(crate) struct Transition {
    pub(crate) state_changed: bool,
    pub(crate) transcript: Vec<TranscriptChange>,
    pub(crate) reload_session: Option<acp::SessionId>,
    pub(crate) command: Option<SessionCommand>,
    pub(crate) restore_draft: Option<String>,
}

impl Transition {
    pub(crate) fn state_changed(mut self) -> Self {
        self.state_changed = true;
        self
    }

    pub(crate) fn transcript_change(mut self, change: TranscriptChange) -> Self {
        self.transcript.push(change);
        self
    }

    pub(crate) fn reload_session(mut self, session: acp::SessionId) -> Self {
        self.reload_session = Some(session);
        self
    }

    pub(crate) fn command(mut self, command: SessionCommand) -> Self {
        self.command = Some(command);
        self
    }

    pub(crate) fn merge(&mut self, other: Self) {
        self.state_changed |= other.state_changed;
        self.transcript.extend(other.transcript);
        if other.reload_session.is_some() {
            self.reload_session = other.reload_session;
        }
        if other.command.is_some() {
            self.command = other.command;
        }
        if other.restore_draft.is_some() {
            self.restore_draft = other.restore_draft;
        }
    }
}

#[derive(Clone)]
pub(crate) struct ConfigStep {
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

pub(crate) struct ActiveTurn {
    pub(crate) id: TurnId,
    pub(crate) unsent: Option<Submission>,
}

pub(crate) struct PendingConfigChoice {
    pub(crate) id: String,
    pub(crate) recovery_model: ModelConfig,
}

impl Chat {
    pub(crate) fn active_turn_id(&self) -> Option<TurnId> {
        self.active_turn.as_ref().map(|turn| turn.id)
    }

    pub(crate) fn init_state(&mut self, session_id: acp::SessionId, options: AgentOptions) {
        self.session_id = Some(session_id);
        self.working_dir = options.working_dir.unwrap_or_default();
        self.mcp_servers = options.mcp_servers;
        self.requested = options.model;
        self.model_refused = None;
        self.config_options = Vec::new();
        self.status = AgentStatus::Loading;
        self.transcript = Transcript::new();
        self.active_turn = None;
        self.pending_config = Vec::new();
        self.pending_config_choice = None;
        self.error = None;
        self.permission_queue = Default::default();
    }

    pub(crate) fn status(&self) -> AgentStatus {
        if self.switching {
            return AgentStatus::Loading;
        }
        self.status
    }

    pub(crate) fn submit_state(
        &mut self,
        submission: Submission,
    ) -> Result<Transition, AgentError> {
        if let Some(error) = &self.model_refused {
            return Err(error.clone());
        }
        let refusal = match self.status {
            AgentStatus::Loading => Some("the agent is loading a session"),
            AgentStatus::Configuring if self.active_turn.is_some() => {
                Some("a configuration change is in flight")
            }
            AgentStatus::Executing => Some("the agent is still answering"),
            AgentStatus::Cancelling => Some("the agent is still stopping"),
            _ => None,
        };
        if let Some(message) = refusal {
            return Err(AgentError::new(message));
        }
        let unsupported = self.connection.as_ref().and_then(|connection| {
            let caps = connection.capabilities();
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
            unsent: Some(submission),
        });
        if let Some(kind) = unsupported {
            let error = AgentError::new(format!(
                "the backend does not advertise support for {kind} content in prompts"
            ));
            return Ok(self.reject_unsent(error));
        }
        let transition = if self.status == AgentStatus::Disconnected {
            let session = self.session_id.clone().expect("session id");
            self.status_transition(AgentStatus::Loading)
                .reload_session(session)
        } else if self.status == AgentStatus::Configuring {
            Transition::default()
        } else {
            self.prepare_prompt_for()
        };
        Ok(transition)
    }

    pub(crate) fn activate_state(
        &mut self,
        config_options: Vec<acp::SessionConfigOption>,
        early: Vec<acp::SessionUpdate>,
    ) -> Transition {
        for update in early {
            match update {
                acp::SessionUpdate::AvailableCommandsUpdate(_) => {}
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

    pub(crate) fn begin_restore_state(
        &mut self,
        config_options: Vec<acp::SessionConfigOption>,
        transcript: Transcript,
    ) {
        self.transcript = transcript;
        self.replace_options(config_options);
        self.error = None;
        self.model_refused = None;
        self.pending_config = if self.requested_model_is_applied() {
            Vec::new()
        } else {
            model_configuration_steps(&self.requested)
        };
    }

    pub(crate) fn finish_restore_state(&mut self) -> Transition {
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
            transition = transition.command(SessionCommand::SetConfigOption {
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

    pub(crate) fn on_config_response_state(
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

    pub(crate) fn on_config_failure_state(&mut self, message: String) -> Transition {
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

    pub(crate) fn set_config_option_state(
        &mut self,
        config_id: acp::SessionConfigId,
        value: acp::SessionConfigOptionValue,
    ) -> Result<Transition, AgentError> {
        if self.status != AgentStatus::Idle {
            return Err(AgentError::new("the agent is not idle"));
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
        let transition = self
            .status_transition(AgentStatus::Configuring)
            .command(SessionCommand::SetConfigOption { config_id, value });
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

    pub(crate) fn abandon_load_state(&mut self, error: AgentError) -> Transition {
        self.error = Some(error.clone());
        self.pending_config.clear();
        let mut transition = self.status_transition(AgentStatus::Disconnected);
        transition.merge(self.reject_unsent(error));
        transition
    }

    pub(crate) fn disconnect_state(&mut self, error: Option<AgentError>) -> Transition {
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
                self.settle()
            };
            transition.merge(settlement);
        } else if let Some(error) = error {
            self.error = Some(error);
        }
        transition
    }

    pub(crate) fn cancel_state(&mut self) -> Result<Transition, AgentError> {
        if self.status != AgentStatus::Executing {
            return Err(AgentError::new("the agent is not answering"));
        }
        self.permission_queue.cancel();
        let transition = self
            .status_transition(AgentStatus::Cancelling)
            .command(SessionCommand::Cancel);
        Ok(transition)
    }

    pub(crate) fn apply_update_state(&mut self, update: acp::SessionUpdate) -> Transition {
        let update = match update {
            acp::SessionUpdate::AvailableCommandsUpdate(_) => return Transition::default(),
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

    pub(crate) fn finish_state(
        &mut self,
        turn: TurnId,
        result: Result<acp::PromptResponse, Error>,
    ) -> Transition {
        if self.active_turn.as_ref().map(|active| active.id) != Some(turn) {
            return Transition::default();
        }
        self.permission_queue.cancel();
        let mut transition = Transition::default();
        match result {
            Err(error) => {
                self.error = Some(AgentError::from_any(error));
            }
            Ok(response) if response.stop_reason == acp::StopReason::Cancelled => {
                let replied = self
                    .transcript
                    .shared()
                    .last()
                    .is_some_and(|message| message.role != Role::User);
                let change = self.transcript.push_stopped(replied);
                transition = transition.transcript_change(change);
            }
            Ok(_) => {}
        }
        transition.merge(self.status_transition(AgentStatus::Idle));
        transition.merge(self.settle());
        transition
    }

    pub(crate) fn cancel_failure_state(&mut self, error: AgentError) -> Transition {
        self.error = Some(error);
        self.status_transition(AgentStatus::Executing)
    }

    pub(crate) fn record_prompt_handoff_state(&mut self, turn: TurnId) -> Transition {
        let Some(active) = self.active_turn.as_mut().filter(|active| active.id == turn) else {
            return Transition::default();
        };
        let Some(submission) = active.unsent.take() else {
            return Transition::default();
        };
        let content = submission.assemble();
        let change = self.transcript.push_submission(submission, &content);
        Transition::default().transcript_change(change)
    }

    fn status_transition(&mut self, status: AgentStatus) -> Transition {
        if self.status == status {
            return Transition::default();
        }
        self.status = status;
        Transition::default().state_changed()
    }

    fn prepare_prompt_for(&mut self) -> Transition {
        let Some(active) = &self.active_turn else {
            return Transition::default();
        };
        let Some(submission) = &active.unsent else {
            return Transition::default();
        };
        let command = SessionCommand::Prompt {
            turn: active.id,
            content: submission.assemble(),
        };
        self.error = None;
        self.status_transition(AgentStatus::Executing)
            .command(command)
    }

    fn prepare_pending_prompt(&mut self) -> Transition {
        self.prepare_prompt_for()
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
        let draft = submission.input_text();
        self.error = Some(error);
        self.active_turn = None;
        let mut transition = Transition::default().state_changed();
        transition.restore_draft = Some(draft);
        transition
    }

    fn settle(&mut self) -> Transition {
        self.active_turn = None;
        self.permission_queue.cancel();
        Transition::default().state_changed()
    }

    fn replace_options(&mut self, options: Vec<acp::SessionConfigOption>) {
        self.config_options = options;
        if self.model_refused.is_some() && self.requested_model_is_applied() {
            self.model_refused = None;
        }
    }
}

impl AcpConnection {
    #[cfg(test)]
    pub(crate) async fn connection(&self) -> Result<Connection, AgentError> {
        self.ensure_connection().await
    }

    #[cfg(test)]
    pub(crate) async fn capabilities(
        &self,
    ) -> Result<std::sync::Arc<acp::AgentCapabilities>, AgentError> {
        let connection = self.connection().await?;
        Ok(connection.capabilities())
    }

    pub(crate) async fn create_session(
        &self,
        options: AgentOptions,
    ) -> Result<SessionSetup, AgentError> {
        let manager = self.clone();
        let runtime = self.runtime().clone();
        runtime
            .spawn(async move {
                let working_dir = manager.working_dir().to_path_buf();
                let options = options.resolved(&working_dir);
                let connection = manager.ensure_connection().await?;
                let request =
                    acp::NewSessionRequest::new(options.working_dir.unwrap_or(working_dir))
                        .mcp_servers(options.mcp_servers);
                let setup = connection
                    .to()
                    .build_session_from(request)
                    .block_task()
                    .start_session()
                    .await
                    .map_err(AgentError::from_any)?;
                Ok(SessionSetup {
                    session: setup.session,
                    connection,
                    config_options: setup.response.config_options.unwrap_or_default(),
                    kind: SessionKind::New,
                    replay: Vec::new(),
                })
            })
            .await
            .map_err(AgentError::from_any)?
    }

    pub(crate) async fn open_session(
        &self,
        session: acp::SessionId,
    ) -> Result<SessionSetup, AgentError> {
        let manager = self.clone();
        let runtime = self.runtime().clone();
        runtime
            .spawn(async move {
                let connection = manager.ensure_connection().await?;
                if !connection.supports_load() {
                    return Err(AgentError::new(
                        "the backend does not advertise session loading",
                    ));
                }
                let setup = connection
                    .to()
                    .load_session(session, manager.working_dir())
                    .block_task()
                    .start_session()
                    .await
                    .map_err(AgentError::from_any)?;
                let mut active = setup.session;
                let replay = collect_replay(&mut active)
                    .await
                    .map_err(AgentError::from_any)?;
                Ok(SessionSetup {
                    session: active,
                    connection,
                    config_options: setup.response.config_options.unwrap_or_default(),
                    kind: SessionKind::Loaded,
                    replay,
                })
            })
            .await
            .map_err(AgentError::from_any)?
    }

    pub(crate) async fn reload_session(
        &self,
        session: acp::SessionId,
        working_dir: std::path::PathBuf,
        mcp_servers: Vec<acp::McpServer>,
    ) -> Result<SessionSetup, AgentError> {
        let manager = self.clone();
        let runtime = self.runtime().clone();
        runtime
            .spawn(async move {
                let connection = manager.ensure_connection().await?;
                let resume = connection.supports_resume();
                if !resume && !connection.supports_load() {
                    return Err(AgentError::new(
                        "the backend does not advertise session loading",
                    ));
                }
                let (mut active, config_options) = if resume {
                    let setup = connection
                        .to()
                        .resume_session_from(
                            acp::ResumeSessionRequest::new(session, working_dir)
                                .mcp_servers(mcp_servers),
                        )
                        .block_task()
                        .start_session()
                        .await
                        .map_err(AgentError::from_any)?;
                    (
                        setup.session,
                        setup.response.config_options.unwrap_or_default(),
                    )
                } else {
                    let setup = connection
                        .to()
                        .load_session_from(
                            acp::LoadSessionRequest::new(session, working_dir)
                                .mcp_servers(mcp_servers),
                        )
                        .block_task()
                        .start_session()
                        .await
                        .map_err(AgentError::from_any)?;
                    (
                        setup.session,
                        setup.response.config_options.unwrap_or_default(),
                    )
                };
                let replay = if resume {
                    Vec::new()
                } else {
                    collect_replay(&mut active)
                        .await
                        .map_err(AgentError::from_any)?
                };
                Ok(SessionSetup {
                    session: active,
                    connection,
                    config_options,
                    kind: if resume {
                        SessionKind::Resumed
                    } else {
                        SessionKind::Loaded
                    },
                    replay,
                })
            })
            .await
            .map_err(AgentError::from_any)?
    }

    pub(crate) async fn list_sessions(
        &self,
        request: acp::ListSessionsRequest,
    ) -> Result<acp::ListSessionsResponse, AgentError> {
        if request.cwd.as_ref().is_some_and(|cwd| !cwd.is_absolute()) {
            return Err(AgentError::new(
                "the session listing directory must be absolute",
            ));
        }
        let manager = self.clone();
        let runtime = self.runtime().clone();
        runtime
            .spawn(async move {
                let connection = manager.ensure_connection().await?;
                if !connection.supports_list() {
                    return Err(AgentError::new(
                        "the backend does not advertise session listing",
                    ));
                }
                connection
                    .to()
                    .send_request(request)
                    .block_task()
                    .await
                    .map_err(AgentError::from_any)
            })
            .await
            .map_err(AgentError::from_any)?
    }
}

async fn collect_replay(
    session: &mut ActiveSession<'static, AgentRole>,
) -> Result<Vec<DispatchItem>, Error> {
    let mut items = Vec::new();
    loop {
        let next = tokio::select! {
            biased;
            message = session.read_update() => Some(message),
            _ = tokio::task::yield_now() => None,
        };
        let Some(message) = next else {
            return Ok(items);
        };
        if let SessionMessage::Message(dispatch) = message? {
            items.extend(dispatch_items(dispatch).await?);
        }
    }
}
