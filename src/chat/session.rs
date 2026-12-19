use crate::acp::{Acp, Connection};
use crate::chat::Chat;
use crate::chat::messages::{Role, Transcript, TranscriptChange};
use crate::model::{
    ModelConfig, commit_config_choice, configuration_steps, model_before_config_choice,
    reported_option, requested_model_is_applied,
};
use crate::permission::PendingPermission;
use agent_client_protocol::v1::schema as acp;
use agent_client_protocol::v1::{ActiveSession, SessionMessage};
use agent_client_protocol::{Agent as AgentRole, Error};
use async_channel::Receiver;
use futures::FutureExt;
use gpui_kit::{AsyncApp, WeakEntity};
use std::fmt;
use std::future::Future;
use std::task::{Context, Poll, Waker};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TurnId(u64);

impl TurnId {
    pub(crate) fn next() -> Self {
        static TURNS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        Self(TURNS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ChatStatus {
    Loading,
    #[default]
    Idle,
    Configuring,
    Executing,
    Cancelling,
    Disconnected,
}

impl ChatStatus {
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
    Cancel {
        turn: TurnId,
    },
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
    pub(crate) transcript: Vec<TranscriptChange>,
    pub(crate) reload_session: Option<acp::SessionId>,
    pub(crate) command: Option<SessionCommand>,
    pub(crate) restore_draft: Option<String>,
}

impl Transition {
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

pub(crate) struct ActiveTurn {
    pub(crate) id: TurnId,
    pub(crate) unsent: Option<Vec<acp::ContentBlock>>,
}

pub(crate) struct PendingConfigChoice {
    pub(crate) id: String,
    pub(crate) recovery_model: ModelConfig,
}

impl Chat {
    pub(crate) fn active_turn_id(&self) -> Option<TurnId> {
        self.active_turn.as_ref().map(|turn| turn.id)
    }

    pub(crate) fn init_state(
        &mut self,
        session_id: acp::SessionId,
        requested: ModelConfig,
        working_dir: std::path::PathBuf,
        mcp_servers: Vec<acp::McpServer>,
    ) {
        self.session_id = Some(session_id);
        self.working_dir = working_dir;
        self.mcp_servers = mcp_servers;
        self.requested = requested;
        self.model_refused = None;
        self.config_options = Vec::new();
        self.status = ChatStatus::Loading;
        self.transcript = Transcript::new();
        self.active_turn = None;
        self.pending_config = Vec::new();
        self.pending_config_choice = None;
        self.error = None;
        self.permission_queue = Default::default();
        self.history_incomplete = false;
        self.restoring = false;
    }

    pub(crate) fn status(&self) -> ChatStatus {
        if self.switching {
            return ChatStatus::Loading;
        }
        self.status
    }

    pub(crate) fn submit_state(
        &mut self,
        content: Vec<acp::ContentBlock>,
    ) -> Result<Transition, AgentError> {
        if let Some(error) = &self.model_refused {
            return Err(error.clone());
        }
        let refusal = match self.status {
            ChatStatus::Loading => Some("the agent is loading a session"),
            ChatStatus::Configuring if self.active_turn.is_some() => {
                Some("a configuration change is in flight")
            }
            ChatStatus::Executing => Some("the agent is still answering"),
            ChatStatus::Cancelling => Some("the agent is still stopping"),
            _ => None,
        };
        if let Some(message) = refusal {
            return Err(AgentError::new(message));
        }
        let unsupported = self.connection.as_ref().and_then(|connection| {
            let caps = connection.capabilities();
            let caps = &caps.prompt_capabilities;
            content.iter().find_map(|block| match block {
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
            unsent: Some(content),
        });
        if let Some(kind) = unsupported {
            let error = AgentError::new(format!(
                "the backend does not advertise support for {kind} content in prompts"
            ));
            return Ok(self.reject_unsent(error));
        }
        let transition = if self.status == ChatStatus::Disconnected {
            let session = self.session_id.clone().expect("session id");
            self.status_transition(ChatStatus::Loading)
                .reload_session(session)
        } else if self.status == ChatStatus::Configuring {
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
        self.pending_config = configuration_steps(&self.requested);
        let mut transition = self.status_transition(ChatStatus::Idle);
        transition.merge(self.advance_model_configuration());
        transition
    }

    pub(crate) fn begin_restore_state(
        &mut self,
        config_options: Vec<acp::SessionConfigOption>,
        transcript: Transcript,
    ) {
        self.restoring = true;
        self.transcript = transcript;
        self.replace_options(config_options);
        self.error = None;
        self.model_refused = None;
        self.pending_config = if requested_model_is_applied(&self.requested, &self.config_options) {
            Vec::new()
        } else {
            configuration_steps(&self.requested)
        };
    }

    pub(crate) fn finish_restore_state(&mut self) -> Transition {
        self.restoring = false;
        let mut transition = Transition::default().transcript_change(TranscriptChange::Reset);
        transition.merge(self.status_transition(ChatStatus::Idle));
        transition.merge(self.advance_model_configuration());
        transition
    }

    fn advance_model_configuration(&mut self) -> Transition {
        let mut transition = Transition::default();
        loop {
            let Some(step) = self.pending_config.first().cloned() else {
                if requested_model_is_applied(&self.requested, &self.config_options) {
                    self.model_refused = None;
                }
                transition.merge(self.prepare_pending_prompt());
                return transition;
            };
            let current = reported_option(&self.config_options, step.id);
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
            transition.merge(self.status_transition(ChatStatus::Configuring));
            transition = transition.command(SessionCommand::SetConfigOption {
                config_id: acp::SessionConfigId::new(step.id),
                value: acp::SessionConfigOptionValue::value_id(step.value),
            });
            return transition;
        }
    }

    pub(crate) fn on_config_response_state(
        &mut self,
        options: Vec<acp::SessionConfigOption>,
    ) -> Transition {
        let step = self.pending_config.first().cloned();
        self.replace_options(options);
        let mut transition = self.status_transition(ChatStatus::Idle);
        if let Some(choice) = self.pending_config_choice.take()
            && let Err(message) =
                commit_config_choice(&mut self.requested, &self.config_options, &choice.id)
        {
            self.error = Some(AgentError::new(message));
        }
        let Some(step) = step else {
            transition.merge(self.advance_model_configuration());
            return transition;
        };
        self.pending_config.remove(0);
        if reported_option(&self.config_options, step.id).as_deref() != Some(step.value.as_str()) {
            let reported = reported_option(&self.config_options, step.id)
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
        let mut transition = self.status_transition(ChatStatus::Idle);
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
        if self.status != ChatStatus::Idle {
            return Err(AgentError::new("the agent is not idle"));
        }
        let id = config_id.to_string();
        let Some(option) = self
            .config_options
            .iter()
            .find(|option| option.id == config_id)
        else {
            return Err(AgentError::new("the agent does not offer this option"));
        };
        let valid = matches!(
            (&option.kind, &value),
            (
                acp::SessionConfigKind::Boolean(_),
                acp::SessionConfigOptionValue::Boolean { .. }
            ) | (
                acp::SessionConfigKind::Select(_),
                acp::SessionConfigOptionValue::ValueId { .. }
            )
        );
        if !valid {
            return Err(AgentError::new(
                "the configuration value does not match the option type",
            ));
        }
        if matches!(id.as_str(), "provider" | "model" | "thinking_effort") {
            self.pending_config_choice = Some(PendingConfigChoice {
                id: id.clone(),
                recovery_model: model_before_config_choice(&self.requested, &self.config_options),
            });
        }
        self.error = None;
        let transition = self
            .status_transition(ChatStatus::Configuring)
            .command(SessionCommand::SetConfigOption { config_id, value });
        Ok(transition)
    }

    pub(crate) fn abandon_load_state(&mut self, error: AgentError) -> Transition {
        self.error = Some(error.clone());
        self.pending_config.clear();
        let mut transition = self.status_transition(ChatStatus::Disconnected);
        transition.merge(self.reject_unsent(error));
        transition
    }

    pub(crate) fn disconnect_state(&mut self, error: Option<AgentError>) -> Transition {
        let answer_in_flight = matches!(self.status, ChatStatus::Cancelling)
            || (self.status == ChatStatus::Executing
                && self
                    .active_turn
                    .as_ref()
                    .is_some_and(|turn| turn.unsent.is_none()));
        if answer_in_flight {
            self.history_incomplete = true;
        }
        if let Some(choice) = self.pending_config_choice.take() {
            self.requested = choice.recovery_model;
        }
        self.pending_config.clear();
        self.model_refused = None;
        let mut transition = self.status_transition(ChatStatus::Disconnected);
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
        if self.status != ChatStatus::Executing {
            return Err(AgentError::new("the agent is not answering"));
        }
        let Some(turn) = self.active_turn_id() else {
            return Err(AgentError::new("the agent is not answering"));
        };
        self.permission_queue.cancel();
        let transition = self
            .status_transition(ChatStatus::Cancelling)
            .command(SessionCommand::Cancel { turn });
        Ok(transition)
    }

    pub(crate) fn apply_update_state(&mut self, update: acp::SessionUpdate) -> Transition {
        let update = match update {
            acp::SessionUpdate::AvailableCommandsUpdate(_) => return Transition::default(),
            acp::SessionUpdate::ConfigOptionUpdate(update) => {
                self.replace_options(update.config_options);
                return Transition::default();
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
                self.history_incomplete = true;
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
        transition.merge(self.status_transition(ChatStatus::Idle));
        transition.merge(self.settle());
        transition
    }

    pub(crate) fn cancel_failure_state(&mut self, error: AgentError, turn: TurnId) -> Transition {
        if self.active_turn_id() != Some(turn) || self.status != ChatStatus::Cancelling {
            return Transition::default();
        }
        self.error = Some(error);
        self.status_transition(ChatStatus::Executing)
    }

    pub(crate) fn record_prompt_handoff_state(&mut self, turn: TurnId) -> Transition {
        let Some(active) = self.active_turn.as_mut().filter(|active| active.id == turn) else {
            return Transition::default();
        };
        let Some(content) = active.unsent.take() else {
            return Transition::default();
        };
        let change = self.transcript.push_user(&content);
        Transition::default().transcript_change(change)
    }

    fn status_transition(&mut self, status: ChatStatus) -> Transition {
        if self.status == status {
            return Transition::default();
        }
        self.status = status;
        Transition::default()
    }

    fn prepare_prompt_for(&mut self) -> Transition {
        let Some(active) = &self.active_turn else {
            return Transition::default();
        };
        let Some(content) = &active.unsent else {
            return Transition::default();
        };
        let command = SessionCommand::Prompt {
            turn: active.id,
            content: content.clone(),
        };
        self.error = None;
        self.status_transition(ChatStatus::Executing)
            .command(command)
    }

    fn prepare_pending_prompt(&mut self) -> Transition {
        self.prepare_prompt_for()
    }

    fn refuse_model(&mut self, error: AgentError) -> Transition {
        self.pending_config.clear();
        self.model_refused = Some(error.clone());
        self.error = Some(error.clone());
        let mut transition = self.status_transition(ChatStatus::Idle);
        transition.merge(self.reject_unsent(error));
        transition
    }

    fn reject_unsent(&mut self, error: AgentError) -> Transition {
        let Some(content) = self
            .active_turn
            .as_mut()
            .and_then(|turn| turn.unsent.take())
        else {
            return Transition::default();
        };
        let draft = content_text(&content);
        self.error = Some(error);
        self.active_turn = None;
        Transition {
            restore_draft: Some(draft),
            ..Transition::default()
        }
    }

    fn settle(&mut self) -> Transition {
        self.active_turn = None;
        self.permission_queue.cancel();
        Transition::default()
    }

    fn replace_options(&mut self, options: Vec<acp::SessionConfigOption>) {
        self.config_options = options;
        if self.model_refused.is_some()
            && requested_model_is_applied(&self.requested, &self.config_options)
        {
            self.model_refused = None;
        }
    }
}

impl Chat {
    pub(crate) async fn create_setup(
        acp: &Acp,
        working_dir: std::path::PathBuf,
        mcp_servers: Vec<acp::McpServer>,
    ) -> Result<SessionSetup, AgentError> {
        let connection = acp.connection().await.map_err(AgentError::new)?;
        let request = acp::NewSessionRequest::new(working_dir).mcp_servers(mcp_servers);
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
    }

    #[cfg(test)]
    pub(crate) async fn open_setup(
        acp: &Acp,
        session: acp::SessionId,
        working_dir: std::path::PathBuf,
    ) -> Result<SessionSetup, AgentError> {
        let connection = acp.connection().await.map_err(AgentError::new)?;
        if !connection.supports_load() {
            return Err(AgentError::new(
                "the backend does not advertise session loading",
            ));
        }
        let setup = connection
            .to()
            .load_session_from(acp::LoadSessionRequest::new(session, working_dir))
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
    }

    pub(crate) async fn reload_setup(
        acp: &Acp,
        session: acp::SessionId,
        working_dir: std::path::PathBuf,
        mcp_servers: Vec<acp::McpServer>,
        history_incomplete: bool,
    ) -> Result<SessionSetup, AgentError> {
        let connection = acp.connection().await.map_err(AgentError::new)?;
        let can_load = connection.supports_load();
        let can_resume = connection.supports_resume();
        if !can_load && !can_resume {
            return Err(AgentError::new(
                "the backend does not advertise session loading",
            ));
        }
        let resume = can_resume && (!history_incomplete || !can_load);
        let (mut active, config_options) = if resume {
            let setup = connection
                .to()
                .resume_session_from(
                    acp::ResumeSessionRequest::new(session, working_dir).mcp_servers(mcp_servers),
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
                    acp::LoadSessionRequest::new(session, working_dir).mcp_servers(mcp_servers),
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
    }
}

async fn collect_replay(
    session: &mut ActiveSession<'static, AgentRole>,
) -> Result<Vec<DispatchItem>, Error> {
    let mut items = Vec::new();
    while let Some(message) = try_read_update(session) {
        if let SessionMessage::Message(dispatch) = message?
            && let Some(item) = dispatch_item(dispatch).await?
        {
            items.push(item);
        }
    }
    Ok(items)
}

fn content_text(content: &[acp::ContentBlock]) -> String {
    content
        .iter()
        .filter_map(|block| match block {
            acp::ContentBlock::Text(text) => Some(text.text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub(crate) enum DispatchItem {
    Update(acp::SessionUpdate),
    Permission(PendingPermission),
}

pub(crate) struct SessionTask {
    pub(crate) session: ActiveSession<'static, AgentRole>,
}

impl SessionTask {
    pub(crate) fn new(session: ActiveSession<'static, AgentRole>) -> Self {
        Self { session }
    }

    pub(crate) fn session_id(&self) -> &acp::SessionId {
        self.session.session_id()
    }
}

type ConfigResult = Result<Vec<acp::SessionConfigOption>, Error>;
type ConfigAck = async_channel::Sender<()>;

enum Selected {
    Message(Box<Result<SessionMessage, Error>>),
    Config((ConfigResult, ConfigAck)),
    Command(Option<SessionCommand>),
    Terminated,
}

impl SessionTask {
    pub(crate) async fn run(
        self,
        connection: Connection,
        commands_rx: Receiver<SessionCommand>,
        chat: WeakEntity<Chat>,
        generation: u64,
        cx: &mut AsyncApp,
    ) {
        let mut task = self;
        let (config_tx, config_rx) = async_channel::unbounded::<(ConfigResult, ConfigAck)>();
        let session_id = task.session_id().clone();
        loop {
            let selected = {
                let read = task.session.read_update().fuse();
                futures::pin_mut!(read);
                let config = config_rx.recv().fuse();
                futures::pin_mut!(config);
                let command = commands_rx.recv().fuse();
                futures::pin_mut!(command);
                let terminated = connection.terminated().fuse();
                futures::pin_mut!(terminated);
                futures::select_biased! {
                    message = read => Selected::Message(Box::new(message)),
                    received = config => Selected::Config(received.expect("config channel")),
                    command = command => Selected::Command(command.ok()),
                    _ = terminated => Selected::Terminated,
                }
            };
            match selected {
                Selected::Message(message) => {
                    if !handle_session_message(*message, &chat, generation, cx).await {
                        return;
                    }
                }
                Selected::Config((result, ack)) => {
                    // The SDK holds the dispatch loop while this response is
                    // handled, so drain updates routed before it before
                    // releasing the event and acknowledging the response.
                    loop {
                        let Some(message) = try_read_update(&mut task.session) else {
                            break;
                        };
                        if !handle_session_message(message, &chat, generation, cx).await {
                            return;
                        }
                    }
                    if !update_chat(&chat, generation, cx, |chat, cx| match result {
                        Ok(options) => {
                            let transition = chat.on_config_response_state(options);
                            chat.apply_transition(transition, cx);
                        }
                        Err(error) => {
                            let transition = chat.on_config_failure_state(error.to_string());
                            chat.apply_transition(transition, cx);
                        }
                    }) {
                        return;
                    }
                    let _ = ack.send(()).await;
                }
                Selected::Terminated => {
                    update_chat(&chat, generation, cx, |chat, cx| chat.on_disconnected(cx));
                    return;
                }
                Selected::Command(Some(SessionCommand::Prompt { turn, content })) => {
                    match task.session.send_prompt_blocks(content) {
                        Ok(()) => {
                            if !update_chat(&chat, generation, cx, |chat, cx| {
                                let transition = chat.record_prompt_handoff_state(turn);
                                chat.apply_transition(transition, cx);
                            }) {
                                return;
                            }
                        }
                        Err(error) => {
                            let error = AgentError::from_any(error);
                            if !update_chat(&chat, generation, cx, |chat, cx| {
                                if chat.active_turn_id() != Some(turn) {
                                    return;
                                }
                                let transition = chat.disconnect_state(Some(error));
                                chat.apply_transition(transition, cx);
                            }) {
                                return;
                            }
                        }
                    }
                }
                Selected::Command(Some(SessionCommand::SetConfigOption { config_id, value })) => {
                    let request = acp::SetSessionConfigOptionRequest::new(
                        session_id.clone(),
                        config_id,
                        value,
                    );
                    let connection = task.session.connection().clone();
                    let sender = config_tx.clone();
                    if let Err(error) = connection.prepare_request(request).on_receiving_result(
                        async move |result| {
                            let result = result.map(|response| response.config_options);
                            let (ack_tx, ack_rx) = async_channel::bounded(1);
                            if sender.send((result, ack_tx)).await.is_ok() {
                                let _ = ack_rx.recv().await;
                            }
                            Ok(())
                        },
                    ) && !update_chat(&chat, generation, cx, |chat, cx| {
                        let transition = chat.on_config_failure_state(error.to_string());
                        chat.apply_transition(transition, cx);
                    }) {
                        return;
                    }
                }
                Selected::Command(Some(SessionCommand::Cancel { turn })) => {
                    if let Err(error) = task
                        .session
                        .connection()
                        .send_notification(acp::CancelNotification::new(session_id.clone()))
                    {
                        let error = AgentError::from_any(error);
                        if !update_chat(&chat, generation, cx, |chat, cx| {
                            let transition = chat.cancel_failure_state(error, turn);
                            chat.apply_transition(transition, cx);
                        }) {
                            return;
                        }
                    }
                }
                Selected::Command(None) => return,
            }
        }
    }
}

fn update_chat(
    chat: &WeakEntity<Chat>,
    generation: u64,
    cx: &mut AsyncApp,
    update: impl FnOnce(&mut Chat, &mut gpui_kit::Context<Chat>),
) -> bool {
    let Some(chat) = chat.upgrade() else {
        return false;
    };
    let mut matched = false;
    chat.update(cx, |chat, cx| {
        if chat.runner_generation == generation {
            matched = true;
            update(chat, cx);
        }
    });
    matched
}

async fn handle_session_message(
    message: Result<SessionMessage, Error>,
    chat: &WeakEntity<Chat>,
    generation: u64,
    cx: &mut AsyncApp,
) -> bool {
    match message {
        Ok(SessionMessage::Message(dispatch)) => match dispatch_item(dispatch).await {
            Ok(Some(item)) => update_chat(chat, generation, cx, |chat, cx| {
                chat.apply_replay_item(item, cx);
            }),
            Ok(None) => true,
            Err(_) => {
                update_chat(chat, generation, cx, |chat, cx| chat.on_disconnected(cx));
                false
            }
        },
        Ok(SessionMessage::PromptResponse(result)) => {
            update_chat(chat, generation, cx, |chat, cx| {
                if let Some(turn) = chat.active_turn_id() {
                    let transition = chat.finish_state(turn, result);
                    chat.apply_transition(transition, cx);
                }
            })
        }
        Ok(_) => true,
        Err(_) => {
            update_chat(chat, generation, cx, |chat, cx| chat.on_disconnected(cx));
            false
        }
    }
}

pub(crate) fn try_read_update(
    session: &mut ActiveSession<'static, AgentRole>,
) -> Option<Result<SessionMessage, Error>> {
    let mut read = std::pin::pin!(session.read_update());
    let mut cx = Context::from_waker(Waker::noop());
    match read.as_mut().poll(&mut cx) {
        Poll::Ready(result) => Some(result),
        Poll::Pending => None,
    }
}

pub(crate) async fn dispatch_item(
    dispatch: agent_client_protocol::v1::Dispatch,
) -> Result<Option<DispatchItem>, Error> {
    use agent_client_protocol::util::MatchDispatch;
    let mut item = None;
    MatchDispatch::new(dispatch.into_raw())
        .if_notification(async |notification: acp::SessionNotification| {
            item = Some(DispatchItem::Update(notification.update));
            Ok::<_, Error>(())
        })
        .await
        .if_request(
            async |request: acp::RequestPermissionRequest,
                   responder: agent_client_protocol::Responder<acp::RequestPermissionResponse>| {
                item = Some(DispatchItem::Permission(PendingPermission::new(
                    request, responder,
                )));
                Ok::<_, Error>(())
            },
        )
        .await
        .otherwise_ignore()?;
    Ok(item)
}
