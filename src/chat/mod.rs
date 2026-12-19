//! Chat business logic: the agent the window is showing, the model a new
//! conversation starts on, and the composer draft around it.
//!
//! Chat owns no transcript and no session lifecycle. It may hold an [`Agent`] and
//! a copy of its published snapshot; a blank conversation has no agent until its
//! first prompt is sent, so the window can open without waiting on the backend.


#[cfg(test)]
pub(crate) mod api_tests;
pub(crate) mod client;
pub(crate) mod model;
pub(crate) mod options;
pub(crate) mod permission;
pub(crate) mod session;
#[cfg(test)]
pub(crate) mod session_and_capabilities;
pub(crate) mod submission;
#[cfg(test)]
pub(crate) mod testing;
pub(crate) mod transcript;
pub(crate) mod update;

pub use agent_client_protocol::v1::schema;
pub use client::{AgentClient, Launch};
pub use model::ModelConfig;
pub use permission::{PermissionId, PermissionView};
pub use session::{Agent, AgentError, AgentSnapshot, AgentStatus};
pub use submission::Submission;
#[cfg(test)]
pub use transcript::MessageId;
pub use transcript::{Message, MessageContent, Role, TranscriptChange};
pub use update::AgentUpdate;

use crate::chat::schema::{
    SessionConfigId, SessionConfigKind, SessionConfigOption, SessionConfigOptionValue,
    SessionConfigSelectOptions,
};
use gpui_kit::*;
use std::rc::Rc;
use std::sync::Arc;

/// What Chat reports after the fact: a prompt that never reached the agent goes
/// back to the composer, and a transcript change names the one message a screen
/// has to touch.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ChatEvent {
    RestoreDraft(String),
    Transcript(TranscriptChange),
}

impl EventEmitter<ChatEvent> for Chat {}

pub(crate) struct Chat {
    client: AgentClient,
    agent: Option<Agent>,
    /// The model the next conversation starts on when the agent reports no
    /// options of its own: what `model.json` said.
    model: ModelConfig,
    /// The agent's latest published state, kept here so a view reads it
    /// synchronously. A blank conversation has none.
    update: Option<Arc<AgentUpdate>>,
    /// How many rejections this chat has already given back, so the same one is
    /// not restored twice.
    rejections: u64,
    /// Why the last picked session could not be shown.
    load_error: Option<AgentError>,
    /// True while a picked session is on its way; the previous one stays shown.
    loading: bool,
    /// True while the first prompt is creating the agent.
    creating: bool,
    _watch: Option<Task<()>>,
    _loading: Option<Task<()>>,
}

impl Chat {
    pub(crate) fn new(client: AgentClient, model: ModelConfig, _cx: &mut Context<Self>) -> Self {
        Self {
            client,
            agent: None,
            model,
            update: None,
            rejections: 0,
            load_error: None,
            loading: false,
            creating: false,
            _watch: None,
            _loading: None,
        }
    }

    /// Accepts the draft and sends it. A blank conversation creates its agent
    /// asynchronously; an agent that will not take the prompt says so, and the
    /// text comes back.
    pub(crate) fn send(&mut self, text: String, cx: &mut Context<Self>) -> bool {
        if !matches!(self.state(), AgentStatus::Idle | AgentStatus::Disconnected)
            || text.trim().is_empty()
            || self.configuring()
        {
            return false;
        }
        self.load_error = None;
        let existing = self.agent.clone();
        if existing.is_none() {
            self.creating = true;
            cx.notify();
        }
        let client = self.client.clone();
        let model = self.next_model();
        let chat = cx.weak_entity();
        cx.spawn(async move |_, cx| {
            let agent = match existing {
                Some(agent) => agent,
                None => match client.create_with(model).await {
                    Ok(agent) => {
                        let Some(chat) = chat.upgrade() else {
                            let _ = agent.close().await;
                            return;
                        };
                        let adopted = agent.clone();
                        chat.update(cx, |chat, cx| {
                            chat.creating = false;
                            chat.adopt(adopted, cx);
                        });
                        agent
                    }
                    Err(error) => {
                        if let Some(chat) = chat.upgrade() {
                            chat.update(cx, |chat, cx| {
                                chat.creating = false;
                                chat.load_error = Some(error);
                                cx.emit(ChatEvent::RestoreDraft(text));
                                cx.notify();
                            });
                        }
                        return;
                    }
                },
            };
            if agent.submit(text.clone()).await.is_err()
                && let Some(chat) = chat.upgrade()
            {
                chat.update(cx, |_, cx| cx.emit(ChatEvent::RestoreDraft(text)));
            }
        })
        .detach();
        true
    }

