//! Chat business logic: the agent the window is showing and the composer draft
//! around it.
//!
//! Chat owns no transcript and no ACP lifecycle. It holds an [`Agent`] and keeps
//! only what is specific to chat: which agent the window shows, when the draft is
//! cleared, and when a rejected prompt goes back into the composer.

use crate::agent::{
    Agent, AgentError, AgentEvent, AgentStatus, ConfigOptionView, Message, ModelConfig, Prompt,
};
use agent_client_protocol::schema::v1::SessionId;
use gpui_kit::*;
use std::rc::Rc;

/// Draft changes the screen applies after accepting or failing a prompt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ChatEffect {
    ClearDraft,
    RestoreDraft(String),
}

/// What Chat reports after the fact: a prompt that never reached the agent goes
/// back to the composer, keeping whatever was typed in the meantime.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ChatEvent {
    RestoreDraft(String),
}

impl EventEmitter<ChatEvent> for Chat {}

pub(crate) struct Chat {
    agent: Agent,
    /// The model the next conversation is created on: what `model.json` says,
    /// updated when someone chooses another model in the composer.
    model: ModelConfig,
    /// The agent a picker asked for. It is shown only once its history has
    /// loaded, so a failed load leaves the current conversation on screen.
    loading: Option<Agent>,
    _events: Subscription,
    _observe: Subscription,
    _loading: Option<Subscription>,
}

impl Chat {
    pub(crate) fn new(agent: Agent, model: ModelConfig, cx: &mut Context<Self>) -> Self {
        let events = Self::follow(&agent, cx);
        let observe = Self::repaint(&agent, cx);
        Self {
            agent,
            model,
            loading: None,
            _events: events,
            _observe: observe,
            _loading: None,
        }
    }

    pub(crate) fn send(&mut self, text: String, cx: &mut Context<Self>) -> Vec<ChatEffect> {
        if !self.state(cx).is_ready() || text.trim().is_empty() || self.configuring(cx) {
            return vec![];
        }
        match self.agent.prompt(Prompt::text(text.clone()), cx) {
            Ok(()) => vec![ChatEffect::ClearDraft],
            Err(_) => vec![ChatEffect::ClearDraft, ChatEffect::RestoreDraft(text)],
        }
    }

    /// Stops the running turn. The agent drops the permission requests that
    /// belong to its session, so Escape and the composer's Stop agree.
    pub(crate) fn cancel(&mut self, cx: &mut Context<Self>) {
        self.agent.cancel(cx);
        cx.notify();
    }

    /// A new conversation on the model this chat is set to.
    pub(crate) fn new_conversation(&mut self, cx: &mut Context<Self>) {
        if !self.state(cx).is_ready() {
            return;
        }
        let client = self.agent.client();
        let model = self.model.clone();
        let agent = client.update(cx, |client, cx| client.create(model, cx));
        self.adopt(agent, cx);
    }

    /// Shows a stored session. It keeps the model and directory Goose saved with
    /// it, so no model is passed here.
    pub(crate) fn load_conversation(&mut self, id: SessionId, cx: &mut Context<Self>) {
        let client = self.agent.client();
        let agent = client.update(cx, |client, cx| client.open(id, cx));
        // The session is already on screen; nothing has to be loaded.
        if agent.state() == self.agent.state() {
            self.adopt(agent, cx);
            return;
        }
        // A picked session replaces what is shown only once its history is
        // there, so a failed load never empties the transcript.
        let state = agent.state();
        self._loading = Some(cx.observe(&state, |this, _, cx| this.settle(cx)));
        self.loading = Some(agent);
        cx.notify();
    }

    /// Model, thinking effort and whatever else the agent offers for this session.
    pub(crate) fn config_options(&self, cx: &App) -> Rc<Vec<ConfigOptionView>> {
        self.agent.config_options(cx)
    }

    pub(crate) fn set_config_choice(
        &mut self,
        config_id: String,
        value: String,
        cx: &mut Context<Self>,
    ) {
        // Config changes and prompts are serialized: nothing is changed while a
        // turn runs, and a prompt waits while a change is in flight.
        if self.state(cx) != AgentStatus::Idle {
            return;
        }
        // A choice made here is what the next conversation starts on too.
        match config_id.as_str() {
            "provider" => self.model.provider_id = value.clone(),
            "model" => self.model.model_id = value.clone(),
            "thinking_effort" => self.model.thinking_effort = Some(value.clone()),
            _ => {}
        }
        self.agent.set_config_choice(config_id, value, cx);
        cx.notify();
    }

    pub(crate) fn show_error(&mut self, message: String, cx: &mut Context<Self>) {
        self.agent.show_error(message, cx);
        cx.notify();
    }

    pub(crate) fn messages(&self, cx: &App) -> Rc<Vec<Message>> {
        self.agent.messages(cx)
    }

    pub(crate) fn state(&self, cx: &App) -> AgentStatus {
        match &self.loading {
            Some(_) => AgentStatus::Loading,
            None => self.agent.status(cx),
        }
    }

    pub(crate) fn id(&self, cx: &App) -> Option<SessionId> {
        self.agent.session_id(cx)
    }

