//! One agent: its transcript, its turn, and the model it runs on.
//!
//! [`Agent`] is a cloneable handle that talks to the agent runtime over channels.
//! The runtime owns [`AgentState`], which is never shared: every transition
//! happens on the runtime task and is published as an [`AgentSnapshot`] — before
//! the [`AgentEvent`]s that describe it, so a subscriber that reacts to an event
//! already reads the state it belongs to.
//!
//! An agent can exist before Goose has a session for it, so the session id is
//! optional and `Ready` means "this object exists, no session yet". Goose owns
//! persistence; creating and loading a session belong to the client.
//!
//! Three things are kept apart on purpose:
//!
//! - **release**: the last [`Agent`] handle is dropped, and the runtime frees the
//!   object (and asks Goose to close the session if it can).
//! - **close**: the backend session ends, which the ACP agent does on release
//!   when it advertises `session/close`.
//! - **delete**: the stored session is removed. The crate never does this; it is
//!   the backend's stored history, not ours.

use crate::acp::TurnId;
use crate::client::ClientCommand;
use crate::model::ModelConfig;
use crate::submission::Submission;
use crate::transcript::{Message, Role, Transcript, TranscriptChange};
use agent_client_protocol::Error;
use agent_client_protocol::schema::v1::{
    AvailableCommand, ContentBlock, PromptResponse, SessionConfigKind, SessionConfigOption,
    SessionConfigOptionValue, SessionId, SessionUpdate, StopReason,
};
use std::fmt;
use std::sync::{Arc, Weak};
use tokio::sync::{broadcast, watch};

/// An application's own identity for an agent object. It is created with the
/// object, not by Goose, so an agent can exist before any session does.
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
    Executing,
    /// Cancel was sent; the agent has not confirmed the turn ended yet.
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

/// A prompt that never reached the agent. The caller still owns it, so a composer
/// can put the text back.
#[derive(Clone, Debug, PartialEq)]
pub struct SubmissionRejection {
    pub submission: Submission,
    pub error: AgentError,
}

/// How a turn ended. A turn that failed still ends; the outcome says how.
#[derive(Clone, Debug, PartialEq)]
pub enum TurnOutcome {
    Completed,
    /// The agent confirmed it stopped, so the last message may be a partial answer.
    Cancelled,
    /// The agent reported that the turn failed.
    Failed(AgentError),
    /// The connection dropped mid-turn: Goose may have finished it or not. A
    /// caller waiting for an answer gets this instead of waiting forever.
    Interrupted,
}

impl TurnOutcome {
    pub fn is_failure(&self) -> bool {
        matches!(self, Self::Failed(_))
    }

    pub fn error(&self) -> Option<&AgentError> {
        match self {
            Self::Failed(error) => Some(error),
            _ => None,
        }
    }

    /// Whether the outcome leaves the turn's result unknown, as a drop does.
    pub fn is_unknown(&self) -> bool {
        matches!(self, Self::Interrupted)
    }
}

/// What a caller is told about its agent.
///
/// This is the *change notification* channel, and it may drop: a subscriber that
/// falls behind receives [`AgentEvent::Resync`] and recovers from the snapshot.
/// Results that must not be lost live in the snapshot instead, which is replaced
/// and never lagged: [`AgentSnapshot::rejection`] returns a prompt that never
/// left, and [`AgentSnapshot::outcome`] says how the last turn ended.
#[derive(Clone, Debug, PartialEq)]
pub enum AgentEvent {
    TranscriptChanged(TranscriptChange),
    StatusChanged(AgentStatus),
    TurnFinished(TurnOutcome),
    /// The subscriber fell behind and lost events. Re-read [`Agent::snapshot`]:
    /// it is never stale, and `completed_turns` says whether a turn ended while
    /// the subscriber was away.
    Resync,
}

/// What an agent looks like right now. Cheap to read, cheap to clone: the
/// transcript is shared, and the options are shared until they change.
#[derive(Clone, Debug)]
pub struct AgentSnapshot {
    model: ModelConfig,
    status: AgentStatus,
    session_id: Option<SessionId>,
    transcript: Transcript,
    config_options: Arc<Vec<SessionConfigOption>>,
    available_commands: Arc<Vec<AvailableCommand>>,
    error: Option<AgentError>,
    rejection: Option<SubmissionRejection>,
    /// Counts rejections, so a reader can tell a new one from the same one.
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
            transcript: Transcript::new(),
            config_options: Arc::default(),
            available_commands: Arc::default(),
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

    /// The transcript as it stands. Shared with the runtime, so a viewer that
    /// only reads it costs nothing.
    pub fn messages(&self) -> Arc<Vec<Message>> {
        self.transcript.shared()
    }

    /// One message by position, so a screen can update only what changed.
    pub fn message(&self, index: usize) -> Option<&Message> {
        self.transcript.message(index)
    }

    pub fn config_options(&self) -> Arc<Vec<SessionConfigOption>> {
        self.config_options.clone()
    }

    /// The latest command list reported for this live session.
    pub fn available_commands(&self) -> Arc<Vec<AvailableCommand>> {
        self.available_commands.clone()
    }

    pub fn is_configuring(&self) -> bool {
        self.status == AgentStatus::Configuring
    }

    pub fn error(&self) -> Option<&AgentError> {
        self.error.as_ref()
    }

    /// The last prompt that never reached the agent, if any. A rejection is a
    /// result, not a notification: it is here even for a subscriber that fell
    /// behind, and `rejections` says whether it is a new one.
    pub fn rejection(&self) -> Option<&SubmissionRejection> {
        self.rejection.as_ref()
    }

    /// How many prompts this agent has rejected. Monotonic.
    pub fn rejections(&self) -> u64 {
        self.rejections
    }

