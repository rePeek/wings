//! The sessions Wings currently has loaded, and the requests that create or
//! load one.
//!
//! Goose owns persistence: this module only keeps the entities for sessions it
//! has confirmed and routes backend events to them. Which session an
//! application shows is decided by that application, not here.

mod conversation;
#[expect(
    clippy::module_inception,
    reason = "the collection and one session read as session/mod.rs and session/session.rs"
)]
mod session;

#[cfg(test)]
pub(crate) use conversation::MessageId;
pub(crate) use conversation::{Conversation, Message, MessageContent, Role, ToolCard};
pub(crate) use session::{Session, SessionState};

use crate::general::acp::{
    Backend, BackendEvent, BackendResult, ConnectionEvent, PendingPermission, RequestId,
    SessionEvent,
};
use agent_client_protocol::schema::v1::{SessionId, SessionNotification};
use gpui_kit::*;
use std::collections::HashMap;

/// What a session request turned into, for the application that asked for it.
pub(crate) enum SessionsEvent {
    /// Goose confirmed a session id, so the entity now exists.
    Opened(Entity<Session>),
    /// `session/new` failed; the caller keeps the prompt it was holding.
    CreateFailed,
    /// `session/load` failed; the previous session stays on screen.
    LoadFailed,
    /// Goose asks whether a tool may run; the request is answered elsewhere.
    Permission(Box<PendingPermission>),
    /// The connection dropped and every session lost its turn.
    Disconnected,
}

/// A create or load request that Goose has not answered yet.
struct PendingSession {
    request: RequestId,
    kind: PendingKind,
    /// History streamed while loading, committed only if the load succeeds.
    conversation: Conversation,
}

enum PendingKind {
    New,
    Load(SessionId),
}

impl PendingKind {
    fn is_loading(&self, id: &SessionId) -> bool {
        matches!(self, Self::Load(loading) if loading == id)
    }
}

pub(crate) struct Sessions {
    backend: Backend,
    sessions: HashMap<SessionId, Entity<Session>>,
    pending: Option<PendingSession>,
    requests: u64,
    disconnected: bool,
    error: Option<String>,
}

impl Sessions {
    pub(crate) fn new(backend: Backend) -> Self {
        Self {
            backend,
            sessions: HashMap::new(),
            pending: None,
            requests: 0,
            disconnected: false,
            error: None,
        }
    }

    pub(crate) fn get(&self, id: &SessionId) -> Option<Entity<Session>> {
        self.sessions.get(id).cloned()
    }

    /// True while Goose is creating a session, before it has an id.
    pub(crate) fn is_creating(&self) -> bool {
        matches!(
            &self.pending,
            Some(PendingSession {
                kind: PendingKind::New,
                ..
            })
        )
    }

    /// True while Goose is streaming a session's history.
    pub(crate) fn is_loading(&self) -> bool {
        matches!(
            &self.pending,
            Some(PendingSession {
                kind: PendingKind::Load(_),
                ..
            })
        )
    }

    pub(crate) fn is_disconnected(&self) -> bool {
        self.disconnected
    }

    pub(crate) fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Asks Goose for a new session. The session exists once a `Created` event
    /// carrying this request arrives; until then `pending` holds the request.
    pub(crate) fn create(&mut self) -> BackendResult<()> {
        self.disconnected = false;
        self.error = None;
        let request = self.next_request();
        self.pending = Some(PendingSession {
            request,
            kind: PendingKind::New,
            conversation: Conversation::new(),
        });
        if let Err(error) = self.backend.new_session(request) {
            self.pending = None;
            self.disconnected = true;
            return Err(error);
        }
        Ok(())
    }

    /// Asks Goose to load a session's history. The entity is created only after
    /// `Loaded` arrives, so the current transcript stays until it succeeds.
    pub(crate) fn load(&mut self, id: SessionId) -> BackendResult<()> {
        self.disconnected = false;
        self.error = None;
        self.pending = Some(PendingSession {
            request: self.next_request(),
            kind: PendingKind::Load(id.clone()),
            conversation: Conversation::new(),
        });
        if let Err(error) = self.backend.load_session(id) {
            self.pending = None;
            self.disconnected = true;
            return Err(error);
        }
        Ok(())
    }

    fn next_request(&mut self) -> RequestId {
        self.requests += 1;
        RequestId::new(self.requests)
    }

