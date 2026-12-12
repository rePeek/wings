//! One agent a business holds: its transcript, its turn state, and the prompt it
//! has not handed over yet.
//!
//! The handle is [`Agent`], a cloneable value that carries no state of its own.
//! The state is [`AgentState`], an entity owned by [`super::AgentClient`]; a
//! business reads it through the handle and never mutates it directly.
//!
//! An agent can exist before Goose has a session for it, so the session id is
//! optional and `Ready` means "this object exists, no session yet". Goose owns
//! persistence; creating and loading a session belong to the client.

use super::acp::{Backend, TurnId};
use super::client::AgentClient;
use super::conversation::{Conversation, ConversationChange, Message};
use super::model::ModelConfig;
use super::prompt::Prompt;
use agent_client_protocol::Error;
use agent_client_protocol::schema::v1::{
    PromptResponse, SessionConfigKind, SessionConfigOption, SessionConfigOptionValue,
    SessionConfigSelectOptions, SessionId, SessionUpdate, StopReason,
};
use gpui_kit::{App, Context, Entity, EventEmitter, Subscription, WeakEntity};
use std::fmt;
use std::rc::Rc;

/// Wings' own identity for an agent object. It is created with the object, not
/// by Goose, so an agent can exist before any session does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct AgentId(u64);

impl AgentId {
    pub(crate) fn new(value: u64) -> Self {
        Self(value)
    }
}

/// What an agent is doing. The client and the state machine advance it; a
/// business only reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AgentStatus {
    /// The object exists, but Goose has no session for it yet.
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
    pub(crate) fn is_busy(self) -> bool {
        matches!(self, Self::Prompting | Self::Cancelling)
    }

    pub(crate) fn is_cancelling(self) -> bool {
        self == Self::Cancelling
    }

    /// The composer accepts a prompt only when no operation is already running.
    pub(crate) fn is_ready(self) -> bool {
        matches!(self, Self::Ready | Self::Idle | Self::Disconnected)
    }
}

/// Why an agent did not do what it was asked to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AgentError(String);

impl AgentError {
    pub(crate) fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }

    pub(crate) fn message(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for AgentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// What a business is told about its agent.
///
/// `PromptRejected` is the one that matters most: the prompt never reached the
/// agent, so the caller still owns it and may put it back in the composer.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum AgentEvent {
    ConversationChanged(ConversationChange),
    StatusChanged(AgentStatus),
    PromptRejected { prompt: Prompt, error: AgentError },
    TurnFinished,
}

/// A business-side handle to one agent. Cloning it shares the same agent.
#[derive(Clone)]
pub(crate) struct Agent {
    id: AgentId,
    client: Entity<AgentClient>,
    state: Entity<AgentState>,
}

impl Agent {
    pub(crate) fn new(id: AgentId, client: Entity<AgentClient>, state: Entity<AgentState>) -> Self {
        Self { id, client, state }
    }

    /// The client that owns this agent, for asking it for another one.
    pub(crate) fn client(&self) -> Entity<AgentClient> {
        self.client.clone()
    }

    /// The state entity, so a view can observe one message at a time.
    pub(crate) fn state(&self) -> Entity<AgentState> {
        self.state.clone()
    }

    /// Sends a prompt. The agent creates or resumes its own session if needed;
    /// an error means the prompt was not sent and the caller keeps it.
    pub(crate) fn prompt(&self, prompt: Prompt, cx: &mut App) -> Result<(), AgentError> {
        self.state.update(cx, |state, cx| state.prompt(prompt, cx))
    }

    /// Stops the running turn and drops this agent's permission requests.
    pub(crate) fn cancel(&self, cx: &mut App) {
        self.client
            .update(cx, |client, cx| client.cancel_agent(self.id, cx));
    }

    pub(crate) fn status(&self, cx: &App) -> AgentStatus {
        self.state.read(cx).status()
    }

    pub(crate) fn session_id(&self, cx: &App) -> Option<SessionId> {
        self.state.read(cx).session_id().cloned()
    }

    pub(crate) fn messages(&self, cx: &App) -> Rc<Vec<Message>> {
        self.state.read(cx).conversation().shared()
    }

    pub(crate) fn config_options(&self, cx: &App) -> Rc<Vec<ConfigOptionView>> {
        self.state.read(cx).config_option_views()
    }

    pub(crate) fn is_configuring(&self, cx: &App) -> bool {
        self.state.read(cx).status() == AgentStatus::Configuring
    }

    pub(crate) fn set_config_choice(&self, config_id: String, value: String, cx: &mut App) {
        self.state.update(cx, |state, cx| {
            state.set_config_choice(config_id, value, cx)
        });
    }

    pub(crate) fn error(&self, cx: &App) -> Option<AgentError> {
        self.state.read(cx).error().cloned()
    }

