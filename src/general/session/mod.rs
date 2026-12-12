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

pub(crate) use conversation::{Conversation, Row, RowKind, ToolCard};
pub(crate) use session::{Session, SessionState};

use crate::general::acp::{
    Backend, BackendEvent, BackendOperation, BackendResult, PendingPermission,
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
    /// The connection dropped and every session lost its turn.
    Disconnected,
}

/// A create or load request that Goose has not answered yet.
struct PendingSession {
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
    disconnected: bool,
    error: Option<String>,
}

impl Sessions {
    pub(crate) fn new(backend: Backend) -> Self {
        Self {
            backend,
            sessions: HashMap::new(),
            pending: None,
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

    /// Asks Goose for a new session. The session exists once [`SessionsEvent::Opened`]
    /// arrives; until then `pending` carries the request.
    pub(crate) fn create(&mut self) -> BackendResult<()> {
        self.disconnected = false;
        self.error = None;
        self.pending = Some(PendingSession {
            kind: PendingKind::New,
            conversation: Conversation::new(),
        });
        if let Err(error) = self.backend.new_session() {
            self.pending = None;
            self.disconnected = true;
            return Err(error);
        }
        Ok(())
    }

    #[expect(dead_code, reason = "Session picker removed; ACP loading retained")]
    pub(crate) fn load(&mut self, id: SessionId) -> BackendResult<()> {
        self.disconnected = false;
        self.error = None;
        self.pending = Some(PendingSession {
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
            BackendEvent::Loading(id) => {
                self.announce_loading(SessionId::new(id));
                vec![]
            }
            BackendEvent::Loaded(id) => self
                .open(SessionId::new(id), cx)
                .into_iter()
                .collect::<Vec<_>>(),
            BackendEvent::Update(notification) => {
                self.apply(notification, cx);
                vec![]
            }
            BackendEvent::Permission(permission) => {
                self.request_permission(permission, cx);
                vec![]
            }
            BackendEvent::Finished(id, result) => {
                if let Some(session) = self.get(&SessionId::new(id)) {
                    session.update(cx, |session, cx| session.finish(result, cx));
                }
                vec![]
            }
            BackendEvent::Error { operation, message } => self.failed(operation, message, cx),
            BackendEvent::Disconnected => self.disconnect(cx),
            BackendEvent::Sessions(_) | BackendEvent::DeviceCode(_) => vec![],
        }
    }

    /// Collects history for a session that is still loading; the current
    /// transcript keeps rendering until the load succeeds.
    fn announce_loading(&mut self, id: SessionId) {
        self.pending = Some(PendingSession {
            kind: PendingKind::Load(id),
            conversation: Conversation::new(),
        });
    }

    fn open(&mut self, id: SessionId, cx: &mut Context<Self>) -> Option<SessionsEvent> {
        let conversation = match self.pending.take() {
            Some(PendingSession {
                kind: PendingKind::Load(loading),
                conversation,
            }) if loading == id => conversation,
            // A new session starts from an empty transcript.
            _ => Conversation::new(),
        };
        let backend = self.backend.clone();
        let session =
            cx.new(|_| Session::with_conversation(id.clone(), backend.clone(), conversation));
        self.sessions.insert(id, session.clone());
        self.disconnected = false;
        self.error = None;
        Some(SessionsEvent::Opened(session))
    }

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

    fn request_permission(&mut self, permission: PendingPermission, cx: &mut Context<Self>) {
        let id = SessionId::new(permission.session().to_owned());
        match self.sessions.get(&id).cloned() {
            Some(session) => {
                session.update(cx, |session, cx| session.request_permission(permission, cx));
            }
            // A request for a session that is not displayed any more is declined.
            None => permission.select(None),
        }
    }

    fn failed(
        &mut self,
        operation: BackendOperation,
        message: String,
        cx: &mut Context<Self>,
    ) -> Vec<SessionsEvent> {
        self.error = Some(message);
        match operation {
            BackendOperation::Connect => self.disconnect(cx),
            BackendOperation::NewSession => {
                self.pending = None;
                vec![SessionsEvent::CreateFailed]
            }
            BackendOperation::LoadSession => {
                self.pending = None;
                vec![]
            }
            BackendOperation::ListSessions | BackendOperation::Cancel => vec![],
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
