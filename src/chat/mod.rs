//! Chat business logic: which session the window is showing, the first prompt
//! and the composer draft around it.
//!
//! Chat owns no transcript and no ACP lifecycle. It selects a [`Session`] from
//! the shared [`Sessions`] collection, and keeps only what is specific to chat.

use crate::general::permission::Permissions;
use crate::general::session::{Message, Session, SessionState, Sessions, SessionsEvent};
use agent_client_protocol::schema::v1::SessionId;
use gpui_kit::*;
use std::rc::Rc;

/// Draft changes the screen applies after accepting or failing a prompt.
pub(crate) enum ChatEffect {
    ClearDraft,
    RestoreDraft(String),
}

pub(crate) struct Chat {
    sessions: Entity<Sessions>,
    permissions: Entity<Permissions>,
    active: Option<Entity<Session>>,
    pending_prompt: Option<String>,
    _session: Option<Subscription>,
}

impl Chat {
    pub(crate) fn new(
        sessions: Entity<Sessions>,
        permissions: Entity<Permissions>,
        _cx: &mut Context<Self>,
    ) -> Self {
        Self {
            sessions,
            permissions,
            active: None,
            pending_prompt: None,
            _session: None,
        }
    }

    pub(crate) fn send(&mut self, text: String, cx: &mut Context<Self>) -> Vec<ChatEffect> {
        if !self.state(cx).is_ready() || text.trim().is_empty() || self.configuring(cx) {
            return vec![];
        }
        let mut effects = vec![ChatEffect::ClearDraft];
        if let Some(session) = self.live_session(cx) {
            if !session.update(cx, |session, cx| session.prompt(text.clone(), cx)) {
                effects.push(ChatEffect::RestoreDraft(text));
            }
        } else {
            // Hold the draft until a session can answer. A connection that dropped
            // resumes the session the user was in instead of starting another one;
            // the agent may already have run part of the lost turn.
            self.pending_prompt = Some(text);
            let resume = self
                .active
                .as_ref()
                .map(|session| session.read(cx).id().clone());
            let result = match resume {
                Some(id) => self.sessions.update(cx, |sessions, _| sessions.load(id)),
                None => self.sessions.update(cx, |sessions, _| sessions.create()),
            };
            if result.is_err() {
                effects.extend(self.restore_draft());
            }
        }
        cx.notify();
        effects
    }

    /// Stops the running turn. Every entry point goes through here, so the permission
    /// queue for that session is dropped exactly once.
    pub(crate) fn cancel(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.active.clone() else {
            return;
        };
        let id = session.read(cx).id().to_string();
        session.update(cx, |session, cx| session.cancel(cx));
        self.permissions.update(cx, |permissions, cx| {
            permissions.cancel_for_session(&id, cx)
        });
        cx.notify();
    }

    pub(crate) fn new_conversation(&mut self, cx: &mut Context<Self>) {
        if !self.state(cx).is_ready() {
            return;
        }
        if self
            .sessions
            .update(cx, |sessions, _| sessions.create())
            .is_ok()
        {
            cx.notify();
        }
    }

    /// Model, thinking effort and whatever else the agent offers for this session.
    pub(crate) fn config_options(
        &self,
        cx: &App,
    ) -> Vec<crate::general::session::ConfigOptionView> {
        self.active
            .as_ref()
            .map(|session| session.read(cx).config_option_views())
            .unwrap_or_default()
    }

    pub(crate) fn set_config_choice(
        &mut self,
        config_id: String,
        value: String,
        cx: &mut Context<Self>,
    ) {
        // Config changes and prompts are serialized: nothing is changed while a
        // turn runs, and a prompt waits while a change is in flight.
        if self.state(cx) != SessionState::Idle {
            return;
        }
        if let Some(session) = self.active.clone() {
            session.update(cx, |session, cx| {
                session.set_config_choice(config_id, value, cx);
            });
        }
        cx.notify();
    }

    pub(crate) fn show_error(&mut self, message: String, cx: &mut Context<Self>) {
        if let Some(session) = self.active.clone() {
            session.update(cx, |session, cx| session.show_error(message, cx));
        }
        cx.notify();
    }

    pub(crate) fn load_conversation(&mut self, id: SessionId, cx: &mut Context<Self>) {
        if self
            .sessions
            .update(cx, |sessions, _| sessions.load(id))
            .is_ok()
        {
            cx.notify();
        }
    }

    /// Applies what the shared session infrastructure reported.
    pub(crate) fn receive(
        &mut self,
        event: SessionsEvent,
        cx: &mut Context<Self>,
    ) -> Vec<ChatEffect> {
        let mut effects = Vec::new();
        match event {
            SessionsEvent::Opened(session) => {
                self.adopt(session.clone(), cx);
                // The text typed before the session existed is sent now.
                if let Some(text) = self.pending_prompt.take()
                    && !session.update(cx, |session, cx| session.prompt(text.clone(), cx))
                {
                    effects.push(ChatEffect::RestoreDraft(text));
                }
            }
            SessionsEvent::CreateFailed | SessionsEvent::Disconnected => {
                effects.extend(self.restore_draft());
            }
            // A failed load leaves the previous session and transcript alone. A prompt
            // waiting for it comes back, so a later Ctrl+N cannot send it into a
            // different session.
            SessionsEvent::LoadFailed => effects.extend(self.restore_draft()),
            // Permissions are queued by the module that owns them.
            SessionsEvent::Permission(_) => {}
            // The session picker shows listings, not Chat.
            SessionsEvent::Listed { .. } | SessionsEvent::ListFailed(_) => {}
        }
        cx.notify();
        effects
    }