    pub(crate) fn show_error(&self, message: String, cx: &mut App) {
        self.state
            .update(cx, |state, cx| state.show_error(message, cx));
    }

    /// Calls `on_change` whenever this agent's state changes.
    pub(crate) fn observe(
        &self,
        cx: &mut App,
        mut on_change: impl FnMut(&mut App) + 'static,
    ) -> Subscription {
        cx.observe(&self.state, move |_, cx| on_change(cx))
    }

    /// Calls `on_event` for every event this agent emits.
    pub(crate) fn subscribe(
        &self,
        cx: &mut App,
        mut on_event: impl FnMut(&AgentEvent, &mut App) + 'static,
    ) -> Subscription {
        cx.subscribe(&self.state, move |_, event, cx| on_event(event, cx))
    }
}

impl EventEmitter<AgentEvent> for AgentState {}

pub(crate) struct AgentState {
    id: AgentId,
    client: WeakEntity<AgentClient>,
    backend: Backend,
    /// The model this agent was created on. It is applied to the session before
    /// the first prompt; a resumed session keeps the model Goose stored for it.
    model: ModelConfig,
    session_id: Option<SessionId>,
    conversation: Conversation,
    status: AgentStatus,
    active_turn: Option<TurnId>,
    /// A prompt this agent accepted but has not handed to Goose yet.
    pending_prompt: Option<Prompt>,
    /// The model configuration steps still to apply before this agent may prompt.
    pending_config: Vec<Step>,
    config_options: Vec<SessionConfigOption>,
    /// The screen's shape of the options, rebuilt only when they change.
    config_views: Rc<Vec<ConfigOptionView>>,
    error: Option<AgentError>,
    /// Set when the model this agent was created on could not be applied. Later
    /// prompts are refused rather than run on a model nobody asked for.
    model_refused: Option<AgentError>,
}

impl AgentState {
    /// An agent with no session, waiting for its first prompt.
    pub(crate) fn new(
        id: AgentId,
        client: WeakEntity<AgentClient>,
        backend: Backend,
        model: ModelConfig,
    ) -> Self {
        Self {
            id,
            client,
            backend,
            model,
            session_id: None,
            conversation: Conversation::new(),
            status: AgentStatus::Ready,
            active_turn: None,
            pending_prompt: None,
            pending_config: Vec::new(),
            config_options: Vec::new(),
            config_views: Rc::default(),
            error: None,
            model_refused: None,
        }
    }

    /// An agent whose session is being loaded. It runs on the model Goose saved
    /// with that session, so no model is applied here.
    pub(crate) fn loading(id: AgentId, client: WeakEntity<AgentClient>, backend: Backend) -> Self {
        let mut state = Self::new(id, client, backend, ModelConfig::default());
        state.status = AgentStatus::Loading;
        state
    }

    pub(crate) fn status(&self) -> AgentStatus {
        self.status
    }

    pub(crate) fn session_id(&self) -> Option<&SessionId> {
        self.session_id.as_ref()
    }

    pub(crate) fn conversation(&self) -> &Conversation {
        &self.conversation
    }

    /// One message by position, so a screen can update only what changed.
    pub(crate) fn message(&self, index: usize) -> Option<&Message> {
        self.conversation.message(index)
    }

    pub(crate) fn error(&self) -> Option<&AgentError> {
        self.error.as_ref()
    }

    pub(crate) fn is_configuring(&self) -> bool {
        self.status == AgentStatus::Configuring
    }

    /// The options as the composer shows them.
    pub(crate) fn config_option_views(&self) -> Rc<Vec<ConfigOptionView>> {
        self.config_views.clone()
    }

    /// Sends a prompt, creating or resuming the session first if needed.
    pub(crate) fn prompt(
        &mut self,
        prompt: Prompt,
        cx: &mut Context<Self>,
    ) -> Result<(), AgentError> {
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
            Some(_) if self.status == AgentStatus::Disconnected => self.request_load(prompt, cx),
            Some(_) => self.deliver(prompt, cx).map_err(|(_, error)| error),
            None => self.request_new(prompt, cx),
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
        cx: &mut Context<Self>,
    ) {
        self.session_id = Some(id);
        self.replace_options(config_options);
        self.error = None;
        self.active_turn = None;
        self.pending_config = steps(&self.model);
        self.set_status(AgentStatus::Idle, cx);
        if !self.configure(cx) {
            self.flush(cx);
        }
    }

    /// `session/load` finished: the history streamed while it ran replaces what
    /// was on screen. A resumed session keeps the model and directory Goose
    /// stored with it.
    pub(crate) fn restore(
        &mut self,
        id: SessionId,
        conversation: Conversation,
        config_options: Vec<SessionConfigOption>,
        cx: &mut Context<Self>,
    ) {
        self.session_id = Some(id);
        self.conversation = conversation;
        self.replace_options(config_options);
        self.error = None;
        self.active_turn = None;
        cx.emit(AgentEvent::ConversationChanged(ConversationChange::Reset));
        self.set_status(AgentStatus::Idle, cx);
        self.flush(cx);
    }