    /// How many turns this agent has finished. Monotonic, so a subscriber that
    /// lost events can tell whether a turn ended while it was away.
    pub fn completed_turns(&self) -> u64 {
        self.completed_turns
    }

    /// The outcome of the most recent finished turn, if any.
    pub fn outcome(&self) -> Option<&TurnOutcome> {
        self.outcome.as_ref()
    }
}

/// Events from one agent. Dropping the receiver is how a subscriber stops.
pub struct AgentEventReceiver {
    events: broadcast::Receiver<AgentEvent>,
}

impl AgentEventReceiver {
    /// The next event, or `None` once the agent runtime is gone.
    ///
    /// A slow subscriber is not silently dropped: it receives
    /// [`AgentEvent::Resync`] and continues from the snapshot.
    pub async fn recv(&mut self) -> Option<AgentEvent> {
        match self.events.recv().await {
            Ok(event) => Some(event),
            Err(broadcast::error::RecvError::Lagged(_)) => Some(AgentEvent::Resync),
            Err(broadcast::error::RecvError::Closed) => None,
        }
    }
}

/// A cloneable handle to one agent. Cloning it shares the same agent, and the
/// runtime frees the agent when the last clone is dropped.
#[derive(Clone)]
pub struct Agent {
    id: AgentId,
    snapshot: watch::Receiver<AgentSnapshot>,
    events: broadcast::Sender<AgentEvent>,
    _lifetime: Arc<Lifetime>,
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

    pub fn session_id(&self) -> Option<SessionId> {
        self.snapshot.borrow().session_id.clone()
    }

    /// Submits a turn. `Ok` means the agent took it: it has reached Goose, or it
    /// is held until the session exists and the model is applied.
    ///
    /// `Err` is an *immediate* refusal — the agent is busy, or the connection
    /// could not be made — and the submission has been consumed, so a caller
    /// must keep its own copy. A *delayed* refusal (the session could not be
    /// made or the model could not be applied) is reported through
    /// [`AgentSnapshot::rejection`], which returns the whole submission.
    pub async fn submit(&self, submission: Submission) -> Result<(), AgentError> {
        let id = self.id;
        crate::client::ask(&self.lifetime().commands, move |reply| {
            ClientCommand::Submit {
                agent: id,
                submission,
                reply,
            }
        })
        .await
    }

    /// Stops the running turn and drops this agent's permission requests.
    pub async fn cancel(&self) -> Result<(), AgentError> {
        let id = self.id;
        crate::client::ask(&self.lifetime().commands, move |reply| {
            ClientCommand::Cancel { agent: id, reply }
        })
        .await
    }

    /// Chooses a value by its id; a boolean value arrives as "true"/"false".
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

    /// Shows a message on this agent's error line.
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

    fn lifetime(&self) -> &Lifetime {
        &self._lifetime
    }

