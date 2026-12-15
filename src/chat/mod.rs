//! Chat business logic: the agent the window is showing, the model a new
//! conversation starts on, and the composer draft around it.
//!
//! Chat owns no transcript and no session lifecycle. It holds an [`Agent`] and a
//! copy of its published snapshot, so a view can read the state synchronously,
//! and it turns agent events into the two things only chat cares about: a cleared
//! draft and a prompt that has to come back.

use gpui_kit::*;
use std::rc::Rc;
use std::sync::Arc;
use wings_agent::{
    Agent, AgentClient, AgentError, AgentStatus, AgentUpdate, Message, ModelConfig, SessionId,
    Submission, TranscriptChange,
};

/// Draft changes the screen applies after accepting or failing a prompt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ChatEffect {
    ClearDraft,
}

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
    agent: Agent,
    /// The model the next conversation starts on when the agent reports no
    /// options of its own: what `model.json` said.
    model: ModelConfig,
    /// The agent's latest published state, kept here so a view reads it
    /// synchronously.
    update: Arc<AgentUpdate>,
    /// How many rejections this chat has already given back, so the same one is
    /// not restored twice.
    rejections: u64,
    /// Why the last picked session could not be shown.
    load_error: Option<AgentError>,
    /// True while a picked session is on its way; the previous one stays shown.
    loading: bool,
    _watch: Task<()>,
    _loading: Option<Task<()>>,
}

impl Chat {
    pub(crate) fn new(
        client: AgentClient,
        agent: Agent,
        model: ModelConfig,
        cx: &mut Context<Self>,
    ) -> Self {
        let update = agent.current();
        let rejections = update.agent.rejections();
        let watch = Self::follow_updates(&agent, cx);
        Self {
            client,
            agent,
            model,
            update,
            rejections,
            load_error: None,
            loading: false,
            _watch: watch,
            _loading: None,
        }
    }

    /// Accepts the draft and sends it. An agent that will not take it says so
    /// right away, and the text comes back.
    pub(crate) fn send(&mut self, text: String, cx: &mut Context<Self>) -> Vec<ChatEffect> {
        if !self.state().is_ready() || text.trim().is_empty() || self.configuring() {
            return vec![];
        }
        let agent = self.agent.clone();
        let submission = Submission::text(text.clone());
        let chat = cx.weak_entity();
        cx.spawn(async move |_, cx| {
            if agent.submit(submission).await.is_err()
                && let Some(chat) = chat.upgrade()
            {
                chat.update(cx, |_, cx| cx.emit(ChatEvent::RestoreDraft(text)));
            }
        })
        .detach();
        vec![ChatEffect::ClearDraft]
    }

    /// Stops the running turn. The agent drops the permission requests that
    /// belong to its session, so Escape and the composer's Stop agree.
    pub(crate) fn cancel(&mut self, cx: &mut Context<Self>) {
        let agent = self.agent.clone();
        cx.spawn(async move |_, _| {
            let _ = agent.cancel().await;
        })
        .detach();
        cx.notify();
    }