    /// Applies one step of the model configuration. Returns true while a change
    /// is on its way to Goose.
    ///
    /// Which steps exist is decided by the options Goose reported: a session that
    /// offers no provider option cannot have its provider set, and one that
    /// offers no effort simply runs on its own reasoning setting.
    fn configure(&mut self, cx: &mut Context<Self>) -> bool {
        while let Some(step) = self.pending_config.first().cloned() {
            let current = self.current_choice(step.id);
            if current == Some(step.value.as_str()) {
                self.pending_config.remove(0);
                continue;
            }
            if current.is_none() {
                // The session does not offer this option at all.
                self.pending_config.remove(0);
                if step.required {
                    self.refuse_model(
                        AgentError::new(format!(
                            "the agent offers no {} option, so the model configuration cannot be applied",
                            step.id
                        )),
                        cx,
                    );
                    return false;
                }
                continue;
            }
            let sent = self.set_config_option(
                step.id.to_owned(),
                SessionConfigOptionValue::value_id(step.value.clone()),
                cx,
            );
            if sent {
                return true;
            }
            self.pending_config.remove(0);
            if step.required {
                self.refuse_model(
                    AgentError::new(format!(
                        "the agent refused the {} '{}'",
                        step.id, step.value
                    )),
                    cx,
                );
                return false;
            }
        }
        false
    }

    /// The value a reported option is currently set to, by option id.
    fn current_choice(&self, id: &str) -> Option<&str> {
        self.config_views
            .iter()
            .find(|option| option.id == id)
            .map(|option| option.current.as_str())
    }

    /// The model this agent was created on could not be applied. The held prompt
    /// is handed back rather than run on the session's model, and later prompts
    /// are refused until someone chooses a model that works.
    fn refuse_model(&mut self, error: AgentError, cx: &mut Context<Self>) {
        self.pending_config.clear();
        self.model_refused = Some(error.clone());
        self.error = Some(error.clone());
        cx.notify();
        if let Some(prompt) = self.pending_prompt.take() {
            cx.emit(AgentEvent::PromptRejected { prompt, error });
        }
    }

    /// A create or load request failed. The prompt this agent was holding goes
    /// back to the business, so it is never sent into a different session.
    pub(crate) fn abandon(&mut self, error: AgentError, cx: &mut Context<Self>) {
        self.error = Some(error.clone());
        let status = if self.session_id.is_some() {
            AgentStatus::Disconnected
        } else {
            AgentStatus::Ready
        };
        self.set_status(status, cx);
        if let Some(prompt) = self.pending_prompt.take() {
            cx.emit(AgentEvent::PromptRejected { prompt, error });
        }
    }

    /// The connection is gone: the transcript stays readable, but nothing can be
    /// approved or answered. A turn that was running has an unknown result.
    pub(crate) fn disconnect(&mut self, error: Option<AgentError>, cx: &mut Context<Self>) {
        if self.status.is_busy() {
            self.error = Some(AgentError::new(
                "the connection dropped; the answer is unknown",
            ));
        } else if let Some(error) = error {
            self.error = Some(error);
        }
        self.active_turn = None;
        self.set_status(AgentStatus::Disconnected, cx);
    }

    /// Asks the agent to stop the running turn. The agent is not idle until the
    /// agent confirms it, and a second cancel is not sent.
    pub(crate) fn cancel(&mut self, cx: &mut Context<Self>) {
        if self.status != AgentStatus::Prompting {
            return;
        }
        let Some(id) = self.session_id.clone() else {
            return;
        };
        match self.backend.cancel(id) {
            Ok(()) => self.set_status(AgentStatus::Cancelling, cx),
            Err(message) => {
                self.error = Some(AgentError::new(message));
                self.set_status(AgentStatus::Disconnected, cx);
            }
        }
    }

    pub(crate) fn apply(&mut self, update: SessionUpdate, cx: &mut Context<Self>) {
        // The agent's own view of its options wins, so the screen never drifts.
        if let SessionUpdate::ConfigOptionUpdate(update) = &update {
            let options = update.config_options.clone();
            self.replace_options(options);
        }
        for change in self.conversation.apply(update) {
            cx.emit(AgentEvent::ConversationChanged(change));
        }
        cx.notify();
    }

    pub(crate) fn show_error(&mut self, message: String, cx: &mut Context<Self>) {
        self.error = Some(AgentError::new(message));
        cx.notify();
    }