    fn adopt(&mut self, session: Entity<Session>, cx: &mut Context<Self>) {
        self._session = Some(cx.observe(&session, |_, _, cx| cx.notify()));
        self.active = Some(session);
    }

    fn restore_draft(&mut self) -> Vec<ChatEffect> {
        self.pending_prompt
            .take()
            .map(ChatEffect::RestoreDraft)
            .into_iter()
            .collect()
    }

    /// The session that can still answer. A disconnected one keeps its
    /// transcript on screen but is replaced on the next prompt.
    fn live_session(&self, cx: &App) -> Option<Entity<Session>> {
        self.active
            .clone()
            .filter(|session| !session.read(cx).is_disconnected())
    }

    /// The session this screen shows, if any. It may be disconnected and kept for
    /// its transcript.
    pub(crate) fn active_session(&self) -> Option<Entity<Session>> {
        self.active.clone()
    }

    /// True while a config change is on its way to the agent.
    pub(crate) fn configuring(&self, cx: &App) -> bool {
        self.active
            .as_ref()
            .is_some_and(|session| session.read(cx).is_configuring())
    }

    pub(crate) fn messages(&self, cx: &App) -> Rc<Vec<Message>> {
        self.active
            .as_ref()
            .map(|session| session.read(cx).conversation().shared())
            .unwrap_or_default()
    }

    pub(crate) fn state(&self, cx: &App) -> SessionState {
        let sessions = self.sessions.read(cx);
        if sessions.is_creating() {
            return SessionState::CreatingSession;
        }
        if sessions.is_loading() {
            return SessionState::LoadingSession;
        }
        match &self.active {
            Some(session) => session.read(cx).state(),
            None if sessions.is_disconnected() => SessionState::Disconnected,
            None => SessionState::Idle,
        }
    }

    pub(crate) fn id<'a>(&'a self, cx: &'a App) -> Option<&'a SessionId> {
        self.active.as_ref().map(|session| session.read(cx).id())
    }

    pub(crate) fn error<'a>(&'a self, cx: &'a App) -> Option<&'a str> {
        let session = self
            .active
            .as_ref()
            .and_then(|session| session.read(cx).error());
        session.or_else(|| self.sessions.read(cx).error())
    }
}

#[cfg(test)]
mod tests {
    use crate::chat::{Chat, ChatEffect};
    use crate::general::acp::{
        Backend, BackendEvent, Command, ConnectionEvent, RequestId, SessionEvent,
    };
    use crate::general::permission::Permissions;
    use crate::general::session::{SessionState, Sessions};
    use agent_client_protocol::schema::v1::SessionId;
    use gpui_kit::{AppContext, Entity, TestAppContext};

    struct Harness {
        sessions: Entity<Sessions>,
        chat: Entity<Chat>,
        commands: async_channel::Receiver<Command>,
    }

    fn open(cx: &mut TestAppContext) -> Harness {
        let (tx, commands) = async_channel::unbounded();
        let backend = Backend::from_sender(tx);
        let sessions = cx.new(|_| Sessions::new(backend));
        let permissions = cx.new(|_| Permissions::new());
        let chat = cx.new(|cx| Chat::new(sessions.clone(), permissions, cx));
        Harness {
            sessions,
            chat,
            commands,
        }
    }

    impl Harness {
        /// Feeds one backend event through the shared sessions, the way the root
        /// screen does, and returns the draft effects Chat reported.
        fn feed(&self, event: BackendEvent, cx: &mut TestAppContext) -> Vec<ChatEffect> {
            let notices = self
                .sessions
                .update(cx, |sessions, cx| sessions.receive(event, cx));
            self.chat.update(cx, |chat, cx| {
                let mut effects = Vec::new();
                for notice in notices {
                    effects.extend(chat.receive(notice, cx));
                }
                effects
            })
        }

        fn open_session(&self, id: &str, cx: &mut TestAppContext) -> Vec<ChatEffect> {
            let request = self.sessions.update(cx, |sessions, _| {
                sessions
                    .load(SessionId::new(id.to_owned()))
                    .expect("the backend channel is open");
                sessions.pending_request()
            });
            // The command itself is not what this test is about.
            let _ = self.commands.try_recv();
            self.feed(
                BackendEvent::Session(SessionEvent::Loaded {
                    request,
                    id: SessionId::new(id.to_owned()),
                    options: Vec::new(),
                }),
                cx,
            )
        }

        /// Reads the create request the way a second window would have to.
        fn create_request(&self) -> RequestId {
            match self.commands.try_recv().expect("a create request") {
                Command::New { request } => request,
                other => panic!("expected a create request, got {other:?}"),
            }
        }

