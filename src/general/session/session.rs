//! One session that Goose has confirmed: its transcript and turn state.
//!
//! A `Session` exists only after Goose reports a session id, so the id is not
//! optional. Connection state belongs to the ACP backend; creating and loading
//! a session belong to [`super::Sessions`].

use super::conversation::{Conversation, ConversationChange};
use crate::general::acp::{Backend, TurnId};
use agent_client_protocol::Error;
use agent_client_protocol::schema::v1::{
    PromptResponse, SessionConfigKind, SessionConfigOption, SessionConfigOptionValue,
    SessionConfigSelectOptions, SessionId, SessionUpdate, StopReason,
};
use gpui_kit::{Context, EventEmitter};
use std::rc::Rc;

/// Connection and turn state, as the interface reports it.
///
/// `CreatingSession` and `LoadingSession` describe a session that does not exist
/// yet; they are reported by [`super::Sessions`], never stored here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SessionState {
    Disconnected,
    Idle,
    CreatingSession,
    LoadingSession,
    Prompting,
    /// Cancel was sent; the agent has not confirmed the turn ended yet.
    Cancelling,
}

impl SessionState {
    pub(crate) fn is_busy(self) -> bool {
        matches!(self, Self::Prompting | Self::Cancelling)
    }

    pub(crate) fn is_cancelling(self) -> bool {
        self == Self::Cancelling
    }

    /// The composer accepts a prompt only when no operation is already running.
    pub(crate) fn is_ready(self) -> bool {
        matches!(self, Self::Idle | Self::Disconnected)
    }
}

impl EventEmitter<ConversationChange> for Session {}

pub(crate) struct Session {
    id: SessionId,
    backend: Backend,
    conversation: Conversation,
    state: SessionState,
    error: Option<String>,
    active_turn: Option<TurnId>,
    config_options: Vec<SessionConfigOption>,
    /// The screen's shape of the options, rebuilt only when they change.
    config_views: Rc<Vec<ConfigOptionView>>,
    /// A config change is on its way to the agent; prompts wait for it.
    configuring: bool,
}

impl Session {
    pub(crate) fn with_conversation(
        id: SessionId,
        backend: Backend,
        conversation: Conversation,
        config_options: Vec<SessionConfigOption>,
    ) -> Self {
        let config_views = Rc::new(views(&config_options));
        Self {
            id,
            backend,
            conversation,
            state: SessionState::Idle,
            error: None,
            active_turn: None,
            config_options,
            config_views,
            configuring: false,
        }
    }

    pub(crate) fn id(&self) -> &SessionId {
        &self.id
    }

    pub(crate) fn state(&self) -> SessionState {
        self.state
    }

    pub(crate) fn is_disconnected(&self) -> bool {
        self.state == SessionState::Disconnected
    }

    pub(crate) fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub(crate) fn conversation(&self) -> &Conversation {
        &self.conversation
    }

    /// One message by position, so a screen can update only what changed.
    pub(crate) fn message(&self, index: usize) -> Option<&super::conversation::Message> {
        self.conversation.message(index)
    }

    /// Sends a prompt and records it. `false` means the request never reached
    /// the agent, so the caller must keep the text.
    pub(crate) fn prompt(&mut self, text: String, cx: &mut Context<Self>) -> bool {
        let turn = TurnId::next();
        if let Err(error) = self.backend.prompt(self.id.clone(), turn, text.clone()) {
            self.state = SessionState::Disconnected;
            self.error = Some(error);
            cx.notify();
            return false;
        }
        self.active_turn = Some(turn);
        cx.emit(self.conversation.push_user(text));
        self.state = SessionState::Prompting;
        cx.notify();
        true
    }

    /// Asks the agent to stop the running turn. The session is not idle until the
    /// agent confirms it, and a second cancel is not sent.
    pub(crate) fn cancel(&mut self, cx: &mut Context<Self>) {
        if self.state != SessionState::Prompting {
            return;
        }
        match self.backend.cancel(self.id.clone()) {
            Ok(()) => self.state = SessionState::Cancelling,
            Err(error) => {
                self.error = Some(error);
                self.state = SessionState::Disconnected;
            }
        }
        cx.notify();
    }

