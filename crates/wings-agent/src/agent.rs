//! One agent: its transcript, its turn state, and the model it runs on.
//!
//! [`Agent`] is a cloneable handle that talks to the agent runtime over channels.
//! The runtime owns [`AgentState`], which is never shared: every transition
//! happens on the runtime task and is published as an [`AgentSnapshot`] plus, for
//! the things a subscriber acts on, an [`AgentEvent`].
//!
//! An agent can exist before Goose has a session for it, so the session id is
//! optional and `Ready` means "this object exists, no session yet". Goose owns
//! persistence; creating and loading a session belong to the client.

use crate::acp::TurnId;
use crate::client::ClientCommand;
use crate::conversation::{Conversation, ConversationChange, Message, Role};
use crate::model::ModelConfig;
use crate::prompt::Prompt;
use agent_client_protocol::Error;
use agent_client_protocol::schema::v1::{
    ContentBlock, PromptResponse, SessionConfigKind, SessionConfigOption, SessionConfigOptionValue,
    SessionConfigSelectOptions, SessionUpdate, StopReason,
};
use std::fmt;
use std::sync::Arc;
use tokio::sync::{broadcast, watch};

/// Wings' own identity for an agent object. It is created with the object, not
/// by Goose, so an agent can exist before any session does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct AgentId(u64);

impl AgentId {
    pub(crate) fn new(value: u64) -> Self {
        Self(value)
    }
}

/// What an agent is doing. Only the agent runtime advances it; a caller reads it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AgentStatus {
    /// The object exists, but Goose has no session for it yet.
    #[default]
    Ready,
    Creating,
    Loading,
    Idle,
    /// A configuration change is on its way; prompts wait for the answer.
    Configuring,
    Prompting,
    /// Cancel was sent; the agent has not confirmed the turn ended yet.
    Cancelling,
    Disconnected,
}

impl AgentStatus {
    pub fn is_busy(self) -> bool {
        matches!(self, Self::Prompting | Self::Cancelling)
    }

    pub fn is_cancelling(self) -> bool {
        self == Self::Cancelling
    }

    /// A prompt is accepted only when no operation is already running.
    pub fn is_ready(self) -> bool {
        matches!(self, Self::Ready | Self::Idle | Self::Disconnected)
    }
}

/// Why an agent did not do what it was asked to do.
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

/// What a caller is told about its agent.
///
/// `PromptRejected` matters most: the prompt never reached the agent, so the
/// caller still owns it and may put it back in the composer.
#[derive(Clone, Debug, PartialEq)]
pub enum AgentEvent {
    ConversationChanged(ConversationChange),
    StatusChanged(AgentStatus),
    PromptRejected { prompt: Prompt, error: AgentError },
    TurnFinished,
}

/// What an agent looks like right now. Cheap to read and to hand to a view.
#[derive(Clone, Debug)]
pub struct AgentSnapshot {
    pub model: ModelConfig,
    pub status: AgentStatus,
    pub session_id: Option<String>,
    pub conversation: Conversation,
    pub config_options: Arc<Vec<ConfigOptionView>>,
    pub error: Option<AgentError>,
}

impl Default for AgentSnapshot {
    fn default() -> Self {
        Self {
            model: ModelConfig::default(),
            status: AgentStatus::Ready,
            session_id: None,
            conversation: Conversation::new(),
            config_options: Arc::default(),
            error: None,
        }
    }
}

impl AgentSnapshot {
    pub fn status(&self) -> AgentStatus {
        self.status
    }

    pub fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }

    pub fn messages(&self) -> Arc<Vec<Message>> {
        self.conversation.shared()
    }

    /// One message by position, so a screen can update only what changed.
    pub fn message(&self, index: usize) -> Option<&Message> {
        self.conversation.message(index)
    }

    pub fn config_options(&self) -> Arc<Vec<ConfigOptionView>> {
        self.config_options.clone()
    }

    pub fn is_configuring(&self) -> bool {
        self.status == AgentStatus::Configuring
    }

    pub fn error(&self) -> Option<&AgentError> {
        self.error.as_ref()
    }
}

/// Events from one agent. Dropping the receiver is how a subscriber stops.
pub struct AgentEventReceiver {
    events: broadcast::Receiver<AgentEvent>,
}