    /// Routes one backend event to the session it belongs to.
    ///
    /// Returns what the caller has to act on; events about sessions that are
    /// not loaded any more are dropped here.
    pub(crate) fn receive(
        &mut self,
        event: BackendEvent,
        cx: &mut Context<Self>,
    ) -> Vec<SessionsEvent> {
        match event {
            BackendEvent::Session(event) => self.receive_session(event, cx),
            BackendEvent::Permission(permission) => {
                self.request_permission(*permission).into_iter().collect()
            }
            BackendEvent::Connection(ConnectionEvent::Disconnected) => self.disconnect(cx),
            BackendEvent::Connection(ConnectionEvent::Failed(message)) => {
                self.error = Some(message);
                self.disconnect(cx)
            }
            // Providers are routed by the root screen before they get here.
            BackendEvent::Provider(_) => vec![],
        }
    }

    fn receive_session(
        &mut self,
        event: SessionEvent,
        cx: &mut Context<Self>,
    ) -> Vec<SessionsEvent> {
        match event {
            SessionEvent::Created { request, id } => {
                let expected = matches!(
                    &self.pending,
                    Some(PendingSession {
                        request: pending,
                        kind: PendingKind::New,
                        ..
                    }) if *pending == request
                );
                if !expected {
                    return vec![];
                }
                self.pending = None;
                self.open(id, Conversation::new(), cx).into_iter().collect()
            }
            SessionEvent::Loaded { id } => {
                // A load commits the history streamed while it ran; anything else
                // opens an empty transcript.
                let conversation = match self.pending.take() {
                    Some(PendingSession {
                        kind: PendingKind::Load(loading),
                        conversation,
                        ..
                    }) if loading == id => conversation,
                    _ => Conversation::new(),
                };
                self.open(id, conversation, cx).into_iter().collect()
            }
            SessionEvent::Update(notification) => {
                self.apply(*notification, cx);
                vec![]
            }
            SessionEvent::Finished { turn, id, result } => {
                if let Some(session) = self.get(&id) {
                    session.update(cx, |session, cx| session.finish(turn, result, cx));
                }
                vec![]
            }
            SessionEvent::CreateFailed { request, message } => {
                let expected = matches!(
                    &self.pending,
                    Some(PendingSession {
                        request: pending,
                        kind: PendingKind::New,
                        ..
                    }) if *pending == request
                );
                if !expected {
                    return vec![];
                }
                self.pending = None;
                self.error = Some(message);
                vec![SessionsEvent::CreateFailed]
            }
            SessionEvent::LoadFailed { id, message } => {
                if matches!(
                    &self.pending,
                    Some(PendingSession {
                        kind: PendingKind::Load(loading),
                        ..
                    }) if *loading == id
                ) {
                    self.pending = None;
                }
                self.error = Some(message);
                vec![SessionsEvent::LoadFailed]
            }
            SessionEvent::Listed(_) => vec![],
        }
    }

    fn open(
        &mut self,
        id: SessionId,
        conversation: Conversation,
        cx: &mut Context<Self>,
    ) -> Option<SessionsEvent> {
        let backend = self.backend.clone();
        let session =
            cx.new(|_| Session::with_conversation(id.clone(), backend.clone(), conversation));
        self.sessions.insert(id, session.clone());
        self.disconnected = false;
        self.error = None;
        Some(SessionsEvent::Opened(session))
    }

    /// Collects history for a session that is still loading; the current
    /// transcript keeps rendering until the load succeeds.
    fn apply(&mut self, notification: SessionNotification, cx: &mut Context<Self>) {
        if let Some(pending) = self.pending.as_mut()
            && pending.kind.is_loading(&notification.session_id)
        {
            pending.conversation.apply(notification.update);
            return;
        }
        if let Some(session) = self.sessions.get(&notification.session_id).cloned() {
            session.update(cx, |session, cx| session.apply(notification.update, cx));
        }
    }

    /// A request is only accepted for a session that is still loaded; anything
    /// else is declined immediately.
    fn request_permission(&mut self, permission: PendingPermission) -> Option<SessionsEvent> {
        let id = SessionId::new(permission.session().to_owned());
        if self.sessions.contains_key(&id) {
            Some(SessionsEvent::Permission(Box::new(permission)))
        } else {
            permission.select(None);
            None
        }
    }

    fn disconnect(&mut self, cx: &mut Context<Self>) -> Vec<SessionsEvent> {
        self.pending = None;
        self.disconnected = true;
        for session in self.sessions.values().cloned().collect::<Vec<_>>() {
            session.update(cx, |session, cx| session.disconnect(cx));
        }
        vec![SessionsEvent::Disconnected]
    }
}