    pub(crate) fn set_config_options(
        &mut self,
        options: Vec<SessionConfigOption>,
        cx: &mut Context<Self>,
    ) {
        self.replace_options(options);
        if self.status == AgentStatus::Configuring {
            self.set_status(AgentStatus::Idle, cx);
        }
        // A change that worked is the way out of a model that did not.
        self.model_refused = None;
        cx.notify();
        if !self.configure(cx) {
            self.flush(cx);
        }
    }

    /// A configuration change was rejected. The step it belonged to is dropped;
    /// a model the caller named is not quietly replaced by the default.
    pub(crate) fn config_failed(&mut self, message: String, cx: &mut Context<Self>) {
        let error = AgentError::new(message);
        self.error = Some(error.clone());
        if self.status == AgentStatus::Configuring {
            self.set_status(AgentStatus::Idle, cx);
        }
        let step = self.pending_config.first().cloned();
        if let Some(step) = step {
            self.pending_config.remove(0);
            if step.required {
                self.refuse_model(
                    AgentError::new(format!(
                        "the agent refused the {} '{}': {error}",
                        step.id, step.value
                    )),
                    cx,
                );
                return;
            }
        }
        cx.notify();
        if !self.configure(cx) {
            self.flush(cx);
        }
    }

    /// Chooses a value by its id; a boolean value arrives as "true"/"false".
    pub(crate) fn set_config_choice(
        &mut self,
        config_id: String,
        value: String,
        cx: &mut Context<Self>,
    ) {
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
        self.set_config_option(config_id, value, cx);
    }

    /// Asks the agent to change one option. The answer arrives as an update, so
    /// the displayed options are never set optimistically.
    pub(crate) fn set_config_option(
        &mut self,
        config_id: String,
        value: SessionConfigOptionValue,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.is_configuring() || self.status != AgentStatus::Idle {
            return false;
        }
        let Some(id) = self.session_id.clone() else {
            return false;
        };
        if let Err(message) = self.backend.set_config_option(id, config_id, value) {
            self.error = Some(AgentError::new(message));
            cx.notify();
            return false;
        }
        // Serialized: the next prompt waits for the agent to answer this change.
        self.set_status(AgentStatus::Configuring, cx);
        true
    }

    /// One turn finished. A late result for a turn that was already replaced
    /// must not touch the newer one.
    pub(crate) fn finish(
        &mut self,
        turn: TurnId,
        result: Result<PromptResponse, Error>,
        cx: &mut Context<Self>,
    ) {
        if self.active_turn != Some(turn) {
            return;
        }
        self.active_turn = None;
        match result {
            Err(error) => self.error = Some(AgentError::new(error.to_string())),
            Ok(response) if response.stop_reason == StopReason::Cancelled => {
                let replied = self
                    .conversation
                    .shared()
                    .last()
                    .is_some_and(|message| message.role != super::conversation::Role::User);
                let change = self.conversation.push_stopped(replied);
                cx.emit(AgentEvent::ConversationChanged(change));
            }
            Ok(_) => {}
        }
        cx.emit(AgentEvent::TurnFinished);
        self.set_status(AgentStatus::Idle, cx);
    }

    fn set_status(&mut self, status: AgentStatus, cx: &mut Context<Self>) {
        if self.status != status {
            self.status = status;
            cx.emit(AgentEvent::StatusChanged(status));
        }
        cx.notify();
    }

    /// Hands the accepted prompt to Goose. On failure the prompt never left, so
    /// it is reported back and the caller keeps it.
    /// Hands the accepted prompt to Goose. On failure the prompt never left, so
    /// it is returned to the caller, who still owns the text.
    fn deliver(
        &mut self,
        prompt: Prompt,
        cx: &mut Context<Self>,
    ) -> Result<(), (Prompt, AgentError)> {
        let Some(id) = self.session_id.clone() else {
            return Err((prompt, AgentError::new("the agent has no session yet")));
        };
        let turn = TurnId::next();
        if let Err(message) = self.backend.prompt(id, turn, prompt.content().to_vec()) {
            let error = AgentError::new(message);
            self.error = Some(error.clone());
            self.set_status(AgentStatus::Disconnected, cx);
            return Err((prompt, error));
        }
        self.active_turn = Some(turn);
        self.error = None;
        let change = self.conversation.push_user_prompt(prompt.content());
        cx.emit(AgentEvent::ConversationChanged(change));
        self.set_status(AgentStatus::Prompting, cx);
        Ok(())
    }

    /// Sends what was held while the session did not exist yet. Nobody is
    /// waiting for the answer here, so a failure is reported as an event.
    fn flush(&mut self, cx: &mut Context<Self>) {
        let Some(prompt) = self.pending_prompt.take() else {
            return;
        };
        if let Err((prompt, error)) = self.deliver(prompt, cx) {
            cx.emit(AgentEvent::PromptRejected { prompt, error });
        }
    }

