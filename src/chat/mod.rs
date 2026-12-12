//! Chat business logic: which session the window is showing, the first prompt
//! and the composer draft around it.
//!
//! Chat owns no transcript and no ACP lifecycle. It selects a [`Session`] from
//! the shared [`Sessions`] collection, and keeps only what is specific to chat.

use crate::general::acp::PendingPermission;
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
    active: Option<Entity<Session>>,
    pending_prompt: Option<String>,
    _session: Option<Subscription>,
}

impl Chat {
    pub(crate) fn new(sessions: Entity<Sessions>, _cx: &mut Context<Self>) -> Self {
        Self {
            sessions,
            active: None,
            pending_prompt: None,
            _session: None,
        }
    }

    pub(crate) fn send(&mut self, text: String, cx: &mut Context<Self>) -> Vec<ChatEffect> {
        if !self.state(cx).is_ready() || text.trim().is_empty() {
            return vec![];
        }
        let mut effects = vec![ChatEffect::ClearDraft];
        if let Some(session) = self.live_session(cx) {
            if !session.update(cx, |session, cx| session.prompt(text.clone(), cx)) {
                effects.push(ChatEffect::RestoreDraft(text));
            }
        } else {
            // No session yet: hold the draft until Goose confirms one.
            self.pending_prompt = Some(text);
            if self
                .sessions
                .update(cx, |sessions, _| sessions.create())
                .is_err()
            {
                effects.extend(self.restore_draft());
            }
        }
        cx.notify();
        effects
    }

    pub(crate) fn cancel(&mut self, cx: &mut Context<Self>) {
        if let Some(session) = self.active.clone() {
            session.update(cx, |session, cx| session.cancel(cx));
        }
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

    #[expect(dead_code, reason = "Session picker removed; ACP loading retained")]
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
            // A failed load leaves the previous session and transcript alone.
            SessionsEvent::LoadFailed => {}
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

    pub(crate) fn permission<'a>(&'a self, cx: &'a App) -> Option<&'a PendingPermission> {
        self.active
            .as_ref()
            .and_then(|session| session.read(cx).permission())
    }

    pub(crate) fn resolve_permission(&mut self, selection: Option<String>, cx: &mut Context<Self>) {
        if let Some(session) = self.active.clone() {
            session.update(cx, |session, cx| session.resolve_permission(selection, cx));
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use crate::chat::{Chat, ChatEffect};
    use crate::general::acp::{
        Backend, BackendEvent, Command, ConnectionEvent, RequestId, SessionEvent, TurnId,
    };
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
        let chat = cx.new(|cx| Chat::new(sessions.clone(), cx));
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
            self.feed(
                BackendEvent::Session(SessionEvent::Loaded {
                    id: SessionId::new(id.to_owned()),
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
        assert_eq!(
            harness.commands.try_recv().unwrap(),
            Command::Prompt {
                turn: TurnId::new(1),
                session: "one".into(),
                text: "hello".into()
            }
        );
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

        harness.feed(
            BackendEvent::Session(SessionEvent::Finished {
                turn: TurnId::new(9999),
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
    fn a_disconnected_session_is_kept_until_the_next_prompt(cx: &mut TestAppContext) {
        let harness = open(cx);
        harness.open_session("one", cx);
        harness.feed(BackendEvent::Connection(ConnectionEvent::Disconnected), cx);
        assert_eq!(harness.state(cx), SessionState::Disconnected);

        // The transcript stays on screen, but sending opens a new session.
        harness.send("again", cx);
        harness.create_request();
        assert_eq!(harness.state(cx), SessionState::CreatingSession);
    }
}