    /// Stops the running turn. The agent drops the permission requests that
    /// belong to its session, so Escape and the composer's Stop agree.
    pub(crate) fn cancel(&mut self, cx: &mut Context<Self>) {
        let Some(agent) = self.agent.clone() else {
            return;
        };
        cx.spawn(async move |_, _| {
            let _ = agent.cancel().await;
        })
        .detach();
        cx.notify();
    }

    /// A new blank conversation on the model the agent is set to.
    pub(crate) fn new_conversation(&mut self, cx: &mut Context<Self>) {
        if matches!(
            self.state(),
            AgentStatus::Executing | AgentStatus::Cancelling
        ) {
            return;
        }
        self.model = self.next_model();
        self.agent = None;
        self.update = None;
        self.rejections = 0;
        self.load_error = None;
        self.loading = false;
        self.creating = false;
        self._watch = None;
        self._loading = None;
        cx.emit(ChatEvent::Transcript(TranscriptChange::Reset));
        cx.notify();
    }

    /// Shows a stored session. It keeps the model and directory Goose saved with
    /// it, and replaces what is shown only once its history is there.
    pub(crate) fn load_conversation(&mut self, session: String, cx: &mut Context<Self>) {
        if !self.state().is_ready() {
            return;
        }
        self.loading = true;
        let client = self.client.clone();
        let chat = cx.weak_entity();
        self._loading = Some(cx.spawn(async move |_, cx| {
            let opened = cx
                .background_spawn(async move { client.open(session).await })
                .await;
            if let Some(chat) = chat.upgrade() {
                chat.update(cx, |chat, cx| {
                    chat.loading = false;
                    match opened {
                        Ok(agent) => {
                            chat.load_error = None;
                            chat.adopt(agent, cx);
                        }
                        Err(error) => {
                            chat.load_error = Some(error);
                            cx.notify();
                        }
                    }
                });
            }
        }));
        cx.notify();
    }

    /// Model, thinking effort and whatever else the agent offers for this session.
    pub(crate) fn config_options(&self) -> Rc<Vec<ConfigOption>> {
        Rc::new(
            self.update
                .as_ref()
                .map_or_else(Vec::new, |update| options(&update.agent.config_options())),
        )
    }

    pub(crate) fn set_config_choice(
        &mut self,
        config_id: String,
        value: String,
        cx: &mut Context<Self>,
    ) {
        // Config changes and prompts are serialized: nothing is changed while a
        // turn runs, and a prompt waits while a change is in flight.
        if self.state() != AgentStatus::Idle {
            return;
        }
        let Some(agent) = self.agent.clone() else {
            return;
        };
        // What the next conversation starts on follows the agent once it confirms
        // the choice, not before: the snapshot is the only source of truth.
        let option = self.update.as_ref().and_then(|update| {
            update
                .agent
                .config_options()
                .iter()
                .find(|option| option.id.to_string() == config_id)
                .cloned()
        });
        let value = match option.as_ref().map(|option| &option.kind) {
            Some(SessionConfigKind::Boolean(_)) => {
                SessionConfigOptionValue::boolean(value == "true")
            }
            _ => SessionConfigOptionValue::value_id(value),
        };
        let id = SessionConfigId::new(config_id);
        cx.spawn(async move |_, _| {
            let _ = agent.set_config_option(id, value).await;
        })
        .detach();
        cx.notify();
    }

    /// The transcript as the agent published it. Shared, so a screen that only
    /// reads it costs nothing; there is no copy per frame.
    pub(crate) fn messages(&self) -> Arc<Vec<Arc<Message>>> {
        self.update
            .as_ref()
            .map(|update| update.messages())
            .unwrap_or_default()
    }

    pub(crate) fn agent(&self) -> Option<Agent> {
        self.agent.clone()
    }

    pub(crate) fn state(&self) -> AgentStatus {
        if self.loading || self.creating {
            return AgentStatus::Loading;
        }
        self.update
            .as_ref()
            .map_or(AgentStatus::Idle, |update| update.agent.status())
    }

    #[cfg(test)]
    pub(crate) fn id(&self) -> Option<crate::chat::schema::SessionId> {
        self.agent.as_ref().map(|agent| agent.session_id().clone())
    }

    pub(crate) fn error(&self) -> Option<AgentError> {
        self.load_error.clone().or_else(|| {
            self.update
                .as_ref()
                .and_then(|update| update.agent.error().cloned())
        })
    }

    /// True while a config change is on its way to the agent.
    pub(crate) fn configuring(&self) -> bool {
        self.update
            .as_ref()
            .is_some_and(|update| update.agent.is_configuring())
    }