    fn request_new(&mut self, prompt: Prompt, cx: &mut Context<Self>) -> Result<(), AgentError> {
        self.pending_prompt = Some(prompt);
        // The provider is applied by session/new itself; the model and effort
        // follow once Goose has reported the options it offers.
        let provider = self.model.provider().map(str::to_owned);
        let id = self.id;
        let asked = self.ask_client(cx, move |client, _| client.start_agent(id, provider));
        match asked {
            Some(Ok(())) => {
                self.error = None;
                self.set_status(AgentStatus::Creating, cx);
                Ok(())
            }
            Some(Err(error)) => Err(self.refuse(error, cx)),
            None => Err(self.refuse(AgentError::new("the agent client is gone"), cx)),
        }
    }

    fn request_load(&mut self, prompt: Prompt, cx: &mut Context<Self>) -> Result<(), AgentError> {
        self.pending_prompt = Some(prompt);
        let Some(session) = self.session_id.clone() else {
            return Err(self.refuse(AgentError::new("the agent has no session to resume"), cx));
        };
        let id = self.id;
        let asked = self.ask_client(cx, move |client, _| client.resume_agent(id, session));
        match asked {
            Some(Ok(())) => {
                self.error = None;
                self.set_status(AgentStatus::Loading, cx);
                Ok(())
            }
            Some(Err(error)) => Err(self.refuse(error, cx)),
            None => Err(self.refuse(AgentError::new("the agent client is gone"), cx)),
        }
    }

    /// Reports a prompt that never left through the return value, and leaves the
    /// agent able to retry: the caller still owns the text.
    fn refuse(&mut self, error: AgentError, cx: &mut Context<Self>) -> AgentError {
        self.pending_prompt = None;
        self.error = Some(error.clone());
        self.set_status(AgentStatus::Disconnected, cx);
        error
    }

    fn ask_client<T>(
        &self,
        cx: &mut Context<Self>,
        ask: impl FnOnce(&mut AgentClient, &mut Context<AgentClient>) -> T,
    ) -> Option<T> {
        self.client.update(cx, ask).ok()
    }

    /// Replaces the agent's options and the screen's shape of them together.
    fn replace_options(&mut self, options: Vec<SessionConfigOption>) {
        self.config_options = options;
        self.config_views = Rc::new(views(&self.config_options));
    }
}

/// One configuration option as the interface shows it: a name, the value in
/// effect, and the choices the agent offers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ConfigOptionView {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) current: String,
    pub(crate) choices: Vec<(String, String)>,
}

/// What the composer needs to draw each option. Boolean options become two
/// choices, so the screen needs one kind of control rather than one per ACP shape.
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

#[cfg(test)]
mod tests {
    use crate::agent::acp::TurnId;
    use crate::agent::testing::{
        BackendEvent, Command, ConnectionEvent, SessionEvent, TestClient, fixtures,
    };
    use crate::agent::{Agent, AgentEvent, AgentStatus, ModelConfig, Prompt};
    use agent_client_protocol::schema::v1::{
        PromptResponse, SessionConfigOptionValue, SessionId, StopReason,
    };
    use gpui_kit::{Subscription, TestAppContext};
    use std::cell::RefCell;
    use std::rc::Rc;

    /// Everything one agent reported, in order.
    fn record(
        agent: &Agent,
        cx: &mut TestAppContext,
    ) -> (Rc<RefCell<Vec<AgentEvent>>>, Subscription) {
        let events = Rc::new(RefCell::new(Vec::new()));
        let sink = events.clone();
        let subscription = cx.update(|cx| {
            agent.subscribe(cx, move |event, _| sink.borrow_mut().push(event.clone()))
        });
        (events, subscription)
    }

    fn rejected(events: &Rc<RefCell<Vec<AgentEvent>>>) -> Option<(String, String)> {
        let events = events.borrow();
        events.iter().find_map(|event| match event {
            AgentEvent::PromptRejected { prompt, error } => {
                Some((prompt.text_content(), error.message().to_owned()))
            }
            _ => None,
        })
    }

    fn status(agent: &Agent, cx: &mut TestAppContext) -> AgentStatus {
        cx.update(|cx| agent.status(cx))
    }

    fn session_id(agent: &Agent, cx: &mut TestAppContext) -> Option<SessionId> {
        cx.update(|cx| agent.session_id(cx))
    }

    fn messages(agent: &Agent, cx: &mut TestAppContext) -> usize {
        cx.update(|cx| agent.messages(cx).len())
    }

    #[gpui_kit::test]
    fn an_agent_exists_before_its_session_does(cx: &mut TestAppContext) {
        let agents = TestClient::open(cx);
        let agent = agents.create(cx);
        assert_eq!(status(&agent, cx), AgentStatus::Ready);
        assert!(session_id(&agent, cx).is_none());
        assert!(
            agents.commands.try_recv().is_err(),
            "nothing is spawned yet"
        );
    }