    pub(crate) fn error(&self, cx: &App) -> Option<AgentError> {
        self.agent.error(cx)
    }

    /// True while a config change is on its way to the agent.
    pub(crate) fn configuring(&self, cx: &App) -> bool {
        self.agent.is_configuring(cx)
    }

    /// The agent this screen shows, so a view can follow its transcript.
    pub(crate) fn active(&self) -> &Agent {
        &self.agent
    }

    fn adopt(&mut self, agent: Agent, cx: &mut Context<Self>) {
        self._events = Self::follow(&agent, cx);
        self._observe = Self::repaint(&agent, cx);
        self.agent = agent;
        cx.notify();
    }
    /// Takes the picked agent over once its history is there, and leaves the
    /// current conversation alone when the load fails.
    fn settle(&mut self, cx: &mut Context<Self>) {
        let Some(loading) = self.loading.clone() else {
            return;
        };
        match loading.status(cx) {
            // Still on its way: keep showing the session that is already there.
            AgentStatus::Loading | AgentStatus::Creating => {}
            // A session that arrived is shown; one that failed leaves the
            // previous conversation alone.
            _ if loading.session_id(cx).is_some() => {
                self.loading = None;
                self._loading = None;
                self.adopt(loading, cx);
            }
            _ => {
                self.loading = None;
                self._loading = None;
                cx.notify();
            }
        }
    }

    /// Turns the one event Chat acts on into a draft effect.
    fn follow(agent: &Agent, cx: &mut Context<Self>) -> Subscription {
        let chat = cx.entity().downgrade();
        agent.subscribe(cx, move |event, cx| {
            let AgentEvent::PromptRejected { prompt, .. } = event else {
                return;
            };
            if let Some(chat) = chat.upgrade() {
                chat.update(cx, |_, cx| {
                    cx.emit(ChatEvent::RestoreDraft(prompt.text_content()))
                });
            }
        })
    }