    /// What a conversation created now would run on: the agent's confirmed
    /// choices when it reports them, otherwise the model Wings started with.
    fn next_model(&self) -> ModelConfig {
        let choice = |id: &str| {
            self.update
                .as_ref()
                .and_then(|update| current(&update.agent.config_options(), id))
                .filter(|current| !current.is_empty())
        };
        ModelConfig {
            provider_id: choice("provider").unwrap_or_else(|| self.model.provider_id.clone()),
            model_id: choice("model").unwrap_or_else(|| self.model.model_id.clone()),
            thinking_effort: choice("thinking_effort")
                .or_else(|| self.model.thinking_effort.clone()),
        }
    }

    fn adopt(&mut self, agent: Agent, cx: &mut Context<Self>) {
        let update = agent.current();
        self.rejections = update.agent.rejections();
        self.update = Some(update);
        self._watch = Some(Self::follow_updates(&agent, cx));
        self.agent = Some(agent);
        // The new agent's transcript replaces the old one wholesale; nothing of
        // the previous conversation can be applied to it.
        cx.emit(ChatEvent::Transcript(TranscriptChange::Reset));
        cx.notify();
    }

    /// Keeps the agent's latest state and forwards the transcript changes a
    /// screen applies one message at a time. A revision that does not follow the
    /// previous one means the runtime coalesced updates, so the screen rebuilds
    /// from the snapshot instead of applying a partial change.
    fn follow_updates(agent: &Agent, cx: &mut Context<Self>) -> Task<()> {
        let chat = cx.weak_entity();
        let mut watch = agent.watch();
        watch.mark_changed();
        cx.spawn(async move |_, cx| {
            loop {
                let Some((receiver, update)) =
                    cx.background_spawn(crate::follow::next_value(watch)).await
                else {
                    return;
                };
                watch = receiver;
                let Some(chat) = chat.upgrade() else {
                    return;
                };
                chat.update(cx, |chat, cx| {
                    let previous = chat.update.as_ref().map_or(0, |update| update.revision);
                    let contiguous = update.follows(previous);
                    let transcript_changed = chat
                        .update
                        .as_ref()
                        .is_none_or(|old| !Arc::ptr_eq(&old.transcript, &update.transcript));
                    let restored = update.agent.rejections() > chat.rejections;
                    let changes = if !transcript_changed {
                        Vec::new()
                    } else if contiguous {
                        update.changes.transcript.clone()
                    } else {
                        vec![TranscriptChange::Reset]
                    };
                    chat.update = Some(update);
                    for change in changes {
                        cx.emit(ChatEvent::Transcript(change));
                    }
                    cx.notify();
                    // A prompt that never left comes back to the composer. The
                    // snapshot carries it even if a revision was skipped.
                    if restored
                        && let Some(rejection) = chat
                            .update
                            .as_ref()
                            .and_then(|update| update.agent.rejection())
                    {
                        chat.rejections = chat
                            .update
                            .as_ref()
                            .map_or(chat.rejections, |update| update.agent.rejections());
                        cx.emit(ChatEvent::RestoreDraft(rejection.submission.input_text()));
                    }
                });
            }
        })
    }
}

/// One configuration option as the composer shows it: a name, the value in
/// effect, and the choices the agent offers. This is presentation, so it lives
/// with the composer rather than with the agent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ConfigOption {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) current: String,
    pub(crate) choices: Vec<(String, String)>,
}

fn options(config_options: &[SessionConfigOption]) -> Vec<ConfigOption> {
    config_options
        .iter()
        .map(|option| {
            let (current, choices) = match &option.kind {
                SessionConfigKind::Select(select) => {
                    let values = match &select.options {
                        SessionConfigSelectOptions::Ungrouped(options) => options.clone(),
                        SessionConfigSelectOptions::Grouped(groups) => groups
                            .iter()
                            .flat_map(|group| group.options.iter().cloned())
                            .collect(),
                        _ => Vec::new(),
                    };
                    (
                        select.current_value.to_string(),
                        values
                            .into_iter()
                            .map(|value| (value.value.to_string(), value.name))
                            .collect(),
                    )
                }
                SessionConfigKind::Boolean(boolean) => (
                    boolean.current_value.to_string(),
                    vec![
                        ("true".to_owned(), "On".to_owned()),
                        ("false".to_owned(), "Off".to_owned()),
                    ],
                ),
                _ => (String::new(), Vec::new()),
            };
            ConfigOption {
                id: option.id.to_string(),
                name: option.name.clone(),
                current,
                choices,
            }
        })
        .collect()
}

/// The value an option is currently set to, by option id.
fn current(config_options: &[SessionConfigOption], id: &str) -> Option<String> {
    config_options
        .iter()
        .find(|option| option.id.to_string() == id)
        .and_then(|option| match &option.kind {
            SessionConfigKind::Select(select) => Some(select.current_value.to_string()),
            SessionConfigKind::Boolean(boolean) => Some(boolean.current_value.to_string()),
            _ => None,
        })
}