    #[gpui_kit::test]
    fn the_first_prompt_creates_a_session_and_is_sent_when_it_exists(cx: &mut TestAppContext) {
        let agents = TestClient::open(cx);
        let agent = agents.create(cx);
        let (events, _subscription) = record(&agent, cx);

        agents.prompt(&agent, "hello", cx);
        let request = agents.create_request();
        assert_eq!(status(&agent, cx), AgentStatus::Creating);
        assert!(agents.commands.try_recv().is_err(), "the draft waits");

        agents.feed(
            BackendEvent::Session(SessionEvent::Created {
                request,
                id: SessionId::new("one"),
                options: Vec::new(),
            }),
            cx,
        );
        let Command::Prompt {
            session, content, ..
        } = agents.next()
        else {
            panic!("expected a prompt");
        };
        assert_eq!(session, "one");
        assert_eq!(crate::agent::testing::prompt_text(&content), "hello");
        assert_eq!(status(&agent, cx), AgentStatus::Prompting);
        assert_eq!(session_id(&agent, cx), Some(SessionId::new("one")));
        assert_eq!(messages(&agent, cx), 1);
        assert!(
            events
                .borrow()
                .iter()
                .any(|event| matches!(event, AgentEvent::StatusChanged(AgentStatus::Creating)))
        );
    }

    #[gpui_kit::test]
    fn a_prompt_that_could_not_be_delivered_goes_back_to_the_caller(cx: &mut TestAppContext) {
        let agents = TestClient::open(cx);
        let agent = agents.create(cx);
        let (events, _subscription) = record(&agent, cx);

        agents.prompt(&agent, "keep me", cx);
        let request = agents.create_request();
        agents.feed(
            BackendEvent::Session(SessionEvent::CreateFailed {
                request,
                message: "no provider".into(),
            }),
            cx,
        );

        assert_eq!(
            rejected(&events),
            Some(("keep me".to_owned(), "no provider".to_owned()))
        );
        assert_eq!(status(&agent, cx), AgentStatus::Ready);
        assert_eq!(
            cx.update(|cx| agent.error(cx).map(|error| error.message().to_owned())),
            Some("no provider".to_owned())
        );
        assert!(session_id(&agent, cx).is_none());
    }

    #[gpui_kit::test]
    fn a_prompt_the_runtime_never_took_is_returned_to_the_caller(cx: &mut TestAppContext) {
        let agents = TestClient::open(cx);
        let agent = agents.open_session("one", cx);
        let (events, _subscription) = record(&agent, cx);
        // The runtime is gone, so the prompt never reaches the agent.
        agents.commands.close();

        let sent = cx.update(|cx| agent.prompt(Prompt::text("keep me"), cx));
        assert_eq!(
            sent.map_err(|error| error.message().to_owned()),
            Err("Goose is not running".to_owned())
        );
        // The caller still holds the text; nothing is reported twice.
        assert_eq!(rejected(&events), None);
        assert_eq!(status(&agent, cx), AgentStatus::Disconnected);
        assert_eq!(
            messages(&agent, cx),
            0,
            "an undelivered prompt is not a message"
        );
    }
    #[gpui_kit::test]
    fn a_prompt_is_refused_while_the_agent_is_busy(cx: &mut TestAppContext) {
        let agents = TestClient::open(cx);
        let agent = agents.open_session("one", cx);
        agents.prompt(&agent, "first", cx);
        assert!(matches!(agents.next(), Command::Prompt { .. }));

        let sent = cx.update(|cx| agent.prompt(Prompt::text("second"), cx));
        assert!(sent.is_err());
        assert!(agents.commands.try_recv().is_err());
    }

    #[gpui_kit::test]
    fn cancelling_stops_the_turn_once(cx: &mut TestAppContext) {
        let agents = TestClient::open(cx);
        let agent = agents.open_session("one", cx);
        agents.prompt(&agent, "hello", cx);
        assert!(matches!(agents.next(), Command::Prompt { .. }));

        cx.update(|cx| agent.cancel(cx));
        assert_eq!(agents.next(), Command::Cancel("one".into()));
        assert_eq!(status(&agent, cx), AgentStatus::Cancelling);

        // A second cancel is not sent: the agent has not answered the first.
        cx.update(|cx| agent.cancel(cx));
        assert!(agents.commands.try_recv().is_err());
    }