    pub(crate) fn new(
        id: AgentId,
        snapshot: watch::Receiver<AgentSnapshot>,
        events: broadcast::Sender<AgentEvent>,
        lifetime: Arc<Lifetime>,
    ) -> Self {
        Self {
            id,
            snapshot,
            events,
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

/// What keeps an agent alive: the runtime frees it when the last handle is gone.
///
/// Dropping the last handle is the whole release protocol — there is no `close`
/// to forget and no owner to notify. The runtime frees the object, drops its
/// pending requests and asks Goose to close the session.
pub(crate) struct Lifetime {
    pub(crate) id: AgentId,
    pub(crate) commands: async_channel::Sender<ClientCommand>,
}

impl Drop for Lifetime {
    fn drop(&mut self) {
        // The runtime may already be gone, which is fine: so is the agent.
        let _ = self
            .commands
            .try_send(ClientCommand::Release { agent: self.id });
    }
}

/// One ACP request the runtime has to send after a state transition.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Request {
    CreateSession {
        provider: Option<String>,
    },
    LoadSession {
        session: SessionId,
    },
    Prompt {
        session: SessionId,
        turn: TurnId,
        content: Vec<ContentBlock>,
    },
    SetConfigOption {
        session: SessionId,
        config_id: String,
        value: SessionConfigOptionValue,
    },
    Cancel {
        session: SessionId,
    },
}

/// A transition's outputs: what to publish, what to send, and the prompt that has
/// to go back to the caller.
#[derive(Debug, Default)]
pub(crate) struct Transition {
    pub(crate) events: Vec<AgentEvent>,
    /// The request to send, if this transition has one. A transition never has
    /// more than one: they happen one at a time by construction.
    pub(crate) request: Option<Request>,
    /// A prompt that never left, and why. Published in the snapshot, so the
    /// caller keeps the text even if it misses the event stream.
    pub(crate) rejection: Option<SubmissionRejection>,
}

impl Transition {
    fn event(mut self, event: AgentEvent) -> Self {
        self.events.push(event);
        self
    }

    pub(crate) fn request(mut self, request: Request) -> Self {
        self.request = Some(request);
        self
    }

    fn reject(mut self, submission: Submission, error: AgentError) -> Self {
        self.rejection = Some(SubmissionRejection { submission, error });
        self
    }

    pub(crate) fn merge(&mut self, other: Transition) {
        self.events.extend(other.events);
        if other.request.is_some() {
            self.request = other.request;
        }
        if other.rejection.is_some() {
            self.rejection = other.rejection;
        }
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
    /// What the caller asked for: the model this agent must run on, as it last
    /// changed. A prompt never runs on anything else.
    requested: ModelConfig,
    /// What the agent reports it is running on. Informative: the reported options
    /// are the truth, and this is their shape.
    model: ModelConfig,
    session_id: Option<SessionId>,
    transcript: Transcript,
    status: AgentStatus,
    active_turn: Option<TurnId>,
    /// A prompt this agent accepted but has not handed to Goose yet.
    pending_submission: Option<Submission>,
    /// The model configuration steps still to apply before this agent may prompt.
    pending_config: Vec<Step>,
    /// What the agent reports it offers, shared with readers of the snapshot.
    config_options: Arc<Vec<SessionConfigOption>>,
    available_commands: Arc<Vec<AvailableCommand>>,
    error: Option<AgentError>,
    /// Set when the model this agent was created on could not be applied. Later
    /// prompts are refused rather than run on a model nobody asked for.
    model_refused: Option<AgentError>,
    /// A prompt handed to the runtime whose send has not succeeded yet, so a
    /// failure can still give it back.
    in_flight_submission: Option<Submission>,
    rejection: Option<SubmissionRejection>,
    rejections: u64,
    completed_turns: u64,
    outcome: Option<TurnOutcome>,
}

impl AgentState {
    /// An agent with no session, waiting for its first prompt.
    pub(crate) fn new(id: AgentId, model: ModelConfig) -> Self {
        Self {
            id,
            model: model.clone(),
            requested: model,
            session_id: None,
            transcript: Transcript::new(),
            status: AgentStatus::Ready,
            active_turn: None,
            pending_submission: None,
            pending_config: Vec::new(),
            config_options: Arc::default(),
            available_commands: Arc::default(),
            error: None,
            model_refused: None,
            in_flight_submission: None,
            rejection: None,
            rejections: 0,
            completed_turns: 0,
            outcome: None,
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

    pub(crate) fn session_id(&self) -> Option<&SessionId> {
        self.session_id.as_ref()
    }

    pub(crate) fn set_session_id(&mut self, id: SessionId) {
        self.session_id = Some(id);
    }

    pub(crate) fn snapshot(&self) -> AgentSnapshot {
        AgentSnapshot {
            model: self.model.clone(),
            status: self.status,
            session_id: self.session_id.clone(),
            transcript: self.transcript.clone(),
            config_options: self.config_options.clone(),
            available_commands: self.available_commands.clone(),
            error: self.error.clone(),
            rejection: self.rejection.clone(),
            rejections: self.rejections,
            completed_turns: self.completed_turns,
            outcome: self.outcome.clone(),
        }
    }

    /// Submits a turn, creating or resuming the session first if needed.
    pub(crate) fn submit(&mut self, submission: Submission) -> Result<Transition, AgentError> {
        // A submission is not run on a model nobody asked for.
        if let Some(error) = &self.model_refused {
            return Err(error.clone());
        }
        if self.status.is_busy() {
            return Err(AgentError::new(match self.status {
                AgentStatus::Executing => "the agent is still answering",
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
            Some(_) if self.status == AgentStatus::Disconnected => self.request_load(submission),
            Some(session) => Ok(self.deliver(session, submission)),
            None => self.request_new(submission),
        }
    }

    /// Goose confirmed a new session: this agent can answer from now on.
    ///
    /// The model this agent was created on is applied first — the first prompt
    /// must not run on another model — and goes out once Goose accepts it.
    pub(crate) fn bind(
        &mut self,
        id: SessionId,
        config_options: Vec<SessionConfigOption>,
    ) -> Transition {
        let mut transition = Transition::default();
        self.session_id = Some(id);
        self.replace_options(config_options);
        self.error = None;
        self.active_turn = None;
        self.model_refused = None;
        self.pending_config = steps(&self.requested);
        transition.merge(self.status_transition(AgentStatus::Idle));
        transition.merge(self.configure());
        transition
    }

    /// `session/load` finished: the history streamed while it ran replaces what
    /// was on screen. A resumed session keeps the model Goose stored for it; an
    /// agent that lost its connection re-applies the model it was created on.
    pub(crate) fn restore(
        &mut self,
        id: SessionId,
        transcript: Transcript,
        config_options: Vec<SessionConfigOption>,
    ) -> Transition {
        self.session_id = Some(id);
        self.transcript = transcript;
        self.replace_options(config_options);
        self.error = None;
        self.active_turn = None;
        self.pending_config = if self.applied() {
            Vec::new()
        } else {
            steps(&self.requested)
        };
        let mut transition =
            Transition::default().event(AgentEvent::TranscriptChanged(TranscriptChange::Reset));
        transition.merge(self.status_transition(AgentStatus::Idle));
        transition.merge(self.configure());
        transition
    }

    /// Applies the next step of the model configuration, emitting the events and
    /// request that follows. Which steps exist is decided by the options Goose
    /// reported.
    fn configure(&mut self) -> Transition {
        let mut transition = Transition::default();
        loop {
            let Some(step) = self.pending_config.first().cloned() else {
                // Every step was applied, so the held prompt may go out.
                if self.applied() {
                    self.model_refused = None;
                }
                transition.merge(self.flush());
                return transition;
            };
            let current = self.current(step.id);
            if current.as_deref() == Some(step.value.as_str()) {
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
            transition = transition.request(Request::SetConfigOption {
                session,
                config_id: step.id.to_owned(),
                value: SessionConfigOptionValue::value_id(step.value),
            });
            return transition;
        }
    }

    /// The value a reported option is currently set to, by option id.
    fn current(&self, id: &str) -> Option<String> {
        let option = self
            .config_options
            .iter()
            .find(|&option| option.id.to_string() == id)?;
        Some(match &option.kind {
            SessionConfigKind::Select(select) => select.current_value.to_string(),
            SessionConfigKind::Boolean(boolean) => boolean.current_value.to_string(),
            _ => String::new(),
        })
    }

    /// Whether the reported options say the caller's model is in effect. An
    /// effort the agent does not offer is not part of it.
    fn applied(&self) -> bool {
        steps(&self.requested).iter().all(|step| {
            !step.required || self.current(step.id).as_deref() == Some(step.value.as_str())
        })
    }

    /// A configuration answer arrived: the step it answered is checked against
    /// what the agent reports, not against the request having been sent.
    pub(crate) fn set_config_options(&mut self, options: Vec<SessionConfigOption>) -> Transition {
        let step = self.pending_config.first().cloned();
        self.replace_options(options);
        self.sync_model();
        let mut transition = self.status_transition(AgentStatus::Idle);
        let Some(step) = step else {
            // A choice the caller made, not part of the model transaction.
            transition.merge(self.configure());
            return transition;
        };
        self.pending_config.remove(0);
        if self.current(step.id).as_deref() != Some(step.value.as_str()) {
            let reported = self
                .current(step.id)
                .unwrap_or_else(|| "nothing".to_owned());
            let error = AgentError::new(format!(
                "the agent reports {} '{reported}' after being asked for '{}'",
                step.id, step.value
            ));
            if step.required {
                transition.merge(self.refuse_model(error));
                return transition;
            }
            // An effort the agent does not honor is reported, not fatal.
            self.error = Some(error);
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
    ///
    /// A choice about the model becomes what this agent wants from now on, so the
    /// same verification applies to it as to the model it was created with.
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
            Some(SessionConfigKind::Boolean(_))
        );
        match config_id.as_str() {
            "provider" => self.requested.provider_id = value.clone(),
            "model" => self.requested.model_id = value.clone(),
            "thinking_effort" => {
                self.requested.thinking_effort = (!value.is_empty()).then(|| value.clone());
            }
            _ => {}
        }
        let value = if boolean {
            SessionConfigOptionValue::boolean(value == "true")
        } else {
            SessionConfigOptionValue::value_id(value)
        };
        let mut transition = self.status_transition(AgentStatus::Configuring);
        transition = transition.request(Request::SetConfigOption {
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
        self.pending_config.clear();
        let status = if self.session_id.is_some() {
            AgentStatus::Disconnected
        } else {
            AgentStatus::Ready
        };
        let mut transition = self.status_transition(status);
        if let Some(submission) = self.pending_submission.take() {
            transition.merge(self.rejection(submission, error));
        }
        transition
    }

    /// The connection is gone: the transcript stays readable, but nothing can be
    /// approved or answered. A submission that was never delivered goes back; the
    /// model is applied again on the session that replaces this one.
    pub(crate) fn disconnect(&mut self, error: Option<AgentError>) -> Transition {
        let running = self.active_turn.is_some();
        if self.status.is_busy() {
            self.error = Some(AgentError::new(
                "the connection dropped; the answer is unknown",
            ));
        } else if let Some(error) = error {
            self.error = Some(error);
        }
        self.pending_config.clear();
        self.model_refused = None;
        self.active_turn = None;
        self.in_flight_submission = None;
        let mut transition = self.status_transition(AgentStatus::Disconnected);
        // A turn that was running when the connection went away still ends:
        // nobody can tell whether Goose finished it, so it is `Interrupted`
        // rather than left open for a caller to wait on forever.
        if running {
            self.completed_turns += 1;
            self.outcome = Some(TurnOutcome::Interrupted);
            transition = transition.event(AgentEvent::TurnFinished(TurnOutcome::Interrupted));
        }
        if let Some(submission) = self.pending_submission.take() {
            let error = AgentError::new("the connection dropped; the submission was not sent");
            transition.merge(self.rejection(submission, error));
        }
        transition
    }

    /// Asks the agent to stop the running turn. The agent is not idle until the
    /// agent confirms it, and a second cancel is not sent.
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

    pub(crate) fn replace_available_commands(&mut self, commands: Vec<AvailableCommand>) {
        self.available_commands = Arc::new(commands);
    }

    pub(crate) fn apply(&mut self, update: SessionUpdate) -> Transition {
        let update = match update {
            SessionUpdate::AvailableCommandsUpdate(update) => {
                if self.status != AgentStatus::Disconnected {
                    self.replace_available_commands(update.available_commands);
                }
                return Transition::default();
            }
            SessionUpdate::ConfigOptionUpdate(update) => {
                self.replace_options(update.config_options);
                self.sync_model();
                return Transition::default();
            }
            update => update,
        };
        let mut transition = Transition::default();
        for change in self.transcript.apply(update) {
            transition = transition.event(AgentEvent::TranscriptChanged(change));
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
        let outcome = match result {
            Err(error) => {
                let error = AgentError::from_any(error);
                self.error = Some(error.clone());
                TurnOutcome::Failed(error)
            }
            Ok(response) if response.stop_reason == StopReason::Cancelled => {
                let replied = self
                    .transcript
                    .shared()
                    .last()
                    .is_some_and(|message| message.role != Role::User);
                let change = self.transcript.push_stopped(replied);
                transition = transition.event(AgentEvent::TranscriptChanged(change));
                TurnOutcome::Cancelled
            }
            Ok(_) => TurnOutcome::Completed,
        };
        self.completed_turns += 1;
        self.outcome = Some(outcome.clone());
        transition = transition.event(AgentEvent::TurnFinished(outcome));
        transition.merge(self.status_transition(AgentStatus::Idle));
        transition
    }

    /// A turn whose transport went away: Goose may have finished it or not, so
    /// the outcome says the result is unknown instead of leaving the turn open.
    pub(crate) fn interrupt(&mut self, turn: TurnId) -> Transition {
        if self.active_turn != Some(turn) {
            return Transition::default();
        }
        self.active_turn = None;
        self.in_flight_submission = None;
        self.error = Some(AgentError::new(
            "the connection dropped; the answer is unknown",
        ));
        self.completed_turns += 1;
        self.outcome = Some(TurnOutcome::Interrupted);
        let mut transition =
            Transition::default().event(AgentEvent::TurnFinished(TurnOutcome::Interrupted));
        transition.merge(self.status_transition(AgentStatus::Disconnected));
        transition
    }

    /// The runtime could not send what this state asked for, so the prompt never
    /// left and the caller keeps it.
    pub(crate) fn send_failed(&mut self, request: &Request, error: AgentError) -> Transition {
        match request {
            Request::Prompt { .. } => {
                self.error = Some(error.clone());
                let submission = self.in_flight_submission.take();
                let mut transition = self.status_transition(AgentStatus::Disconnected);
                if let Some(submission) = submission {
                    transition.merge(self.rejection(submission, error));
                }
                transition
            }
            Request::CreateSession { .. } | Request::LoadSession { .. } => self.refuse(error),
            Request::SetConfigOption { .. } | Request::Cancel { .. } => {
                self.error = Some(error);
                self.pending_config.clear();
                self.status_transition(AgentStatus::Disconnected)
            }
        }
    }

    /// The runtime sent what this state asked for, so a submission is now part of
    pub(crate) fn request_sent(&mut self, request: &Request) -> Transition {
        let Request::Prompt { content, .. } = request else {
            return Transition::default();
        };
        let Some(submission) = self.in_flight_submission.take() else {
            return Transition::default();
        };
        let change = self.transcript.push_submission(submission, content);
        Transition::default().event(AgentEvent::TranscriptChanged(change))
    }

    fn status_transition(&mut self, status: AgentStatus) -> Transition {
        if status == AgentStatus::Disconnected && !self.available_commands.is_empty() {
            self.available_commands = Arc::default();
        }
        if self.status == status {
            return Transition::default();
        }
        self.status = status;
        Transition::default().event(AgentEvent::StatusChanged(status))
    }

    /// Assembles input and attachments once and marks the submission in flight.
    fn deliver(&mut self, session: SessionId, submission: Submission) -> Transition {
        let turn = TurnId::next();
        self.active_turn = Some(turn);
        self.error = None;
        let content = submission.assemble();
        self.in_flight_submission = Some(submission);
        let mut transition = Transition::default().request(Request::Prompt {
            session,
            turn,
            content,
        });
        transition.merge(self.status_transition(AgentStatus::Executing));
        transition
    }

    /// Sends what was held while the session did not exist yet.
    fn flush(&mut self) -> Transition {
        let Some(submission) = self.pending_submission.take() else {
            return Transition::default();
        };
        let Some(session) = self.session_id.clone() else {
            self.pending_submission = Some(submission);
            return Transition::default();
        };
        self.deliver(session, submission)
    }

    fn request_new(&mut self, submission: Submission) -> Result<Transition, AgentError> {
        self.pending_submission = Some(submission);
        let provider = self.requested.provider().map(str::to_owned);
        let mut transition = self.status_transition(AgentStatus::Creating);
        transition = transition.request(Request::CreateSession { provider });
        Ok(transition)
    }

    fn request_load(&mut self, submission: Submission) -> Result<Transition, AgentError> {
        let Some(session) = self.session_id.clone() else {
            return Err(AgentError::new("the agent has no session to resume"));
        };
        self.pending_submission = Some(submission);
        let mut transition = self.status_transition(AgentStatus::Loading);
        transition = transition.request(Request::LoadSession { session });
        Ok(transition)
    }

    /// Loads this agent's stored session again, keeping any submission it holds.
    ///
    /// The status moves to `Loading` before the request goes out, so a caller can
    /// see that the agent is recovering rather than idle, and a second request is
    /// refused instead of racing the first.
    pub(crate) fn resume(&mut self) -> Transition {
        let Some(session) = self.session_id.clone() else {
            return Transition::default();
        };
        if self.status != AgentStatus::Disconnected {
            return Transition::default();
        }
        self.pending_config = steps(&self.requested);
        let mut transition = self.status_transition(AgentStatus::Loading);
        transition = transition.request(Request::LoadSession { session });
        transition
    }

    /// Reports a prompt that never left and leaves the agent able to retry.
    fn refuse(&mut self, error: AgentError) -> Transition {
        self.error = Some(error.clone());
        self.pending_config.clear();
        let mut transition = self.status_transition(AgentStatus::Disconnected);
        if let Some(submission) = self.pending_submission.take() {
            transition.merge(self.rejection(submission, error));
        }
        transition
    }

    /// The model could not be applied: the held submission goes back and later
    /// submissions are refused until someone chooses a working model.
    fn refuse_model(&mut self, error: AgentError) -> Transition {
        self.pending_config.clear();
        self.model_refused = Some(error.clone());
        self.error = Some(error.clone());
        let mut transition = self.status_transition(AgentStatus::Idle);
        if let Some(submission) = self.pending_submission.take() {
            transition.merge(self.rejection(submission, error));
        }
        transition
    }

    /// Records a prompt that never left, so a reader of the snapshot keeps it.
    fn rejection(&mut self, submission: Submission, error: AgentError) -> Transition {
        self.rejection = Some(SubmissionRejection {
            submission: submission.clone(),
            error: error.clone(),
        });
        self.rejections += 1;
        Transition::default().reject(submission, error)
    }

    /// Keeps the options and the composer's shape of them together.
    fn replace_options(&mut self, options: Vec<SessionConfigOption>) {
        self.config_options = Arc::new(options);
    }

    /// Keeps the reported model in step with the options, and clears a refusal
    /// once the agent reports the model the caller asked for.
    fn sync_model(&mut self) {
        if let Some(provider) = self.current("provider") {
            self.model.provider_id = provider;
        }
        if let Some(model) = self.current("model") {
            self.model.model_id = model;
        }
        if let Some(effort) = self.current("thinking_effort") {
            self.model.thinking_effort = Some(effort);
        }
        if self.model_refused.is_some() && self.applied() {
            self.model_refused = None;
        }
    }
}

/// One agent the runtime holds: its state and the channels its handles read.
///
/// The entry never owns a handle: an entry that did would keep its own agent
/// alive and nothing would ever be released. It keeps a weak reference instead,
/// and hands out handles that keep the agent alive until the last one is dropped.
pub(crate) struct AgentEntry {
    pub(crate) state: AgentState,
    snapshot: watch::Sender<AgentSnapshot>,
    events: broadcast::Sender<AgentEvent>,
    lifetime: Weak<Lifetime>,
}

impl AgentEntry {
    /// A new agent and the handle its creator receives. The handle must be
    /// returned: it is what keeps the entry from being released immediately.
    pub(crate) fn new(
        id: AgentId,
        model: ModelConfig,
        commands: async_channel::Sender<ClientCommand>,
    ) -> (Self, Agent) {
        Self::with_state(AgentState::new(id, model), commands)
    }

    pub(crate) fn loading(
        id: AgentId,
        commands: async_channel::Sender<ClientCommand>,
    ) -> (Self, Agent) {
        Self::with_state(AgentState::loading(id), commands)
    }

    fn with_state(
        state: AgentState,
        commands: async_channel::Sender<ClientCommand>,
    ) -> (Self, Agent) {
        let (snapshot, receiver) = watch::channel(state.snapshot());
        let (events, _) = broadcast::channel(256);
        let lifetime = Arc::new(Lifetime {
            id: state.id(),
            commands: commands.clone(),
        });
        let handle = Agent::new(state.id(), receiver, events.clone(), lifetime.clone());
        let entry = Self {
            state,
            snapshot,
            events,
            lifetime: Arc::downgrade(&lifetime),
        };
        (entry, handle)
    }

    /// A handle for an agent someone is still holding, or `None` when the last
    /// one was dropped and the entry is waiting to be released.
    pub(crate) fn handle(&self) -> Option<Agent> {
        let lifetime = self.lifetime.upgrade()?;
        Some(Agent::new(
            self.state.id(),
            self.snapshot.subscribe(),
            self.events.clone(),
            lifetime,
        ))
    }

    /// Publishes what a transition produced: the state first, then the events, so
    /// a subscriber that reacts to an event already reads the state it describes.
    /// The request is sent by the runtime.
    pub(crate) fn publish(&self, transition: &Transition) {
        self.snapshot.send_replace(self.state.snapshot());
        for event in &transition.events {
            let _ = self.events.send(event.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::agent::{AgentEvent, AgentStatus};
    use crate::model::ModelConfig;
    use crate::submission::Submission;
    use crate::testing::{
        BackendEvent, Command, ConnectionEvent, SessionEvent, TestClient, fixtures,
    };
    use agent_client_protocol::schema::v1::{
        PromptResponse, SessionConfigOptionValue, SessionId, StopReason,
    };

    fn rejected(agent: &crate::Agent) -> Option<(String, String)> {
        let snapshot = agent.snapshot();
        snapshot.rejection().map(|rejection| {
            (
                rejection.submission.input_text(),
                rejection.error.message().to_owned(),
            )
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
        let _events = agents.record(&agent);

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
        assert_eq!(agent.snapshot().messages().len(), 1);
        assert!(
            _events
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
                result: Ok(PromptResponse::new(StopReason::EndTurn)),
            }))
            .await;
        agents.wait_status(&agent, AgentStatus::Idle).await;

        // The runtime has no turn to finish any more, so nothing changes.
        agents
            .feed(BackendEvent::Session(SessionEvent::Finished {
                id: SessionId::new("one"),
                result: Ok(PromptResponse::new(StopReason::EndTurn)),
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
        let Command::New { provider, .. } = agents.next().await else {
            panic!("expected a create request");
        };
        assert_eq!(provider.as_deref(), Some("openai"));

        // Goose reports the session on the provider's default model.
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

        // The session offers no `model` option at all.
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

        // And it keeps refusing, instead of quietly using the default.
        assert!(agent.submit(Submission::text("again")).await.is_err());
    }

    #[tokio::test]
    async fn a_rejected_model_is_reported_and_refuses_later_prompts() {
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
        // Neither the model nor the effort needs changing, and no effort option
        // is offered anyway.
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
        agents.prompt(&agent, "hello").await;
        let Command::Prompt { session, .. } = agents.next().await else {
            panic!("expected a prompt, not a configuration change");
        };
        assert_eq!(session, SessionId::new("one"));
        agents.wait_status(&agent, AgentStatus::Executing).await;
    }

    #[tokio::test]
    async fn two_agents_keep_their_own_sessions_and_messages() {
        let agents = TestClient::start();
        let first = agents.create().await;
        let second = agents.create().await;

        agents.prompt(&first, "for one").await;
        agents.prompt(&second, "for two").await;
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
    async fn a_create_answer_nobody_waits_on_opens_nothing() {
        let agents = TestClient::start();
        let agent = agents.create().await;

        // No prompt asked for a session, so the answer belongs to nothing.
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
    async fn a_listing_is_reported_to_the_application() {
        let agents = TestClient::start();
        let mut events = agents.client().subscribe();

        agents
            .client()
            .list_sessions()
            .await
            .expect("a listing request");
        let Command::List = agents.next().await else {
            panic!("expected a listing request");
        };
        agents
            .feed(BackendEvent::Session(SessionEvent::Listed {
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
            crate::ClientEvent::Listed(vec![
                agent_client_protocol::schema::v1::SessionInfo::new(
                    SessionId::new("one"),
                    std::path::PathBuf::from("/"),
                )
                .title("First chat")
            ])
        );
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
    async fn permissions_are_queued_only_for_sessions_an_agent_holds() {
        let agents = TestClient::start();
        let permissions = agents.client().permissions();
        let (unknown, mut unknown_reply) = fixtures::permission("nobody");
        agents
            .feed(BackendEvent::Permission(Box::new(unknown)))
            .await;
        unknown_reply.assert_cancelled();

        let _agent = agents.open_session("one").await;
        let (known, mut known_reply) = fixtures::permission("one");
        agents.feed(BackendEvent::Permission(Box::new(known))).await;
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

    #[tokio::test]
    async fn dropping_the_last_handle_releases_the_agent() {
        let agents = TestClient::start();
        let agent = agents.open_session("one").await;

        drop(agent);

        // Releasing closes the session the agent was holding.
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

        // The change is accepted, but the agent keeps reporting another model.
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

        // Asking for the session again moves it to `Loading` first, so no caller
        // sees an idle agent whose session is still being reloaded.
        let again = agents.client().open("one").await.expect("the agent");
        assert_eq!(again.id(), agent.id());
        assert_eq!(again.status(), AgentStatus::Loading);
        let Command::Load { id, .. } = agents.next().await else {
            panic!("expected a load request");
        };
        assert_eq!(id, SessionId::new("one"));
    }

    #[tokio::test]
    async fn a_slow_subscriber_is_told_to_resync() {
        let agents = TestClient::start();
        let agent = agents.open_session("one").await;
        let mut events = agent.subscribe();

        // More changes than the event channel holds, while nobody reads them.
        for ix in 0..300 {
            agents.feed(history("one", &format!(" {ix}"))).await;
        }
        let told = tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                match events.recv().await {
                    Some(AgentEvent::Resync) => return true,
                    Some(_) => continue,
                    None => return false,
                }
            }
        })
        .await
        .expect("an event");
        assert!(told, "a subscriber that fell behind is told so");
        // The snapshot is current regardless, which is how it recovers.
        assert_eq!(agent.snapshot().messages().len(), 1);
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

    /// A turn's chunks are streamed before the response that ends it, because
    /// they arrive through the same channel and the SDK orders the response
    /// behind them. A transcript must be complete when the turn is reported
    /// finished, or a reader sees a truncated answer.
    #[tokio::test]
    async fn a_turns_chunks_arrive_before_the_response_that_ends_it() {
        let agents = TestClient::start();
        let agent = agents.open_session("one").await;
        let events = agents.record(&agent);
        agents.prompt(&agent, "hello").await;
        assert!(matches!(agents.next().await, Command::Prompt { .. }));

        agents.stream_then_finish(
            &["first ", "answer"],
            Ok(PromptResponse::new(StopReason::EndTurn)),
        );
        agents.wait_status(&agent, AgentStatus::Idle).await;

        let messages = agent.snapshot().messages();
        assert_eq!(
            messages.last().map(|message| message.text()),
            Some("first answer".to_owned())
        );
        let events = events.lock().expect("events");
        let transcript = events
            .iter()
            .position(|event| matches!(event, AgentEvent::TranscriptChanged(_)))
            .expect("the chunks were reported");
        let finished = events
            .iter()
            .position(|event| matches!(event, AgentEvent::TurnFinished(_)))
            .expect("the turn was reported");
        assert!(
            transcript < finished,
            "the answer is in the transcript before the turn ends"
        );
    }

    /// A connection that drops mid-turn still ends the turn, as `Interrupted`,
    /// so nobody waits for an answer that can no longer arrive.
    #[tokio::test]
    async fn a_dropped_connection_ends_the_running_turn_as_interrupted() {
        let agents = TestClient::start();
        let agent = agents.open_session("one").await;
        let events = agents.record(&agent);
        agents.prompt(&agent, "hello").await;
        assert!(matches!(agents.next().await, Command::Prompt { .. }));

        agents
            .feed(BackendEvent::Connection(ConnectionEvent::Disconnected))
            .await;
        agents.wait_status(&agent, AgentStatus::Disconnected).await;

        let snapshot = agent.snapshot();
        assert_eq!(snapshot.completed_turns(), 1);
        assert!(
            snapshot
                .outcome()
                .is_some_and(|outcome| outcome.is_unknown())
        );
        assert!(events.lock().expect("events").iter().any(|event| matches!(
            event,
            AgentEvent::TurnFinished(crate::TurnOutcome::Interrupted)
        )));
    }
}

#[cfg(test)]
mod closing_tests {
    use crate::agent::AgentStatus;
    use crate::agent::TurnOutcome;
    use crate::testing::{BackendEvent, Command, ConnectionEvent, SessionEvent, TestClient};
    use agent_client_protocol::schema::v1::{
        ContentChunk, PromptResponse, SessionId, SessionNotification, SessionUpdate, StopReason,
    };

    /// Releasing an agent while its session is being made must not leave the
    /// session behind: the agent is gone, so the session is closed.
    #[tokio::test]
    async fn a_session_made_for_a_released_agent_is_closed() {
        let agents = TestClient::start();
        let agent = agents.create().await;
        agents.prompt(&agent, "hello").await;
        assert!(matches!(agents.next().await, Command::New { .. }));

        // The business let go of the agent while Goose was making its session.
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

    /// A turn that finished before the pipe closed stays finished when the
    /// connection is lost a moment later: it is not reported as interrupted and
    /// it is not counted twice.
    #[tokio::test]
    async fn a_turn_that_finished_before_the_drop_keeps_its_outcome() {
        let agents = TestClient::start();
        let agent = agents.open_session("one").await;
        agents.prompt(&agent, "hello").await;
        assert!(matches!(agents.next().await, Command::Prompt { .. }));

        agents
            .feed(BackendEvent::Session(SessionEvent::Finished {
                id: SessionId::new("one"),
                result: Ok(PromptResponse::new(StopReason::EndTurn)),
            }))
            .await;
        agents.wait_status(&agent, AgentStatus::Idle).await;

        agents
            .feed(BackendEvent::Connection(ConnectionEvent::Disconnected))
            .await;
        agents.wait_status(&agent, AgentStatus::Disconnected).await;

        let snapshot = agent.snapshot();
        assert_eq!(snapshot.completed_turns(), 1, "the turn ended once");
        assert_eq!(snapshot.outcome(), Some(&TurnOutcome::Completed));
    }

    /// A session released while its history is still streaming, then opened
    /// again: the second load waits for the first to end, so the two streams
    /// cannot mix in one transcript.
    #[tokio::test]
    async fn a_session_reopened_while_loading_waits_for_the_first_load() {
        let agents = TestClient::start();
        let first = agents.request_session("one").await;
        assert!(matches!(agents.next().await, Command::Load { .. }));
        // History for the first load, whose agent is about to be released.
        agents.feed(chunk("one", "old")).await;

        drop(first);
        let second = agents.request_session("one").await;
        assert!(
            agents.commands().try_recv().is_err(),
            "a second load must not start while the first is still streaming"
        );

        // More of the first stream arrives while nobody owns it.
        agents.feed(chunk("one", "old too")).await;

        // The first load ends; only now does the second one start.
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

        let messages = second.snapshot().messages();
        assert_eq!(
            messages
                .iter()
                .map(|message| message.text())
                .collect::<Vec<_>>(),
            ["new"],
            "the released agent's history is not mixed into the new transcript"
        );
    }

    fn chunk(session: &str, text: &str) -> BackendEvent {
        BackendEvent::Session(SessionEvent::Update(Box::new(SessionNotification::new(
            SessionId::new(session),
            SessionUpdate::AgentMessageChunk(ContentChunk::new(text.to_owned().into())),
        ))))
    }
}

#[cfg(test)]
mod submission_tests {
    use super::*;
    use crate::submission::Submission;
    use crate::testing::{BackendEvent, Command, SessionEvent, TestClient};
    use agent_client_protocol::schema::v1::{ContentBlock, ImageContent, ResourceLink, SessionId};

    fn block(text: &str) -> ContentBlock {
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
                ContentBlock::Image(ImageContent::new("iVBORw0KGgo=", "image/png")),
                ContentBlock::ResourceLink(ResourceLink::new("file:///doc.pdf", "doc.pdf")),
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
                ContentBlock::Image(ImageContent::new("iVBORw0KGgo=", "image/png")),
                ContentBlock::ResourceLink(ResourceLink::new("file:///doc.pdf", "doc.pdf")),
            ]
        );

        let message = &agent.snapshot().messages()[0];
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
        agent
            .submit(submission.clone())
            .await
            .expect("accepted, then reported");
        assert!(matches!(agents.next().await, Command::New { .. }));

        agents
            .feed(BackendEvent::Session(SessionEvent::CreateFailed {
                message: "no provider".into(),
            }))
            .await;
        agents.wait_status(&agent, AgentStatus::Ready).await;

        let rejection = agent
            .snapshot()
            .rejection()
            .cloned()
            .expect("the submission came back");
        assert_eq!(rejection.submission.input_text(), "my question");
        assert_eq!(rejection.submission, submission);
    }

    /// The full submission survives the wait for a first session: it is the same
    /// object on the wire once the session exists.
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
        let message = &agent.snapshot().messages()[0];
        assert_eq!(message.submission.as_deref(), Some(&submission));
    }

    /// History Goose replays has no origin split, so restored user messages carry
    /// `submission: None` while their content still renders.
    #[tokio::test]
    async fn replayed_history_has_no_submission_origin() {
        let agents = TestClient::start();
        // A load is outstanding, so the history Goose streams collects into a
        // pending transcript rather than a live one.
        let agent = agents.request_session("one").await;
        assert!(matches!(agents.next().await, Command::Load { .. }));
        agents
            .feed(BackendEvent::Session(SessionEvent::Update(Box::new(
                agent_client_protocol::schema::v1::SessionNotification::new(
                    SessionId::new("one"),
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

        let messages = agent.snapshot().messages();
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
    use crate::submission::Submission;
    use crate::testing::{Command, TestClient};
    use agent_client_protocol::schema::v1::{ContentBlock, ImageContent};

    /// Non-text input stays whole through the one assembly point: an image in
    /// the input arrives on the wire as itself, not reduced to a summary.
    #[tokio::test]
    async fn an_image_input_survives_assembly() {
        let agents = TestClient::start();
        let agent = agents.open_session("one").await;
        let image = ContentBlock::Image(ImageContent::new("iVBORw0KGgo=", "image/png"));
        let expected = image.clone();

        agent
            .submit(Submission {
                input: vec![block("tell me"), image],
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

    fn block(text: &str) -> ContentBlock {
        text.to_owned().into()
    }
}

#[cfg(test)]
mod available_command_tests {
    use super::AgentStatus;
    use crate::testing::{BackendEvent, Command, ConnectionEvent, SessionEvent, TestClient};
    use agent_client_protocol::schema::v1::{
        AvailableCommand, AvailableCommandsUpdate, SessionNotification, SessionUpdate,
    };

    async fn report(agents: &TestClient, session: &str, commands: Vec<AvailableCommand>) {
        agents
            .feed(BackendEvent::Session(SessionEvent::Update(Box::new(
                SessionNotification::new(
                    session.to_owned(),
                    SessionUpdate::AvailableCommandsUpdate(AvailableCommandsUpdate::new(commands)),
                ),
            ))))
            .await;
    }

    fn command(name: &str) -> AvailableCommand {
        AvailableCommand::new(name, "A test command")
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
            watch.borrow_and_update().available_commands().as_slice(),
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