    /// A new conversation on the model the agent is set to.
    pub(crate) fn new_conversation(&mut self, cx: &mut Context<Self>) {
        if !self.state().is_ready() {
            return;
        }
        let client = self.client.clone();
        let model = self.next_model();
        let chat = cx.weak_entity();
        cx.spawn(async move |_, cx| {
            let Ok(agent) = client.create(model).await else {
                return;
            };
            if let Some(chat) = chat.upgrade() {
                chat.update(cx, |chat, cx| chat.adopt(agent, cx));
            }
        })
        .detach();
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
            // The load happens on the agent runtime, and the wait for it on a
            // background task, so no channel wakes this window from another thread.
            let opened = cx
                .background_spawn(async move { client.open(session).await })
                .await;
            let agent = match opened {
                Ok(agent) => agent,
                Err(error) => {
                    let _ = chat.update(cx, |chat, cx| {
                        chat.loading = false;
                        chat.load_error = Some(error);
                        cx.notify();
                    });
                    return;
                }
            };
            let (agent, loaded) = cx
                .background_spawn(async move {
                    let mut watch = agent.watch();
                    while !watch.borrow().agent.status().is_ready() {
                        if watch.changed().await.is_err() {
                            break;
                        }
                    }
                    let loaded = watch.borrow().agent.status() == AgentStatus::Idle;
                    (agent, loaded)
                })
                .await;
            if let Some(chat) = chat.upgrade() {
                chat.update(cx, |chat, cx| {
                    chat.loading = false;
                    // Only a session that arrived replaces what is shown: a failed
                    // load leaves the previous conversation alone, with its error.
                    if loaded {
                        chat.load_error = None;
                        chat.adopt(agent, cx);
                    } else {
                        chat.load_error = Some(AgentError::new(
                            agent
                                .snapshot()
                                .error()
                                .map(|error| error.message().to_owned())
                                .unwrap_or_else(|| "the session could not be loaded".to_owned()),
                        ));
                        cx.notify();
                    }
                });
            }
        }));
        cx.notify();
    }

    /// Model, thinking effort and whatever else the agent offers for this session.
    pub(crate) fn config_options(&self) -> Rc<Vec<ConfigOption>> {
        Rc::new(options(&self.update.agent.config_options()))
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
        // What the next conversation starts on follows the agent once it confirms
        // the choice, not before: the snapshot is the only source of truth.
        let agent = self.agent.clone();
        cx.spawn(async move |_, _| {
            let _ = agent.set_config_choice(config_id, value).await;
        })
        .detach();
        cx.notify();
    }

    /// The transcript as the agent published it. Shared, so a screen that only
    /// reads it costs nothing; there is no copy per frame.
    pub(crate) fn messages(&self) -> Arc<Vec<Message>> {
        self.update.messages()
    }

    pub(crate) fn agent(&self) -> Agent {
        self.agent.clone()
    }

    pub(crate) fn state(&self) -> AgentStatus {
        if self.loading {
            return AgentStatus::Loading;
        }
        self.update.agent.status()
    }

    pub(crate) fn id(&self) -> Option<SessionId> {
        self.update.agent.session_id().cloned()
    }

    pub(crate) fn error(&self) -> Option<AgentError> {
        self.load_error
            .clone()
            .or_else(|| self.update.agent.error().cloned())
    }

    /// True while a config change is on its way to the agent.
    pub(crate) fn configuring(&self) -> bool {
        self.update.agent.is_configuring()
    }

    /// What a conversation created now would run on: the agent's confirmed
    /// choices when it reports them, otherwise the model Wings started with.
    fn next_model(&self) -> ModelConfig {
        let choice = |id: &str| {
            current(&self.update.agent.config_options(), id).filter(|current| !current.is_empty())
        };
        ModelConfig {
            provider_id: choice("provider").unwrap_or_else(|| self.model.provider_id.clone()),
            model_id: choice("model").unwrap_or_else(|| self.model.model_id.clone()),
            thinking_effort: choice("thinking_effort")
                .or_else(|| self.model.thinking_effort.clone()),
        }
    }

    fn adopt(&mut self, agent: Agent, cx: &mut Context<Self>) {
        self.update = agent.current();
        self.rejections = self.update.agent.rejections();
        self._watch = Self::follow_updates(&agent, cx);
        self.agent = agent;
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
                    let contiguous = update.follows(chat.update.revision);
                    let transcript_changed =
                        !Arc::ptr_eq(&chat.update.transcript, &update.transcript);
                    let restored = update.agent.rejections() > chat.rejections;
                    let changes = if !transcript_changed {
                        Vec::new()
                    } else if contiguous {
                        update.changes.transcript.clone()
                    } else {
                        vec![TranscriptChange::Reset]
                    };
                    chat.update = update;
                    for change in changes {
                        cx.emit(ChatEvent::Transcript(change));
                    }
                    cx.notify();
                    // A prompt that never left comes back to the composer. The
                    // snapshot carries it even if a revision was skipped.
                    if restored && let Some(rejection) = chat.update.agent.rejection() {
                        chat.rejections = chat.update.agent.rejections();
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

/// Boolean options become two choices, so the composer needs one kind of control
/// rather than one per ACP shape.
fn options(config_options: &[wings_agent::ConfigOption]) -> Vec<ConfigOption> {
    config_options
        .iter()
        .map(|option| ConfigOption {
            id: option.id.clone(),
            name: option.name.clone(),
            current: option.current_value().unwrap_or_default(),
            choices: option.choices(),
        })
        .collect()
}

/// The value an option is currently set to, by option id.
fn current(config_options: &[wings_agent::ConfigOption], id: &str) -> Option<String> {
    config_options
        .iter()
        .find(|option| option.id == id)
        .and_then(|option| option.current_value())
}
