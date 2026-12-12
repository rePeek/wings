//! Chat business logic: the agent the window is showing, the model a new
//! conversation starts on, and the composer draft around it.
//!
//! Chat owns no transcript and no session lifecycle. It holds an [`Agent`] and a
//! copy of its published snapshot, so a view can read the state synchronously,
//! and it turns agent events into the two things only chat cares about: a cleared
//! draft and a prompt that has to come back.

use gpui_kit::*;
use std::rc::Rc;
use wings_agent::{
    Agent, AgentClient, AgentError, AgentEvent, AgentSnapshot, AgentStatus, ConfigOptionView,
    Message, ModelConfig, Prompt,
};

/// Draft changes the screen applies after accepting or failing a prompt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ChatEffect {
    ClearDraft,
}

/// What Chat reports after the fact: a prompt that never reached the agent goes
/// back to the composer, keeping whatever was typed in the meantime.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ChatEvent {
    RestoreDraft(String),
}

impl EventEmitter<ChatEvent> for Chat {}

pub(crate) struct Chat {
    client: AgentClient,
    agent: Agent,
    /// The model the next conversation is created on: what `model.json` says,
    /// updated when someone chooses another model in the composer.
    model: ModelConfig,
    /// The agent's published state, kept here so a view reads it synchronously.
    snapshot: AgentSnapshot,
    /// True while a picked session is on its way; the previous one stays shown.
    loading: bool,
    _events: Task<()>,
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
        let snapshot = agent.snapshot();
        let events = Self::follow_events(&agent, cx);
        let watch = Self::follow_snapshot(&agent, cx);
        Self {
            client,
            agent,
            model,
            snapshot,
            loading: false,
            _events: events,
            _watch: watch,
            _loading: None,
        }
    }

    /// Accepts the draft and sends it. The agent reports a prompt it could not
    /// deliver through [`ChatEvent::RestoreDraft`], so the text comes back.
    pub(crate) fn send(&mut self, text: String, cx: &mut Context<Self>) -> Vec<ChatEffect> {
        if !self.state().is_ready() || text.trim().is_empty() || self.configuring() {
            return vec![];
        }
        let agent = self.agent.clone();
        let prompt = Prompt::text(text.clone());
        let chat = cx.weak_entity();
        cx.spawn(async move |_, cx| {
            if agent.prompt(prompt).await.is_err()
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

    /// A new conversation on the model this chat is set to.
    pub(crate) fn new_conversation(&mut self, cx: &mut Context<Self>) {
        if !self.state().is_ready() {
            return;
        }
        let client = self.client.clone();
        let model = self.model.clone();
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
        self.loading = true;
        let client = self.client.clone();
        let chat = cx.weak_entity();
        self._loading = Some(cx.spawn(async move |_, cx| {
            // The load happens on the agent runtime, and the wait for it on a
            // background task, so no channel wakes this window from another thread.
            let opened = cx
                .background_spawn(async move { client.open(session).await })
                .await;
            let Ok(agent) = opened else {
                let _ = chat.update(cx, |chat, cx| {
                    chat.loading = false;
                    cx.notify();
                });
                return;
            };
            let (agent, loaded) = cx
                .background_spawn(async move {
                    let mut watch = agent.watch();
                    while !watch.borrow().status.is_ready() {
                        if watch.changed().await.is_err() {
                            break;
                        }
                    }
                    let loaded = watch.borrow().status == AgentStatus::Idle;
                    (agent, loaded)
                })
                .await;
            if let Some(chat) = chat.upgrade() {
                chat.update(cx, |chat, cx| {
                    chat.loading = false;
                    // Only a session that arrived replaces what is shown: a failed
                    // load leaves the previous conversation alone.
                    if loaded {
                        chat.adopt(agent, cx);
                    } else {
                        cx.notify();
                    }
                });
            }
        }));
        cx.notify();
    }

    /// Model, thinking effort and whatever else the agent offers for this session.
    pub(crate) fn config_options(&self) -> Rc<Vec<ConfigOptionView>> {
        Rc::new(self.snapshot.config_options().as_ref().clone())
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
        // A choice made here is what the next conversation starts on too.
        match config_id.as_str() {
            "provider" => self.model.provider_id = value.clone(),
            "model" => self.model.model_id = value.clone(),
            "thinking_effort" => self.model.thinking_effort = Some(value.clone()),
            _ => {}
        }
        let agent = self.agent.clone();
        cx.spawn(async move |_, _| {
            let _ = agent.set_config_choice(config_id, value).await;
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn show_error(&mut self, message: String, cx: &mut Context<Self>) {
        let agent = self.agent.clone();
        cx.spawn(async move |_, _| agent.show_error(message).await)
            .detach();
        cx.notify();
    }

    pub(crate) fn messages(&self) -> Rc<Vec<Message>> {
        Rc::new(self.snapshot.messages().as_ref().clone())
    }

    pub(crate) fn state(&self) -> AgentStatus {
        if self.loading {
            return AgentStatus::Loading;
        }
        self.snapshot.status
    }

    pub(crate) fn id(&self) -> Option<String> {
        self.snapshot.session_id.clone()
    }

    pub(crate) fn error(&self) -> Option<AgentError> {
        self.snapshot.error.clone()
    }

    /// True while a config change is on its way to the agent.
    pub(crate) fn configuring(&self) -> bool {
        self.snapshot.is_configuring()
    }

    fn adopt(&mut self, agent: Agent, cx: &mut Context<Self>) {
        self.snapshot = agent.snapshot();
        self._events = Self::follow_events(&agent, cx);
        self._watch = Self::follow_snapshot(&agent, cx);
        self.agent = agent;
        cx.notify();
    }

    /// Turns the one event Chat acts on into a draft effect.
    fn follow_events(agent: &Agent, cx: &mut Context<Self>) -> Task<()> {
        let chat = cx.weak_entity();
        let mut events = agent.subscribe();
        cx.spawn(async move |_, cx| {
            loop {
                let Some((receiver, event)) = cx
                    .background_spawn(crate::follow::next_agent_event(events))
                    .await
                else {
                    return;
                };
                events = receiver;
                let AgentEvent::PromptRejected { prompt, .. } = event else {
                    continue;
                };
                let Some(chat) = chat.upgrade() else {
                    return;
                };
                let text = prompt.text_content();
                chat.update(cx, |_, cx| cx.emit(ChatEvent::RestoreDraft(text)));
            }
        })
    }

    /// Keeps the snapshot current, so every change repaints the screen.
    fn follow_snapshot(agent: &Agent, cx: &mut Context<Self>) -> Task<()> {
        let chat = cx.weak_entity();
        let mut watch = agent.watch();
        cx.spawn(async move |_, cx| {
            loop {
                let Some((receiver, snapshot)) =
                    cx.background_spawn(crate::follow::next_value(watch)).await
                else {
                    return;
                };
                watch = receiver;
                let Some(chat) = chat.upgrade() else {
                    return;
                };
                chat.update(cx, |chat, cx| {
                    chat.snapshot = snapshot;
                    cx.notify();
                });
            }
        })
    }
}
