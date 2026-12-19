use crate::chat::Chat;
use crate::chat::model::ModelConfig;
use crate::chat::options::AgentOptions;
use crate::chat::submission::Submission;
use crate::chat::transcript::{Role, Transcript, TranscriptChange};
use agent_client_protocol::Error;
use agent_client_protocol::v1::schema as acp;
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
    pub(crate) state_changed: bool,
    pub(crate) transcript: Vec<TranscriptChange>,
    pub(crate) request: Option<Request>,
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

    pub(crate) fn request(mut self, request: Request) -> Self {
        self.request = Some(request);
        self
    }

    pub(crate) fn merge(&mut self, other: Self) {
        self.state_changed |= other.state_changed;
        self.transcript.extend(other.transcript);
        if other.request.is_some() {
            self.request = other.request;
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
    pub(crate) start: Option<usize>,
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
        self.session_model = ModelConfig::default();
        self.model_refused = None;
        self.config_options = Vec::new();
        self.capabilities = None;
        self.permission = None;
        self.status = AgentStatus::Loading;
        self.transcript = Transcript::new();
        self.active_turn = None;
        self.pending_config = Vec::new();
        self.pending_config_choice = None;
        self.error = None;
        self.rejection = None;
        self.permission_queue = Default::default();
    }

    pub(crate) fn set_capabilities(
        &mut self,
        capabilities: Option<std::sync::Arc<acp::AgentCapabilities>>,
    ) {
        self.capabilities = capabilities;
    }

    pub(crate) fn set_permission(
        &mut self,
        permission: Option<crate::chat::permission::PermissionView>,
    ) {
        self.permission = permission;
    }

    pub(crate) fn status(&self) -> AgentStatus {
        if self.loading || self.creating {
            return AgentStatus::Loading;
        }
        self.status
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.status == AgentStatus::Closed
    }

    pub(crate) fn submit_state(
        &mut self,
        submission: Submission,
    ) -> Result<Transition, AgentError> {
        if let Some(error) = &self.model_refused {
            return Err(error.clone());
        }
        if self.status == AgentStatus::Closed {
            return Err(AgentError::new("the agent is closed"));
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
            return Err(AgentError::new(message));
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
            let session = self.session_id.clone().expect("session id");
            self.status_transition(AgentStatus::Loading)
                .request(Request::LoadSession { session })
        } else if self.status == AgentStatus::Configuring {
            Transition::default()
        } else {
            self.prepare_prompt_for(self.session_id.clone().expect("session id"))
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
            let session = self.session_id.clone().expect("session id");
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

    pub(crate) fn on_config_response_state(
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

    pub(crate) fn on_config_failure_state(&mut self, message: String) -> Transition {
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
        let session = self.session_id.clone().expect("session id");
        let transition =
            self.status_transition(AgentStatus::Configuring)
                .request(Request::SetConfigOption {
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

    pub(crate) fn abandon_load_state(&mut self, error: AgentError) -> Transition {
        self.error = Some(error.clone());
        self.pending_config.clear();
        let mut transition = self.status_transition(AgentStatus::Disconnected);
        transition.merge(self.reject_unsent(error));
        transition
    }

    pub(crate) fn disconnect_state(&mut self, error: Option<AgentError>) -> Transition {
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
        let session = self.session_id.clone().expect("session id");
        let transition = self
            .status_transition(AgentStatus::Cancelling)
            .request(Request::Cancel { session });
        Ok(transition)
    }

    pub(crate) fn apply_update_state(&mut self, update: acp::SessionUpdate) -> Transition {
        if self.is_closed() {
            return Transition::default();
        }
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
        if self.is_closed() || self.active_turn.as_ref().map(|active| active.id) != Some(turn) {
            return Transition::default();
        }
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

    pub(crate) fn on_dispatch_failure_state(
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
                self.disconnect_state(Some(error))
            }
            _ => self.disconnect_state(Some(error)),
        }
    }

    pub(crate) fn record_prompt_handoff_state(&mut self, request: &Request) -> Transition {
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
        let session = self.session_id.clone().expect("session id");
        self.prepare_prompt_for(session)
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
        self.error = Some(error.clone());
        self.rejection = Some(SubmissionRejection { submission, error });
        self.active_turn = None;
        let mut transition = Transition::default().state_changed();
        transition.restore_draft = Some(draft);
        transition
    }

    fn settle(&mut self) -> Transition {
        self.active_turn = None;
        Transition::default().state_changed()
    }

    fn replace_options(&mut self, options: Vec<acp::SessionConfigOption>) {
        self.config_options = options;
        self.sync_model();
    }

    fn sync_model(&mut self) {
        if let Some(provider) = self.reported_option_value("provider") {
            self.session_model.provider_id = provider;
        }
        if let Some(model) = self.reported_option_value("model") {
            self.session_model.model_id = model;
        }
        self.session_model.thinking_effort = self.reported_option_value("thinking_effort");
        if self.model_refused.is_some() && self.requested_model_is_applied() {
            self.model_refused = None;
        }
    }
}