    /// Repaints whenever the agent changes: status, error and options are drawn
    /// from the agent, so every change is a reason to draw again.
    fn repaint(agent: &Agent, cx: &mut Context<Self>) -> Subscription {
        let chat = cx.entity().downgrade();
        agent.observe(cx, move |cx| {
            if let Some(chat) = chat.upgrade() {
                chat.update(cx, |_, cx| cx.notify());
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{Chat, ChatEffect, ChatEvent};
    use crate::agent::testing::{BackendEvent, Command, SessionEvent, TestClient};
    use crate::agent::{AgentStatus, ModelConfig};
    use agent_client_protocol::schema::v1::SessionId;
    use gpui_kit::{AppContext, TestAppContext};
    use std::cell::RefCell;
    use std::rc::Rc;

    fn model() -> ModelConfig {
        ModelConfig {
            provider_id: "openai".into(),
            model_id: "gpt-5".into(),
            thinking_effort: None,
        }
    }

    #[gpui_kit::test]
    fn a_conversation_starts_on_the_model_the_chat_holds(cx: &mut TestAppContext) {
        let agents = TestClient::open(cx);
        let agent = agents.create_with(model(), cx);
        let chat = cx.new(|cx| Chat::new(agent, model(), cx));

        chat.update(cx, |chat, cx| chat.send("hello".into(), cx));
        // The provider goes with the session request; the model follows it.
        assert!(matches!(
            agents.next(),
            Command::New { provider: Some(provider), .. } if provider == "openai"
        ));
    }

    #[gpui_kit::test]
    fn a_model_chosen_here_is_what_the_next_conversation_starts_on(cx: &mut TestAppContext) {
        let agents = TestClient::open(cx);
        let agent = agents.open_session("one", cx);
        let chat = cx.new(|cx| Chat::new(agent, ModelConfig::default(), cx));

        chat.update(cx, |chat, cx| {
            chat.set_config_choice("provider".into(), "openai".into(), cx)
        });
        assert!(matches!(agents.next(), Command::SetConfigOption { .. }));
        // The change completes, so the chat is idle again.
        agents.feed(
            BackendEvent::Session(SessionEvent::ConfigOptions {
                id: SessionId::new("one"),
                options: Vec::new(),
            }),
            cx,
        );

        chat.update(cx, |chat, cx| chat.new_conversation(cx));
        chat.update(cx, |chat, cx| chat.send("hello".into(), cx));
        assert!(matches!(
            agents.next(),
            Command::New { provider: Some(provider), .. } if provider == "openai"
        ));
    }

    fn open(cx: &mut TestAppContext) -> (TestClient, gpui_kit::Entity<Chat>) {
        let agents = TestClient::open(cx);
        let agent = agents.create(cx);
        let chat = cx.new(|cx| Chat::new(agent, ModelConfig::default(), cx));
        (agents, chat)
    }

    #[gpui_kit::test]
    fn an_empty_draft_is_not_accepted(cx: &mut TestAppContext) {
        let (_agents, chat) = open(cx);
        let effects = chat.update(cx, |chat, cx| chat.send("   ".into(), cx));
        assert!(effects.is_empty());
    }

    #[gpui_kit::test]
    fn the_first_prompt_is_cleared_and_held_until_the_session_exists(cx: &mut TestAppContext) {
        let (agents, chat) = open(cx);
        let effects = chat.update(cx, |chat, cx| chat.send("hello".into(), cx));
        assert_eq!(effects, vec![ChatEffect::ClearDraft]);
        assert_eq!(
            chat.read_with(cx, |chat, cx| chat.state(cx)),
            AgentStatus::Creating
        );

        let request = agents.create_request();
        agents.feed(
            BackendEvent::Session(SessionEvent::Created {
                request,
                id: agent_client_protocol::schema::v1::SessionId::new("one"),
                options: Vec::new(),
            }),
            cx,
        );
        let Command::Prompt { content, .. } = agents.next() else {
            panic!("expected a prompt");
        };
        assert_eq!(crate::agent::testing::prompt_text(&content), "hello");
        assert_eq!(chat.read_with(cx, |chat, cx| chat.messages(cx).len()), 1);
    }

    #[gpui_kit::test]
    fn a_prompt_the_agent_never_received_goes_back_to_the_composer(cx: &mut TestAppContext) {
        let (agents, chat) = open(cx);
        let restored = Rc::new(RefCell::new(None));
        let sink = restored.clone();
        let _subscription = cx.update(|cx| {
            cx.subscribe(&chat, move |_, event: &ChatEvent, _| {
                let ChatEvent::RestoreDraft(text) = event;
                *sink.borrow_mut() = Some(text.clone());
            })
        });

        chat.update(cx, |chat, cx| chat.send("keep me".into(), cx));
        let request = agents.create_request();
        agents.feed(
            BackendEvent::Session(SessionEvent::CreateFailed {
                request,
                message: "no provider".into(),
            }),
            cx,
        );
        assert_eq!(restored.borrow().as_deref(), Some("keep me"));
        assert!(chat.read_with(cx, |chat, cx| chat.error(cx)).is_some());
        assert_eq!(
            chat.read_with(cx, |chat, cx| chat.state(cx)),
            AgentStatus::Ready
        );
    }

    #[gpui_kit::test]
    fn a_new_conversation_starts_empty_without_asking_the_agent(cx: &mut TestAppContext) {
        let agents = TestClient::open(cx);
        let agent = agents.open_session("one", cx);
        let chat = cx.new(|cx| Chat::new(agent, ModelConfig::default(), cx));

        chat.update(cx, |chat, cx| chat.new_conversation(cx));
        assert!(chat.read_with(cx, |chat, cx| chat.id(cx)).is_none());
        assert_eq!(
            chat.read_with(cx, |chat, cx| chat.state(cx)),
            AgentStatus::Ready
        );
        assert!(
            agents.commands.try_recv().is_err(),
            "a session is only requested by a prompt"
        );
    }

    #[gpui_kit::test]
    fn a_failed_delivery_restores_the_accepted_text(cx: &mut TestAppContext) {
        let agents = TestClient::open(cx);
        let agent = agents.open_session("one", cx);
        let chat = cx.new(|cx| Chat::new(agent, ModelConfig::default(), cx));
        // The backend channel is gone, so the prompt never reaches the agent.
        agents.commands.close();

        let effects = chat.update(cx, |chat, cx| chat.send("keep me".into(), cx));
        assert_eq!(
            effects,
            vec![
                ChatEffect::ClearDraft,
                ChatEffect::RestoreDraft("keep me".into())
            ]
        );
        assert_eq!(chat.read_with(cx, |chat, cx| chat.messages(cx).len()), 0);
        assert_eq!(
            chat.read_with(cx, |chat, cx| chat.state(cx)),
            AgentStatus::Disconnected
        );
    }

    #[gpui_kit::test]
    fn a_busy_agent_refuses_a_second_prompt(cx: &mut TestAppContext) {
        let agents = TestClient::open(cx);
        let agent = agents.open_session("one", cx);
        let chat = cx.new(|cx| Chat::new(agent, ModelConfig::default(), cx));

        chat.update(cx, |chat, cx| chat.send("first".into(), cx));
        assert!(matches!(agents.next(), Command::Prompt { .. }));
        let effects = chat.update(cx, |chat, cx| chat.send("second".into(), cx));
        assert!(effects.is_empty());
        assert!(agents.commands.try_recv().is_err());
    }

    #[gpui_kit::test]
    fn cancelling_goes_through_the_agent(cx: &mut TestAppContext) {
        let agents = TestClient::open(cx);
        let agent = agents.open_session("one", cx);
        let chat = cx.new(|cx| Chat::new(agent.clone(), ModelConfig::default(), cx));

        chat.update(cx, |chat, cx| chat.send("hello".into(), cx));
        assert!(matches!(agents.next(), Command::Prompt { .. }));
        chat.update(cx, |chat, cx| chat.cancel(cx));
        assert_eq!(agents.next(), Command::Cancel("one".into()));
        assert_eq!(cx.update(|cx| agent.status(cx)), AgentStatus::Cancelling);
    }
}