    pub(crate) fn apply(&mut self, update: SessionUpdate, cx: &mut Context<Self>) {
        // The agent's own view of its options wins, so the screen never drifts.
        if let SessionUpdate::ConfigOptionUpdate(update) = &update {
            let options = update.config_options.clone();
            self.replace_options(options);
        }
        for change in self.conversation.apply(update) {
            cx.emit(change);
        }
        cx.notify();
    }

    pub(crate) fn show_error(&mut self, message: String, cx: &mut Context<Self>) {
        self.error = Some(message);
        cx.notify();
    }

    pub(crate) fn set_config_options(
        &mut self,
        options: Vec<SessionConfigOption>,
        cx: &mut Context<Self>,
    ) {
        self.replace_options(options);
        self.configuring = false;
        cx.notify();
    }

    /// The options as the composer shows them.
    pub(crate) fn config_option_views(&self) -> Rc<Vec<ConfigOptionView>> {
        self.config_views.clone()
    }

    /// Chooses a value by its id; a boolean value arrives as "true"/"false".
    pub(crate) fn set_config_choice(
        &mut self,
        config_id: String,
        value: String,
        cx: &mut Context<Self>,
    ) -> bool {
        let option = self
            .config_options
            .iter()
            .find(|option| option.id.to_string() == config_id);
        let value = match option.map(|option| &option.kind) {
            Some(SessionConfigKind::Boolean(_)) => {
                SessionConfigOptionValue::boolean(value == "true")
            }
            _ => SessionConfigOptionValue::value_id(value.clone()),
        };
        self.set_config_option(config_id, value, cx)
    }

    /// Replaces the agent's options and the screen's shape of them together.
    fn replace_options(&mut self, options: Vec<SessionConfigOption>) {
        self.config_options = options;
        self.config_views = Rc::new(views(&self.config_options));
    }

    /// Asks the agent to change one option. The answer arrives as an update, so
    /// the displayed options are never set optimistically.
    pub(crate) fn set_config_option(
        &mut self,
        config_id: String,
        value: SessionConfigOptionValue,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.configuring || self.state != SessionState::Idle {
            return false;
        }
        if let Err(error) = self
            .backend
            .set_config_option(self.id.clone(), config_id, value)
        {
            self.error = Some(error);
            cx.notify();
            return false;
        }
        // Serialized: the next prompt waits for the agent to answer this change.
        self.configuring = true;
        cx.notify();
        true
    }

    pub(crate) fn is_configuring(&self) -> bool {
        self.configuring
    }

    /// Takes over a reloaded session: the transcript and options the agent just
    /// reported replace what was there, and the session can answer again.
    pub(crate) fn restore(
        &mut self,
        conversation: Conversation,
        config_options: Vec<SessionConfigOption>,
        cx: &mut Context<Self>,
    ) {
        self.conversation = conversation;
        self.replace_options(config_options);
        self.state = SessionState::Idle;
        self.error = None;
        self.active_turn = None;
        self.configuring = false;
        cx.emit(ConversationChange::Reset);
        cx.notify();
    }

    pub(crate) fn config_failed(&mut self, message: String, cx: &mut Context<Self>) {
        self.error = Some(message);
        self.configuring = false;
        cx.notify();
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
        self.state = SessionState::Idle;
        match result {
            Err(error) => self.error = Some(error.to_string()),
            Ok(response) if response.stop_reason == StopReason::Cancelled => {
                let replied = self
                    .conversation
                    .shared()
                    .last()
                    .is_some_and(|message| message.role != super::conversation::Role::User);
                cx.emit(self.conversation.push_stopped(replied));
            }
            Ok(_) => {}
        }
        cx.notify();
    }

    /// The connection is gone: the transcript stays readable, but the session
    /// can no longer answer.
    pub(crate) fn disconnect(&mut self, cx: &mut Context<Self>) {
        self.active_turn = None;
        self.configuring = false;
        self.state = SessionState::Disconnected;
        cx.notify();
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