impl AgentEventReceiver {
    /// The next event, or `None` once the agent runtime is gone.
    pub async fn recv(&mut self) -> Option<AgentEvent> {
        loop {
            match self.events.recv().await {
                Ok(event) => return Some(event),
                // A slow caller missed some events; the snapshot is current, so
                // it resumes from there instead of replaying them.
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    }
}

/// A cloneable handle to one agent. Cloning it shares the same agent.
#[derive(Clone)]
pub struct Agent {
    id: AgentId,
    commands: async_channel::Sender<ClientCommand>,
    snapshot: watch::Receiver<AgentSnapshot>,
    events: broadcast::Sender<AgentEvent>,
}

impl Agent {
    pub fn id(&self) -> AgentId {
        self.id
    }

    /// The agent as it currently stands. Never blocks and never fails.
    pub fn snapshot(&self) -> AgentSnapshot {
        self.snapshot.borrow().clone()
    }

    pub fn status(&self) -> AgentStatus {
        self.snapshot.borrow().status
    }

    pub fn session_id(&self) -> Option<String> {
        self.snapshot.borrow().session_id.clone()
    }

    /// Sends a prompt. `Ok` means the agent accepted it, not that the turn
    /// finished: the answer arrives as events, the outcome as a snapshot.
    pub async fn prompt(&self, prompt: Prompt) -> Result<(), AgentError> {
        let (reply, answer) = tokio::sync::oneshot::channel();
        self.commands
            .send(ClientCommand::Prompt {
                agent: self.id,
                prompt,
                reply,
            })
            .await
            .map_err(|_| AgentError::new("the agent runtime is gone"))?;
        answer
            .await
            .map_err(|_| AgentError::new("the agent runtime is gone"))?
    }

    /// Stops the running turn and drops this agent's permission requests.
    pub async fn cancel(&self) -> Result<(), AgentError> {
        let (reply, answer) = tokio::sync::oneshot::channel();
        self.commands
            .send(ClientCommand::Cancel {
                agent: self.id,
                reply,
            })
            .await
            .map_err(|_| AgentError::new("the agent runtime is gone"))?;
        answer
            .await
            .map_err(|_| AgentError::new("the agent runtime is gone"))?
    }

    /// Chooses a value by its id; a boolean value arrives as "true"/"false".
    pub async fn set_config_choice(
        &self,
        config_id: String,
        value: String,
    ) -> Result<(), AgentError> {
        let (reply, answer) = tokio::sync::oneshot::channel();
        self.commands
            .send(ClientCommand::SetConfigChoice {
                agent: self.id,
                config_id,
                value,
                reply,
            })
            .await
            .map_err(|_| AgentError::new("the agent runtime is gone"))?;
        answer
            .await
            .map_err(|_| AgentError::new("the agent runtime is gone"))?
    }

    /// Shows a message on this agent's error line.
    pub async fn show_error(&self, message: String) {
        let _ = self
            .commands
            .send(ClientCommand::ShowError {
                agent: self.id,
                message,
            })
            .await;
    }

    /// Every event this agent emits from now on.
    pub fn subscribe(&self) -> AgentEventReceiver {
        AgentEventReceiver {
            events: self.events.subscribe(),
        }
    }

    /// The current state as a receiver, for awaiting changes instead of polling.
    pub fn watch(&self) -> watch::Receiver<AgentSnapshot> {
        self.snapshot.clone()
    }

    pub(crate) fn new(
        id: AgentId,
        commands: async_channel::Sender<ClientCommand>,
        snapshot: watch::Receiver<AgentSnapshot>,
        events: broadcast::Sender<AgentEvent>,
    ) -> Self {
        Self {
            id,
            commands,
            snapshot,
            events,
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

/// What the runtime has to do after a state transition.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Action {
    CreateSession {
        provider: Option<String>,
    },
    LoadSession {
        session: String,
    },
    Prompt {
        session: String,
        turn: TurnId,
        content: Vec<ContentBlock>,
    },
    SetConfigOption {
        session: String,
        config_id: String,
        value: SessionConfigOptionValue,
    },
    Cancel {
        session: String,
    },
}

/// A transition's two outputs: what to publish, and what to send.
#[derive(Debug, Default)]
pub(crate) struct Transition {
    pub(crate) events: Vec<AgentEvent>,
    pub(crate) actions: Vec<Action>,
}

impl Transition {
    fn event(mut self, event: AgentEvent) -> Self {
        self.events.push(event);
        self
    }

    pub(crate) fn action(mut self, action: Action) -> Self {
        self.actions.push(action);
        self
    }

    pub(crate) fn merge(&mut self, other: Transition) {
        self.events.extend(other.events);
        self.actions.extend(other.actions);
    }
}

/// One configuration step between a new session and its first prompt.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Step {
    /// The config option's id: `provider`, `model` or `thinking_effort`.
    id: &'static str,
    value: String,
    /// A provider or model the caller named must be applied; an effort the agent
    /// does not offer is not an error.
    required: bool,
}

/// The configuration steps a model needs, in the order Goose applies them:
/// provider, then model, then thinking effort.
fn steps(model: &ModelConfig) -> Vec<Step> {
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

/// Everything the runtime needs to move one agent forward.
pub(crate) struct AgentState {
    id: AgentId,
    model: ModelConfig,
    session_id: Option<String>,
    conversation: Conversation,
    status: AgentStatus,
    active_turn: Option<TurnId>,
    /// A prompt this agent accepted but has not handed to Goose yet.
    pending_prompt: Option<Prompt>,
    /// The model configuration steps still to apply before this agent may prompt.
    pending_config: Vec<Step>,
    config_options: Vec<SessionConfigOption>,
    /// The screen's shape of the options, rebuilt only when they change.
    config_views: Arc<Vec<ConfigOptionView>>,
    error: Option<AgentError>,
    /// Set when the model this agent was created on could not be applied. Later
    /// prompts are refused rather than run on a model nobody asked for.
    model_refused: Option<AgentError>,
    /// A prompt handed to the runtime whose send has not succeeded yet, so a
    /// failure can still give it back.
    in_flight_prompt: Option<Prompt>,
}

impl AgentState {
    /// An agent with no session, waiting for its first prompt.
    pub(crate) fn new(id: AgentId, model: ModelConfig) -> Self {
        Self {
            id,
            model,
            session_id: None,
            conversation: Conversation::new(),
            status: AgentStatus::Ready,
            active_turn: None,
            pending_prompt: None,
            pending_config: Vec::new(),
            config_options: Vec::new(),
            config_views: Arc::default(),
            error: None,
            model_refused: None,
            in_flight_prompt: None,
        }
    }

    /// An agent whose session is being loaded. It runs on the model Goose saved
    /// with that session, so no model is applied here.
    pub(crate) fn loading(id: AgentId) -> Self {
        let mut state = Self::new(id, ModelConfig::default());
        state.status = AgentStatus::Loading;
        state
    }

    pub(crate) fn id(&self) -> AgentId {
        self.id
    }

    pub(crate) fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }

    pub(crate) fn set_session_id(&mut self, id: String) {
        self.session_id = Some(id);
    }

    pub(crate) fn snapshot(&self) -> AgentSnapshot {
        AgentSnapshot {
            model: self.model.clone(),
            status: self.status,
            session_id: self.session_id.clone(),
            conversation: self.conversation.clone(),
            config_options: self.config_views.clone(),
            error: self.error.clone(),
        }
    }

    /// Sends a prompt, creating or resuming the session first if needed.
    pub(crate) fn prompt(&mut self, prompt: Prompt) -> Result<Transition, AgentError> {
        // A prompt is not run on a model nobody asked for.
        if let Some(error) = &self.model_refused {
            return Err(error.clone());
        }
        if self.status.is_busy() {
            return Err(AgentError::new(match self.status {
                AgentStatus::Prompting => "the agent is still answering",
                AgentStatus::Cancelling => "the agent is still stopping",
                _ => "the agent is busy",
            }));
        }
        if !self.status.is_ready() {
            return Err(AgentError::new(match self.status {
                AgentStatus::Creating => "the agent is starting a session",
                AgentStatus::Loading => "the agent is loading a session",
                AgentStatus::Configuring => "a configuration change is in flight",
                _ => "the agent is busy",
            }));
        }
        match self.session_id.clone() {
            // A session that lost its connection is loaded again rather than
            // replaced: Goose may already have run part of the lost turn.
            Some(_) if self.status == AgentStatus::Disconnected => self.request_load(prompt),
            Some(session) => Ok(self.deliver(session, prompt)),
            None => self.request_new(prompt),
        }
    }

    /// Goose confirmed a new session: this agent can answer from now on.
    ///
    /// The model this agent was created on is applied first — the first prompt
    /// must not run on another model — and goes out once Goose accepts it.
    pub(crate) fn bind(
        &mut self,
        id: String,
        config_options: Vec<SessionConfigOption>,
    ) -> Transition {
        let mut transition = Transition::default();
        self.session_id = Some(id);
        self.replace_options(config_options);
        self.error = None;
        self.active_turn = None;
        self.pending_config = steps(&self.model);
        transition.merge(self.status_transition(AgentStatus::Idle));
        transition.merge(self.configure());
        transition
    }

    /// `session/load` finished: the history streamed while it ran replaces what
    /// was on screen. A resumed session keeps the model Goose stored for it.
    pub(crate) fn restore(
        &mut self,
        id: String,
        conversation: Conversation,
        config_options: Vec<SessionConfigOption>,
    ) -> Transition {
        self.session_id = Some(id);
        self.conversation = conversation;
        self.replace_options(config_options);
        self.error = None;
        self.active_turn = None;
        let mut transition =
            Transition::default().event(AgentEvent::ConversationChanged(ConversationChange::Reset));
        transition.merge(self.status_transition(AgentStatus::Idle));
        transition.merge(self.flush());
        transition
    }

    /// Applies the next step of the model configuration, emitting the events and
    /// actions that follow. Which steps exist is decided by the options Goose
    /// reported.
    fn configure(&mut self) -> Transition {
        let mut transition = Transition::default();
        loop {
            let Some(step) = self.pending_config.first().cloned() else {
                transition.merge(self.flush());
                return transition;
            };
            let current = self.current_choice(step.id);
            if current == Some(step.value.as_str()) {
                self.pending_config.remove(0);
                continue;
            }
            let Some(session) = self.session_id.clone() else {
                self.pending_config.clear();
                transition.merge(self.flush());
                return transition;
            };
            if current.is_none() {
                // The session does not offer this option at all.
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
            transition = transition.action(Action::SetConfigOption {
                session,
                config_id: step.id.to_owned(),
                value: SessionConfigOptionValue::value_id(step.value),
            });
            return transition;
        }
    }

    /// The value a reported option is currently set to, by option id.
    fn current_choice(&self, id: &str) -> Option<&str> {
        self.config_views
            .iter()
            .find(|option| option.id == id)
            .map(|option| option.current.as_str())
    }

    /// A configuration answer arrived: the step it answered is done, and the
    /// next one may follow.
    pub(crate) fn set_config_options(&mut self, options: Vec<SessionConfigOption>) -> Transition {
        self.replace_options(options);
        // A change that worked is the way out of a model that did not.
        self.model_refused = None;
        let mut transition = self.status_transition(AgentStatus::Idle);
        if !self.pending_config.is_empty() {
            self.pending_config.remove(0);
        }
        transition.merge(self.configure());
        transition
    }

    /// A configuration change was rejected. The step it belonged to is dropped;
    /// a model the caller named is not quietly replaced by the default.
    pub(crate) fn config_failed(&mut self, message: String) -> Transition {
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
        transition.merge(self.configure());
        transition
    }

    /// Chooses a value by its id; a boolean value arrives as "true"/"false".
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
            .find(|option| option.id.to_string() == config_id);
        let value = match option.map(|option| &option.kind) {
            Some(SessionConfigKind::Boolean(_)) => {
                SessionConfigOptionValue::boolean(value == "true")
            }
            _ => SessionConfigOptionValue::value_id(value),
        };
        let mut transition = self.status_transition(AgentStatus::Configuring);
        transition = transition.action(Action::SetConfigOption {
            session,
            config_id,
            value,
        });
        Ok(transition)
    }

    /// A create or load request failed. The prompt this agent was holding goes
    /// back to the caller, so it is never sent into a different session.
    pub(crate) fn abandon(&mut self, error: AgentError) -> Transition {
        self.error = Some(error.clone());
        let status = if self.session_id.is_some() {
            AgentStatus::Disconnected
        } else {
            AgentStatus::Ready
        };
        let mut transition = self.status_transition(status);
        if let Some(prompt) = self.pending_prompt.take() {
            transition = transition.event(AgentEvent::PromptRejected { prompt, error });
        }
        transition
    }

    /// The connection is gone: the transcript stays readable, but nothing can be
    /// approved or answered. A turn that was running has an unknown result.
    pub(crate) fn disconnect(&mut self, error: Option<AgentError>) -> Transition {
        if self.status.is_busy() {
            self.error = Some(AgentError::new(
                "the connection dropped; the answer is unknown",
            ));
        } else if let Some(error) = error {
            self.error = Some(error);
        }
        self.active_turn = None;
        self.in_flight_prompt = None;
        self.status_transition(AgentStatus::Disconnected)
    }

    /// Asks the agent to stop the running turn. The agent is not idle until the
    /// agent confirms it, and a second cancel is not sent.
    pub(crate) fn cancel(&mut self) -> Result<Transition, AgentError> {
        if self.status != AgentStatus::Prompting {
            return Err(AgentError::new("the agent is not answering"));
        }
        let Some(session) = self.session_id.clone() else {
            return Err(AgentError::new("the agent has no session yet"));
        };
        let mut transition = Transition::default().action(Action::Cancel { session });
        transition.merge(self.status_transition(AgentStatus::Cancelling));
        Ok(transition)
    }

    pub(crate) fn apply(&mut self, update: SessionUpdate) -> Transition {
        // The agent's own view of its options wins, so the screen never drifts.
        if let SessionUpdate::ConfigOptionUpdate(update) = &update {
            let options = update.config_options.clone();
            self.replace_options(options);
        }
        let mut transition = Transition::default();
        for change in self.conversation.apply(update) {
            transition = transition.event(AgentEvent::ConversationChanged(change));
        }
        transition
    }

    pub(crate) fn show_error(&mut self, message: String) -> Transition {
        self.error = Some(AgentError::new(message));
        Transition::default()
    }

    /// One turn finished. A late result for a turn that was already replaced
    /// must not touch the newer one.
    pub(crate) fn finish(
        &mut self,
        turn: TurnId,
        result: Result<PromptResponse, Error>,
    ) -> Transition {
        if self.active_turn != Some(turn) {
            return Transition::default();
        }
        self.active_turn = None;
        let mut transition = Transition::default();
        match result {
            Err(error) => self.error = Some(AgentError::from_any(error)),
            Ok(response) if response.stop_reason == StopReason::Cancelled => {
                let replied = self
                    .conversation
                    .shared()
                    .last()
                    .is_some_and(|message| message.role != Role::User);
                let change = self.conversation.push_stopped(replied);
                transition = transition.event(AgentEvent::ConversationChanged(change));
            }
            Ok(_) => {}
        }
        transition = transition.event(AgentEvent::TurnFinished);
        transition.merge(self.status_transition(AgentStatus::Idle));
        transition
    }

    /// The runtime could not send what this state asked for, so the prompt never
    /// left and the caller keeps it.
    pub(crate) fn send_failed(&mut self, action: &Action, error: AgentError) -> Transition {
        match action {
            Action::Prompt { .. } => {
                self.error = Some(error.clone());
                let prompt = self.in_flight_prompt.take();
                let mut transition = self.status_transition(AgentStatus::Disconnected);
                if let Some(prompt) = prompt {
                    transition = transition.event(AgentEvent::PromptRejected { prompt, error });
                }
                transition
            }
            Action::CreateSession { .. } | Action::LoadSession { .. } => self.refuse(error),
            Action::SetConfigOption { .. } | Action::Cancel { .. } => {
                self.error = Some(error);
                self.status_transition(AgentStatus::Disconnected)
            }
        }
    }

    /// The runtime sent what this state asked for, so a prompt is now part of the
    /// transcript. A prompt that failed to send never appears there.
    pub(crate) fn action_sent(&mut self, action: &Action) -> Transition {
        let Action::Prompt { .. } = action else {
            return Transition::default();
        };
        let Some(prompt) = self.in_flight_prompt.take() else {
            return Transition::default();
        };
        let change = self.conversation.push_user_prompt(prompt.content());
        Transition::default().event(AgentEvent::ConversationChanged(change))
    }

    fn status_transition(&mut self, status: AgentStatus) -> Transition {
        if self.status == status {
            return Transition::default();
        }
        self.status = status;
        Transition::default().event(AgentEvent::StatusChanged(status))
    }

    /// Records the prompt as active and returns the step that sends it.
    fn deliver(&mut self, session: String, prompt: Prompt) -> Transition {
        let turn = TurnId::next();
        self.active_turn = Some(turn);
        self.error = None;
        self.in_flight_prompt = Some(prompt.clone());
        let mut transition = Transition::default().action(Action::Prompt {
            session,
            turn,
            content: prompt.content().to_vec(),
        });
        transition.merge(self.status_transition(AgentStatus::Prompting));
        transition
    }

    /// Sends what was held while the session did not exist yet.
    fn flush(&mut self) -> Transition {
        let Some(prompt) = self.pending_prompt.take() else {
            return Transition::default();
        };
        let Some(session) = self.session_id.clone() else {
            self.pending_prompt = Some(prompt);
            return Transition::default();
        };
        self.deliver(session, prompt)
    }

    fn request_new(&mut self, prompt: Prompt) -> Result<Transition, AgentError> {
        self.pending_prompt = Some(prompt);
        let provider = self.model.provider().map(str::to_owned);
        let mut transition = self.status_transition(AgentStatus::Creating);
        transition = transition.action(Action::CreateSession { provider });
        Ok(transition)
    }

    fn request_load(&mut self, prompt: Prompt) -> Result<Transition, AgentError> {
        let Some(session) = self.session_id.clone() else {
            return Err(AgentError::new("the agent has no session to resume"));
        };
        self.pending_prompt = Some(prompt);
        let mut transition = self.status_transition(AgentStatus::Loading);
        transition = transition.action(Action::LoadSession { session });
        Ok(transition)
    }

    /// Reports a prompt that never left and leaves the agent able to retry.
    fn refuse(&mut self, error: AgentError) -> Transition {
        self.error = Some(error.clone());
        let mut transition = self.status_transition(AgentStatus::Disconnected);
        if let Some(prompt) = self.pending_prompt.take() {
            transition = transition.event(AgentEvent::PromptRejected { prompt, error });
        }
        transition
    }

    /// The model could not be applied: the held prompt goes back and later
    /// prompts are refused until someone chooses a working model.
    fn refuse_model(&mut self, error: AgentError) -> Transition {
        self.pending_config.clear();
        self.model_refused = Some(error.clone());
        self.error = Some(error.clone());
        let mut transition = self.status_transition(AgentStatus::Idle);
        if let Some(prompt) = self.pending_prompt.take() {
            transition = transition.event(AgentEvent::PromptRejected { prompt, error });
        }
        transition
    }

    /// Keeps the options and the composer's shape of them together.
    fn replace_options(&mut self, options: Vec<SessionConfigOption>) {
        self.config_options = options;
        self.config_views = Arc::new(views(&self.config_options));
    }
}

/// One agent the runtime holds: its state and the subscribers that follow it.
pub(crate) struct AgentEntry {
    pub(crate) state: AgentState,
    snapshot: watch::Sender<AgentSnapshot>,
    events: broadcast::Sender<AgentEvent>,
    handle: Agent,
}

impl AgentEntry {
    pub(crate) fn new(
        id: AgentId,
        model: ModelConfig,
        commands: async_channel::Sender<ClientCommand>,
    ) -> Self {
        Self::with_state(AgentState::new(id, model), commands)
    }

    pub(crate) fn loading(id: AgentId, commands: async_channel::Sender<ClientCommand>) -> Self {
        Self::with_state(AgentState::loading(id), commands)
    }

    fn with_state(state: AgentState, commands: async_channel::Sender<ClientCommand>) -> Self {
        let (snapshot, snapshot_rx) = watch::channel(state.snapshot());
        let (events, _) = broadcast::channel(256);
        let handle = Agent::new(state.id(), commands, snapshot_rx, events.clone());
        Self {
            state,
            snapshot,
            events,
            handle,
        }
    }

    pub(crate) fn handle(&self) -> Agent {
        self.handle.clone()
    }

    /// Publishes what a transition produced. Actions are sent by the runtime.
    pub(crate) fn publish(&self, transition: &Transition) {
        for event in &transition.events {
            let _ = self.events.send(event.clone());
        }
        let _ = self.snapshot.send(self.state.snapshot());
    }
}

/// One configuration option as the interface shows it: a name, the value in
/// effect, and the choices the agent offers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigOptionView {
    pub id: String,
    pub name: String,
    pub current: String,
    pub choices: Vec<(String, String)>,
}

/// What a composer needs to draw each option. Boolean options become two
/// choices, so a screen needs one kind of control rather than one per ACP shape.
fn views(config_options: &[SessionConfigOption]) -> Vec<ConfigOptionView> {
    config_options
        .iter()
        .map(|option| {
            let (current, choices) = match &option.kind {
                SessionConfigKind::Select(select) => (
                    select.current_value.to_string(),
                    select_options(&select.options),
                ),
                SessionConfigKind::Boolean(boolean) => {
                    let current = boolean.current_value;
                    (
                        current.to_string(),
                        vec![
                            ("true".to_owned(), "On".to_owned()),
                            ("false".to_owned(), "Off".to_owned()),
                        ],
                    )
                }
                _ => (String::new(), Vec::new()),
            };
            ConfigOptionView {
                id: option.id.to_string(),
                name: option.name.clone(),
                current,
                choices,
            }
        })
        .collect()
}

fn select_options(options: &SessionConfigSelectOptions) -> Vec<(String, String)> {
    match options {
        SessionConfigSelectOptions::Ungrouped(options) => options
            .iter()
            .map(|option| (option.value.to_string(), option.name.clone()))
            .collect(),
        SessionConfigSelectOptions::Grouped(groups) => groups
            .iter()
            .flat_map(|group| group.options.iter())
            .map(|option| (option.value.to_string(), option.name.clone()))
            .collect(),
        _ => Vec::new(),
    }
}
#[cfg(test)]
mod tests {
    use crate::acp::TurnId;
    use crate::agent::{AgentEvent, AgentStatus, Prompt};
    use crate::client::SessionSummary;
    use crate::model::ModelConfig;
    use crate::testing::{
        BackendEvent, Command, ConnectionEvent, SessionEvent, TestClient, fixtures,
    };
    use agent_client_protocol::schema::v1::{
        PromptResponse, SessionConfigOptionValue, SessionId, StopReason,
    };
    use std::sync::{Arc, Mutex};

    fn rejected(events: &Arc<Mutex<Vec<AgentEvent>>>) -> Option<(String, String)> {
        let events = events.lock().expect("events");
        events.iter().find_map(|event| match event {
            AgentEvent::PromptRejected { prompt, error } => {
                Some((prompt.text_content(), error.message().to_owned()))
            }
            _ => None,
        })
    }

    fn select(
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
    async fn the_first_prompt_creates_a_session_and_is_sent_when_it_exists() {
        let agents = TestClient::start();
        let agent = agents.create().await;
        let events = agents.record(&agent);

        agents.prompt(&agent, "hello").await;
        let request = agents.create_request().await;
        agents.wait_status(&agent, AgentStatus::Creating).await;

        agents
            .feed(BackendEvent::Session(SessionEvent::Created {
                request,
                id: SessionId::new("one"),
                options: Vec::new(),
            }))
            .await;
        let Command::Prompt {
            session, content, ..
        } = agents.next().await
        else {
            panic!("expected a prompt");
        };
        assert_eq!(session, "one");
        assert_eq!(crate::testing::prompt_text(&content), "hello");
        agents.wait_status(&agent, AgentStatus::Prompting).await;
        assert_eq!(agent.session_id().as_deref(), Some("one"));
        assert_eq!(agent.snapshot().messages().len(), 1);
        assert!(
            events
                .lock()
                .expect("events")
                .iter()
                .any(|event| matches!(event, AgentEvent::StatusChanged(AgentStatus::Creating)))
        );
    }

    #[tokio::test]
    async fn a_prompt_that_could_not_be_delivered_goes_back_to_the_caller() {
        let agents = TestClient::start();
        let agent = agents.create().await;
        let events = agents.record(&agent);

        agents.prompt(&agent, "keep me").await;
        let request = agents.create_request().await;
        agents
            .feed(BackendEvent::Session(SessionEvent::CreateFailed {
                request,
                message: "no provider".into(),
            }))
            .await;
        agents.wait_status(&agent, AgentStatus::Ready).await;

        assert_eq!(
            rejected(&events),
            Some(("keep me".to_owned(), "no provider".to_owned()))
        );
        assert_eq!(
            agent
                .snapshot()
                .error()
                .map(|error| error.message().to_owned()),
            Some("no provider".to_owned())
        );
        assert!(agent.session_id().is_none());
    }

    #[tokio::test]
    async fn a_prompt_the_runtime_never_took_comes_back_as_an_event() {
        let agents = TestClient::start();
        let agent = agents.open_session("one").await;
        let events = agents.record(&agent);
        // The runtime is gone, so the prompt never reaches the agent.
        agents.commands().close();

        agent
            .prompt(Prompt::text("keep me"))
            .await
            .expect("the agent accepts it, then reports the failure");

        agents.wait_status(&agent, AgentStatus::Disconnected).await;
        assert_eq!(
            rejected(&events).map(|(text, _)| text),
            Some("keep me".to_owned())
        );
        assert_eq!(
            agent.snapshot().messages().len(),
            0,
            "a prompt that never left is not a message"
        );
    }
    #[tokio::test]
    async fn a_prompt_is_refused_while_the_agent_is_busy() {
        let agents = TestClient::start();
        let agent = agents.open_session("one").await;
        agents.prompt(&agent, "first").await;
        assert!(matches!(agents.next().await, Command::Prompt { .. }));

        let sent = agent.prompt(Prompt::text("second")).await;
        assert!(sent.is_err());
        assert!(agents.commands().try_recv().is_err());
    }

    #[tokio::test]
    async fn cancelling_stops_the_turn_once() {
        let agents = TestClient::start();
        let agent = agents.open_session("one").await;
        agents.prompt(&agent, "hello").await;
        assert!(matches!(agents.next().await, Command::Prompt { .. }));

        agent.cancel().await.expect("cancel is accepted");
        assert_eq!(agents.next().await, Command::Cancel("one".into()));
        agents.wait_status(&agent, AgentStatus::Cancelling).await;

        // A second cancel is not sent: the agent has not answered the first.
        assert!(agent.cancel().await.is_err());
        assert!(agents.commands().try_recv().is_err());
    }

    #[tokio::test]
    async fn a_stale_turn_result_does_not_finish_the_current_one() {
        let agents = TestClient::start();
        let agent = agents.open_session("one").await;
        agents.prompt(&agent, "hello").await;
        let Command::Prompt { turn, .. } = agents.next().await else {
            panic!("expected a prompt");
        };

        agents
            .feed(BackendEvent::Session(SessionEvent::Finished {
                turn: TurnId::from_after(turn),
                id: SessionId::new("one"),
                result: Ok(PromptResponse::new(StopReason::EndTurn)),
            }))
            .await;
        assert_eq!(agent.status(), AgentStatus::Prompting);

        agents.feed(fixtures::finished("one", turn)).await;
        agents.wait_status(&agent, AgentStatus::Idle).await;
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
        let request = match agents.next().await {
            Command::Load { request, id, .. } => {
                assert_eq!(id, "one");
                request
            }
            other => panic!("expected a load request, got {other:?}"),
        };
        agents
            .feed(BackendEvent::Session(SessionEvent::Loaded {
                request,
                id: SessionId::new("one"),
                options: Vec::new(),
            }))
            .await;
        let Command::Prompt {
            session, content, ..
        } = agents.next().await
        else {
            panic!("expected a prompt");
        };
        assert_eq!(session, "one");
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
        use agent_client_protocol::schema::v1::{ContentBlock, ResourceLink};

        let agents = TestClient::start();
        let agent = agents.open_session("one").await;
        let excerpt: ContentBlock = "Document excerpt".to_owned().into();
        let link: ContentBlock =
            ContentBlock::ResourceLink(ResourceLink::new("file:///doc.pdf", "doc.pdf"));
        agents.prompt_blocks(&agent, vec![excerpt, link]).await;

        let Command::Prompt { content, .. } = agents.next().await else {
            panic!("expected a prompt");
        };
        assert_eq!(content.len(), 2);
        assert_eq!(agent.snapshot().messages().len(), 1);
        assert_eq!(agent.snapshot().messages()[0].content.len(), 2);
    }

    #[tokio::test]
    async fn the_model_is_applied_before_the_first_prompt() {
        let agents = TestClient::start();
        let agent = agents
            .create_with(model("openai", "gpt-5", Some("high")))
            .await;
        agents.prompt(&agent, "hello").await;

        // The provider goes with the session request, so the session never starts
        // on the provider Goose happened to be configured with.
        let Command::New {
            request, provider, ..
        } = agents.next().await
        else {
            panic!("expected a create request");
        };
        assert_eq!(provider.as_deref(), Some("openai"));

        // Goose reports the session on the provider's default model.
        agents
            .feed(BackendEvent::Session(SessionEvent::Created {
                request,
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
        let Command::Prompt {
            session, content, ..
        } = agents.next().await
        else {
            panic!("expected a prompt");
        };
        assert_eq!(session, "one");
        assert_eq!(crate::testing::prompt_text(&content), "hello");
        agents.wait_status(&agent, AgentStatus::Prompting).await;
    }

    #[tokio::test]
    async fn a_model_the_session_does_not_offer_is_not_replaced_by_the_default() {
        let agents = TestClient::start();
        let agent = agents.create_with(model("openai", "gpt-5", None)).await;
        let events = agents.record(&agent);
        agents.prompt(&agent, "keep me").await;
        let Command::New { request, .. } = agents.next().await else {
            panic!("expected a create request");
        };

        // The session offers no `model` option at all.
        agents
            .feed(BackendEvent::Session(SessionEvent::Created {
                request,
                id: SessionId::new("one"),
                options: vec![select("provider", "openai", &["openai"])],
            }))
            .await;
        agents.wait_status(&agent, AgentStatus::Idle).await;
        let (_, error) = rejected(&events).expect("the prompt came back");
        assert!(error.contains("no model option"), "{error}");
        assert!(
            agents.commands().try_recv().is_err(),
            "the prompt must not run on another model"
        );
        assert!(agent.snapshot().error().is_some());

        // And it keeps refusing, instead of quietly using the default.
        assert!(agent.prompt(Prompt::text("again")).await.is_err());
    }

    #[tokio::test]
    async fn a_rejected_model_is_reported_and_refuses_later_prompts() {
        let agents = TestClient::start();
        let agent = agents.create_with(model("openai", "gpt-5", None)).await;
        let events = agents.record(&agent);
        agents.prompt(&agent, "keep me").await;
        let Command::New { request, .. } = agents.next().await else {
            panic!("expected a create request");
        };
        agents
            .feed(BackendEvent::Session(SessionEvent::Created {
                request,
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
        agents.wait_status(&agent, AgentStatus::Idle).await;
        let (_, error) = rejected(&events).expect("the prompt came back");
        assert!(error.contains("no such model"), "{error}");
        assert!(agent.prompt(Prompt::text("again")).await.is_err());
    }

    #[tokio::test]
    async fn an_effort_the_agent_does_not_offer_is_left_alone() {
        let agents = TestClient::start();
        let agent = agents
            .create_with(model("openai", "gpt-5", Some("high")))
            .await;
        agents.prompt(&agent, "hello").await;
        let Command::New { request, .. } = agents.next().await else {
            panic!("expected a create request");
        };
        // Neither the model nor the effort needs changing, and no effort option
        // is offered anyway.
        agents
            .feed(BackendEvent::Session(SessionEvent::Created {
                request,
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
        assert_eq!(session, "one");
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
        agents.prompt(&agent, "hello").await;
        let Command::Prompt { session, .. } = agents.next().await else {
            panic!("expected a prompt, not a configuration change");
        };
        assert_eq!(session, "one");
        agents.wait_status(&agent, AgentStatus::Prompting).await;
    }

    #[tokio::test]
    async fn two_agents_keep_their_own_sessions_and_messages() {
        let agents = TestClient::start();
        let first = agents.create().await;
        let second = agents.create().await;

        agents.prompt(&first, "for one").await;
        agents.prompt(&second, "for two").await;
        let Command::New {
            request: first_new, ..
        } = agents.next().await
        else {
            panic!("expected a create request");
        };
        let Command::New {
            request: second_new,
            ..
        } = agents.next().await
        else {
            panic!("expected a create request");
        };

        agents
            .feed(BackendEvent::Session(SessionEvent::Created {
                request: first_new,
                id: SessionId::new("one"),
                options: Vec::new(),
            }))
            .await;
        agents.wait_status(&first, AgentStatus::Prompting).await;
        let Command::Prompt {
            session, content, ..
        } = agents.next().await
        else {
            panic!("expected a prompt");
        };
        assert_eq!(session, "one");
        assert_eq!(crate::testing::prompt_text(&content), "for one");

        agents
            .feed(BackendEvent::Session(SessionEvent::Created {
                request: second_new,
                id: SessionId::new("two"),
                options: Vec::new(),
            }))
            .await;
        agents.wait_status(&second, AgentStatus::Prompting).await;
        let Command::Prompt {
            session, content, ..
        } = agents.next().await
        else {
            panic!("expected a prompt");
        };
        assert_eq!(session, "two");
        assert_eq!(crate::testing::prompt_text(&content), "for two");

        // A chunk belongs to the session that produced it.
        agents.feed(history("two", "answer two")).await;
        agents
            .wait(&second, |snapshot| snapshot.messages().len() == 2)
            .await;
        assert_eq!(first.snapshot().messages().len(), 1);
        assert_eq!(second.snapshot().messages()[1].text(), "answer two");
    }

    fn history(session: &str, text: &str) -> BackendEvent {
        BackendEvent::Session(SessionEvent::Update(Box::new(
            agent_client_protocol::schema::v1::SessionNotification::new(
                SessionId::new(session.to_owned()),
                agent_client_protocol::schema::v1::SessionUpdate::AgentMessageChunk(
                    agent_client_protocol::schema::v1::ContentChunk::new(text.to_owned().into()),
                ),
            ),
        )))
    }

    #[tokio::test]
    async fn a_create_answer_for_a_request_nobody_waits_on_opens_nothing() {
        let agents = TestClient::start();
        let agent = agents.create().await;
        agents.prompt(&agent, "hello").await;
        agents.create_request().await;

        agents
            .feed(BackendEvent::Session(SessionEvent::Created {
                request: crate::acp::RequestId::new(9999),
                id: SessionId::new("ghost"),
                options: Vec::new(),
            }))
            .await;
        assert_eq!(agent.status(), AgentStatus::Creating);
        assert!(agent.session_id().is_none());
        assert!(agents.commands().try_recv().is_err());
    }

    #[tokio::test]
    async fn a_listing_is_reported_to_the_application() {
        let agents = TestClient::start();
        let mut events = agents.client().subscribe();

        agents
            .client()
            .list_sessions()
            .await
            .expect("a listing request");
        let Command::List { request } = agents.next().await else {
            panic!("expected a listing request");
        };
        agents
            .feed(BackendEvent::Session(SessionEvent::Listed {
                request,
                sessions: vec![
                    agent_client_protocol::schema::v1::SessionInfo::new(
                        SessionId::new("one"),
                        std::path::PathBuf::from("/"),
                    )
                    .title("First chat"),
                ],
            }))
            .await;
        let event = tokio::time::timeout(std::time::Duration::from_secs(2), events.recv())
            .await
            .expect("an event")
            .expect("the client is alive");
        assert_eq!(
            event,
            crate::ClientEvent::Listed(vec![SessionSummary {
                id: "one".into(),
                title: Some("First chat".into())
            }])
        );
    }

    #[tokio::test]
    async fn a_prompt_that_never_left_a_dropped_connection_comes_back() {
        let agents = TestClient::start();
        let agent = agents.create().await;
        let events = agents.record(&agent);
        agents.prompt(&agent, "keep me").await;
        agents.create_request().await;

        agents
            .feed(BackendEvent::Connection(ConnectionEvent::Disconnected))
            .await;
        agents.wait_status(&agent, AgentStatus::Ready).await;
        assert_eq!(
            rejected(&events).map(|(text, _)| text),
            Some("keep me".to_owned())
        );
        assert!(agent.snapshot().error().is_some());
    }

    #[tokio::test]
    async fn permissions_are_queued_only_for_sessions_an_agent_holds() {
        let agents = TestClient::start();
        let permissions = agents.client().permissions();
        let (unknown, mut unknown_reply) = fixtures::permission("nobody");
        agents.feed(unknown).await;
        unknown_reply.assert_cancelled();

        agents.open_session("one").await;
        let (known, mut known_reply) = fixtures::permission("one");
        agents.feed(known).await;
        let active = wait_permission(&permissions, |snapshot| snapshot.active.is_some()).await;
        known_reply.assert_pending();
        permissions
            .resolve(active.id, Some("allow".into()))
            .await
            .expect("the answer is accepted");
        known_reply.assert_selected("allow");
        let mut watch = permissions.subscribe();
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                if watch.borrow_and_update().active.is_none() {
                    return;
                }
                let _ = watch.changed().await;
            }
        })
        .await
        .expect("the queue is empty");
    }

    async fn wait_permission(
        permissions: &crate::Permissions,
        reached: impl Fn(&crate::PermissionSnapshot) -> bool,
    ) -> crate::PermissionView {
        let mut watch = permissions.subscribe();
        for _ in 0..500 {
            if reached(&watch.borrow_and_update())
                && let Some(active) = permissions.active()
            {
                return active;
            }
            if tokio::time::timeout(std::time::Duration::from_millis(20), watch.changed())
                .await
                .is_err()
            {
                continue;
            }
        }
        panic!("the permission queue did not reach the expected state");
    }
}