    #[gpui_kit::test]
    fn a_stale_turn_result_does_not_finish_the_current_one(cx: &mut TestAppContext) {
        let agents = TestClient::open(cx);
        let agent = agents.open_session("one", cx);
        agents.prompt(&agent, "hello", cx);
        let Command::Prompt { turn, .. } = agents.next() else {
            panic!("expected a prompt");
        };

        agents.feed(
            BackendEvent::Session(SessionEvent::Finished {
                turn: TurnId::from_after(turn),
                id: SessionId::new("one"),
                result: Ok(PromptResponse::new(StopReason::EndTurn)),
            }),
            cx,
        );
        assert_eq!(status(&agent, cx), AgentStatus::Prompting);

        agents.feed(fixtures::finished("one", turn), cx);
        assert_eq!(status(&agent, cx), AgentStatus::Idle);
    }

    #[gpui_kit::test]
    fn a_disconnected_agent_resumes_its_own_session(cx: &mut TestAppContext) {
        let agents = TestClient::open(cx);
        let agent = agents.open_session("one", cx);
        agents.feed(BackendEvent::Connection(ConnectionEvent::Disconnected), cx);
        assert_eq!(status(&agent, cx), AgentStatus::Disconnected);

        agents.prompt(&agent, "again", cx);
        assert!(matches!(
            agents.next(),
            Command::Load { id, .. } if id == "one"
        ));
        let request = agents.pending(cx);
        agents.feed(
            BackendEvent::Session(SessionEvent::Loaded {
                request,
                id: SessionId::new("one"),
                options: Vec::new(),
            }),
            cx,
        );
        let Command::Prompt {
            session, content, ..
        } = agents.next()
        else {
            panic!("expected a prompt");
        };
        assert_eq!(session, "one");
        assert_eq!(crate::agent::testing::prompt_text(&content), "again");
    }

    #[gpui_kit::test]
    fn observers_are_told_when_the_agent_changes(cx: &mut TestAppContext) {
        let agents = TestClient::open(cx);
        let agent = agents.create(cx);
        let changes = Rc::new(RefCell::new(0));
        let seen = changes.clone();
        let _observe = cx.update(|cx| agent.observe(cx, move |_| *seen.borrow_mut() += 1));

        agents.prompt(&agent, "hello", cx);
        assert!(*changes.borrow() > 0);
    }