        fn send(&self, text: &str, cx: &mut TestAppContext) -> Vec<ChatEffect> {
            self.chat.update(cx, |chat, cx| chat.send(text.into(), cx))
        }

        fn state(&self, cx: &mut TestAppContext) -> SessionState {
            self.chat.read_with(cx, |chat, cx| chat.state(cx))
        }

        fn messages(&self, cx: &mut TestAppContext) -> usize {
            self.chat.read_with(cx, |chat, cx| chat.messages(cx).len())
        }
    }

    fn restored(effects: &[ChatEffect]) -> Option<&str> {
        effects.iter().find_map(|effect| match effect {
            ChatEffect::RestoreDraft(text) => Some(text.as_str()),
            ChatEffect::ClearDraft => None,
        })
    }

    #[gpui_kit::test]
    fn first_prompt_waits_for_the_session(cx: &mut TestAppContext) {
        let harness = open(cx);
        assert!(matches!(
            harness.send("hello", cx).as_slice(),
            [ChatEffect::ClearDraft]
        ));
        harness.create_request();
        assert_eq!(harness.state(cx), SessionState::CreatingSession);

        harness.open_session("one", cx);
        let Command::Prompt { session, text, .. } = harness.commands.try_recv().unwrap() else {
            panic!("expected a prompt");
        };
        assert_eq!(session, "one");
        assert_eq!(text, "hello");
        assert_eq!(harness.state(cx), SessionState::Prompting);
        assert_eq!(harness.messages(cx), 1);
    }

    #[gpui_kit::test]
    fn a_dropped_connection_returns_the_waiting_draft(cx: &mut TestAppContext) {
        let harness = open(cx);
        harness.send("keep me", cx);
        harness.create_request();

        let effects = harness.feed(BackendEvent::Connection(ConnectionEvent::Disconnected), cx);
        assert_eq!(restored(&effects), Some("keep me"));
        assert_eq!(harness.state(cx), SessionState::Disconnected);
    }

    #[gpui_kit::test]
    fn a_failed_create_returns_the_draft(cx: &mut TestAppContext) {
        let harness = open(cx);
        harness.send("keep me", cx);
        let request = harness.create_request();

        let effects = harness.feed(
            BackendEvent::Session(SessionEvent::CreateFailed {
                request,
                message: "no provider".into(),
            }),
            cx,
        );
        assert_eq!(restored(&effects), Some("keep me"));
    }

    #[gpui_kit::test]
    fn a_create_for_another_request_is_ignored(cx: &mut TestAppContext) {
        let harness = open(cx);
        harness.send("keep me", cx);
        harness.create_request();

        let effects = harness.feed(
            BackendEvent::Session(SessionEvent::CreateFailed {
                request: RequestId::new(9999),
                message: "stale".into(),
            }),
            cx,
        );
        assert!(effects.is_empty());
        assert_eq!(harness.state(cx), SessionState::CreatingSession);
    }

    #[gpui_kit::test]
    fn a_failed_delivery_restores_the_accepted_text(cx: &mut TestAppContext) {
        let harness = open(cx);
        harness.open_session("one", cx);
        // The backend channel is gone, so the prompt never reaches the agent.
        harness.commands.close();

        let effects = harness.send("keep me", cx);
        assert!(matches!(
            effects.as_slice(),
            [ChatEffect::ClearDraft, ChatEffect::RestoreDraft(text)] if text == "keep me"
        ));
        assert_eq!(harness.messages(cx), 0);
    }

    #[gpui_kit::test]
    fn a_stale_turn_result_does_not_finish_the_current_one(cx: &mut TestAppContext) {
        let harness = open(cx);
        harness.open_session("one", cx);
        harness.send("hello", cx);
        assert_eq!(harness.state(cx), SessionState::Prompting);
        let Command::Prompt { turn, .. } = harness.commands.try_recv().unwrap() else {
            panic!("expected a prompt");
        };

        // A result for a turn this session no longer runs is ignored.
        harness.feed(
            BackendEvent::Session(SessionEvent::Finished {
                turn: crate::general::acp::TurnId::from_after(turn),
                id: SessionId::new("one"),
                result: Ok(agent_client_protocol::schema::v1::PromptResponse::new(
                    agent_client_protocol::schema::v1::StopReason::EndTurn,
                )),
            }),
            cx,
        );
        assert_eq!(harness.state(cx), SessionState::Prompting);
    }

    #[gpui_kit::test]
    fn a_disconnected_session_is_resumed_rather_than_replaced(cx: &mut TestAppContext) {
        let harness = open(cx);
        harness.open_session("one", cx);
        harness.feed(BackendEvent::Connection(ConnectionEvent::Disconnected), cx);
        assert_eq!(harness.state(cx), SessionState::Disconnected);

        // The transcript stays on screen and the same session is loaded again:
        // the agent may already have run part of the lost turn.
        harness.send("again", cx);
        assert!(matches!(
            harness.commands.try_recv().unwrap(),
            Command::Load { id, .. } if id == "one"
        ));
        assert_eq!(harness.state(cx), SessionState::LoadingSession);
    }
}
