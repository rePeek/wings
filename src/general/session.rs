//! Generic session lifecycle shared by every agent-backed task (chat, viewer, …).
//!
//! A session knows it is running one AI task; it does not know whether that task
//! is a chat, a translation, a read or a code analysis. Conversation organization
//! and draft handling therefore live in the business layer, not here.

use crate::general::acp::{
    Backend, BackendEvent, BackendOperation, BackendResult, PendingPermission,
};
use agent_client_protocol::schema::v1::SessionId;
use std::collections::VecDeque;

/// Connection and turn state. One active session, one running turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SessionState {
    Disconnected,
    Idle,
    CreatingSession,
    LoadingSession,
    Prompting,
}

impl SessionState {
    pub(crate) fn is_busy(self) -> bool {
        matches!(self, Self::Prompting)
    }

    /// The composer accepts a prompt only when no operation is already running.
    pub(crate) fn is_ready(self) -> bool {
        matches!(self, Self::Idle | Self::Disconnected)
    }
}

pub(crate) struct Session {
    backend: Backend,
    state: SessionState,
    id: Option<SessionId>,
    /// The session being loaded; its streamed history is owned by the caller.
    loading: Option<SessionId>,
    error: Option<String>,
    pending_permissions: VecDeque<PendingPermission>,
    active_permission: Option<PendingPermission>,
}

impl Session {
    pub(crate) fn new(backend: Backend) -> Self {
        Self {
            backend,
            state: SessionState::Idle,
            id: None,
            loading: None,
            error: None,
            pending_permissions: VecDeque::new(),
            active_permission: None,
        }
    }

    pub(crate) fn state(&self) -> SessionState {
        self.state
    }

    pub(crate) fn id(&self) -> Option<&SessionId> {
        self.id.as_ref()
    }

    pub(crate) fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub(crate) fn permission(&self) -> Option<&PendingPermission> {
        self.active_permission.as_ref()
    }

    pub(crate) fn clear_error(&mut self) {
        self.error = None;
    }

    pub(crate) fn new_session(&mut self) -> BackendResult<()> {
        if !self.state.is_ready() {
            return Ok(());
        }
        if let Err(error) = self.backend.new_session() {
            self.state = SessionState::Disconnected;
            return Err(error);
        }
        self.error = None;
        self.state = SessionState::CreatingSession;
        Ok(())
    }

    #[expect(dead_code, reason = "Session picker removed; ACP loading retained")]
    pub(crate) fn load(&mut self, id: SessionId) -> BackendResult<()> {
        if !self.state.is_ready() {
            return Ok(());
        }
        if let Err(error) = self.backend.load_session(id) {
            self.state = SessionState::Disconnected;
            return Err(error);
        }
        self.error = None;
        Ok(())
    }

    pub(crate) fn prompt(&mut self, id: SessionId, text: String) -> BackendResult<()> {
        if let Err(error) = self.backend.prompt(id, text) {
            self.state = SessionState::Disconnected;
            return Err(error);
        }
        self.state = SessionState::Prompting;
        Ok(())
    }

    pub(crate) fn cancel(&mut self) {
        if !self.state.is_busy() {
            return;
        }
        if let Some(id) = self.id.clone() {
            let _ = self.backend.cancel(id);
        }
        self.active_permission = None;
        self.pending_permissions.clear();
    }

    pub(crate) fn receive(&mut self, event: BackendEvent) {
        match event {
            BackendEvent::Loading(id) => {
                self.loading = Some(SessionId::new(id));
                self.state = SessionState::LoadingSession;
            }
            BackendEvent::Loaded(id) => {
                self.loading = None;
                self.id = Some(SessionId::new(id));
                self.error = None;
                self.state = SessionState::Idle;
            }
            BackendEvent::Update(_) => {}
            BackendEvent::Sessions(_) | BackendEvent::DeviceCode(_) => {}
            BackendEvent::Permission(permission) => {
                self.pending_permissions.push_back(permission);
                self.next_permission();
            }
            BackendEvent::Finished(id, result) => {
                if self.id.as_ref() == Some(&SessionId::new(id)) {
                    self.state = SessionState::Idle;
                    if let Err(error) = result {
                        self.error = Some(error.to_string());
                    }
                }
            }
            BackendEvent::Error { operation, message } => {
                self.error = Some(message);
                match operation {
                    BackendOperation::Connect => {
                        self.receive(BackendEvent::Disconnected);
                    }
                    BackendOperation::NewSession => {
                        self.state = SessionState::Idle;
                    }
                    BackendOperation::LoadSession => {
                        self.loading = None;
                        if self.state == SessionState::LoadingSession {
                            self.state = SessionState::Idle;
                        }
                    }
                    BackendOperation::ListSessions | BackendOperation::Cancel => {}
                }
            }
            BackendEvent::Disconnected => {
                self.state = SessionState::Disconnected;
                // The transcript stays readable; the next message starts a new session.
                self.id = None;
                self.loading = None;
                self.active_permission = None;
                self.pending_permissions.clear();
            }
        }
    }

    fn next_permission(&mut self) {
        if self.active_permission.is_some() {
            return;
        }
        while let Some(permission) = self.pending_permissions.pop_front() {
            if self.id.as_ref().map(SessionId::to_string).as_deref() != Some(permission.session()) {
                permission.select(None);
                continue;
            }
            self.active_permission = Some(permission);
            return;
        }
    }

    pub(crate) fn resolve_permission(&mut self, selection: Option<String>) {
        if let Some(permission) = self.active_permission.take() {
            permission.select(selection.as_deref());
        }
        self.next_permission();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session() -> (
        Session,
        async_channel::Receiver<crate::general::acp::Command>,
    ) {
        let (tx, rx) = async_channel::unbounded();
        (Session::new(Backend::from_sender(tx)), rx)
    }

    #[test]
    fn auxiliary_errors_do_not_finish_a_running_turn() {
        let (mut session, _rx) = session();
        session.receive(BackendEvent::Loaded("one".into()));
        session
            .prompt(SessionId::new("one"), "hello".into())
            .unwrap();
        for operation in [BackendOperation::Cancel, BackendOperation::ListSessions] {
            session.receive(BackendEvent::Error {
                operation,
                message: "failed".into(),
            });
            assert_eq!(session.state(), SessionState::Prompting);
        }
    }
}