    #[gpui_kit::test]
    fn a_prompt_can_carry_more_than_prose(cx: &mut TestAppContext) {
        use agent_client_protocol::schema::v1::{ContentBlock, ResourceLink};

        let agents = TestClient::open(cx);
        let agent = agents.open_session("one", cx);
        let excerpt: ContentBlock = "Document excerpt".to_owned().into();
        let link: ContentBlock =
            ContentBlock::ResourceLink(ResourceLink::new("file:///doc.pdf", "doc.pdf"));
        agents.prompt_blocks(&agent, vec![excerpt, link], cx);

        let Command::Prompt { content, .. } = agents.next() else {
            panic!("expected a prompt");
        };
        assert_eq!(content.len(), 2);
        assert_eq!(messages(&agent, cx), 1);
        assert_eq!(cx.update(|cx| agent.messages(cx)[0].content.len()), 2);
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

    #[gpui_kit::test]
    fn the_model_is_applied_before_the_first_prompt(cx: &mut TestAppContext) {
        let agents = TestClient::open(cx);
        let agent = agents.create_with(model("openai", "gpt-5", Some("high")), cx);
        agents.prompt(&agent, "hello", cx);

        // The provider goes with the session request, so the session never starts
        // on the provider Goose happened to be configured with.
        let Command::New {
            request, provider, ..
        } = agents.next()
        else {
            panic!("expected a create request");
        };
        assert_eq!(provider.as_deref(), Some("openai"));

        // Goose reports the session on the provider's default model.
        agents.feed(
            BackendEvent::Session(SessionEvent::Created {
                request,
                id: SessionId::new("one"),
                options: vec![
                    select("provider", "openai", &["openai"]),
                    select("model", "gpt-5-mini", &["gpt-5", "gpt-5-mini"]),
                    select("thinking_effort", "low", &["low", "high"]),
                ],
            }),
            cx,
        );
        assert_eq!(
            agents.next(),
            Command::SetConfigOption {
                session: "one".into(),
                config_id: "model".into(),
                value: SessionConfigOptionValue::value_id("gpt-5"),
            }
        );
        assert!(agents.commands.try_recv().is_err(), "the prompt waits");
        assert_eq!(status(&agent, cx), AgentStatus::Configuring);

        agents.feed(
            BackendEvent::Session(SessionEvent::ConfigOptions {
                id: SessionId::new("one"),
                options: vec![
                    select("provider", "openai", &["openai"]),
                    select("model", "gpt-5", &["gpt-5", "gpt-5-mini"]),
                    select("thinking_effort", "low", &["low", "high"]),
                ],
            }),
            cx,
        );
        assert_eq!(
            agents.next(),
            Command::SetConfigOption {
                session: "one".into(),
                config_id: "thinking_effort".into(),
                value: SessionConfigOptionValue::value_id("high"),
            }
        );

        agents.feed(
            BackendEvent::Session(SessionEvent::ConfigOptions {
                id: SessionId::new("one"),
                options: vec![
                    select("provider", "openai", &["openai"]),
                    select("model", "gpt-5", &["gpt-5", "gpt-5-mini"]),
                    select("thinking_effort", "high", &["low", "high"]),
                ],
            }),
            cx,
        );
        let Command::Prompt {
            session, content, ..
        } = agents.next()
        else {
            panic!("expected a prompt");
        };
        assert_eq!(session, "one");
        assert_eq!(crate::agent::testing::prompt_text(&content), "hello");
        assert_eq!(status(&agent, cx), AgentStatus::Prompting);
    }

    #[gpui_kit::test]
    fn a_model_the_session_does_not_offer_is_not_replaced_by_the_default(cx: &mut TestAppContext) {
        let agents = TestClient::open(cx);
        let agent = agents.create_with(model("openai", "gpt-5", None), cx);
        let (events, _subscription) = record(&agent, cx);
        agents.prompt(&agent, "keep me", cx);
        let Command::New { request, .. } = agents.next() else {
            panic!("expected a create request");
        };

        // The session offers no `model` option at all.
        agents.feed(
            BackendEvent::Session(SessionEvent::Created {
                request,
                id: SessionId::new("one"),
                options: vec![select("provider", "openai", &["openai"])],
            }),
            cx,
        );
        let (_, error) = rejected(&events).expect("the prompt came back");
        assert!(error.contains("no model option"), "{error}");
        assert!(
            agents.commands.try_recv().is_err(),
            "the prompt must not run on another model"
        );
        assert!(cx.update(|cx| agent.error(cx)).is_some());

        // And it keeps refusing, instead of quietly using the default.
        assert!(
            cx.update(|cx| agent.prompt(Prompt::text("again"), cx))
                .is_err()
        );
    }

    #[gpui_kit::test]
    fn a_rejected_model_is_reported_and_refuses_later_prompts(cx: &mut TestAppContext) {
        let agents = TestClient::open(cx);
        let agent = agents.create_with(model("openai", "gpt-5", None), cx);
        let (events, _subscription) = record(&agent, cx);
        agents.prompt(&agent, "keep me", cx);
        let Command::New { request, .. } = agents.next() else {
            panic!("expected a create request");
        };
        agents.feed(
            BackendEvent::Session(SessionEvent::Created {
                request,
                id: SessionId::new("one"),
                options: vec![
                    select("provider", "openai", &["openai"]),
                    select("model", "gpt-5-mini", &["gpt-5", "gpt-5-mini"]),
                ],
            }),
            cx,
        );
        assert!(matches!(agents.next(), Command::SetConfigOption { .. }));

        agents.feed(
            BackendEvent::Session(SessionEvent::ConfigFailed {
                id: SessionId::new("one"),
                message: "no such model".into(),
            }),
            cx,
        );
        let (_, error) = rejected(&events).expect("the prompt came back");
        assert!(error.contains("no such model"), "{error}");
        assert!(
            cx.update(|cx| agent.prompt(Prompt::text("again"), cx))
                .is_err()
        );
    }

    #[gpui_kit::test]
    fn an_effort_the_agent_does_not_offer_is_left_alone(cx: &mut TestAppContext) {
        let agents = TestClient::open(cx);
        let agent = agents.create_with(model("openai", "gpt-5", Some("high")), cx);
        agents.prompt(&agent, "hello", cx);
        let Command::New { request, .. } = agents.next() else {
            panic!("expected a create request");
        };
        // Neither the model nor the effort needs changing, and no effort option
        // is offered anyway.
        agents.feed(
            BackendEvent::Session(SessionEvent::Created {
                request,
                id: SessionId::new("one"),
                options: vec![
                    select("provider", "openai", &["openai"]),
                    select("model", "gpt-5", &["gpt-5", "gpt-5-mini"]),
                ],
            }),
            cx,
        );
        let Command::Prompt { session, .. } = agents.next() else {
            panic!("expected a prompt");
        };
        assert_eq!(session, "one");
        assert!(cx.update(|cx| agent.error(cx)).is_none());
    }

    #[gpui_kit::test]
    fn a_resumed_agent_keeps_the_model_the_session_stored(cx: &mut TestAppContext) {
        let agents = TestClient::open(cx);
        let agent = agents.open_session_with(
            "one",
            vec![
                select("provider", "google", &["openai", "google"]),
                select("model", "gemini", &["gemini"]),
            ],
            cx,
        );
        agents.prompt(&agent, "hello", cx);
        let Command::Prompt { session, .. } = agents.next() else {
            panic!("expected a prompt, not a configuration change");
        };
        assert_eq!(session, "one");
        assert_eq!(status(&agent, cx), AgentStatus::Prompting);
    }
}
