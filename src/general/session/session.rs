//! One session that Goose has confirmed: its transcript, turn state and the
//! permission requests that belong to it.
//!
//! A `Session` exists only after Goose reports a session id, so the id is not
//! optional. Connection state belongs to the ACP backend; creating and loading
//! a session belong to [`super::Sessions`].

use super::conversation::{Conversation, RowKind};
use crate::general::acp::{Backend, PendingPermission, TurnId};
use agent_client_protocol::Error;
use agent_client_protocol::schema::v1::{PromptResponse, SessionId, SessionUpdate, StopReason};
use gpui_kit::Context;
use std::collections::VecDeque;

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
    id: SessionId,
    backend: Backend,
    conversation: Conversation,
    state: SessionState,
    error: Option<String>,
    pending_permissions: VecDeque<PendingPermission>,
    active_permission: Option<PendingPermission>,
    active_turn: Option<TurnId>,
    turns: u64,
}

impl Session {
    pub(crate) fn with_conversation(
        id: SessionId,
        backend: Backend,
        conversation: Conversation,
    ) -> Self {
        Self {
            id,
            backend,
            conversation,
            state: SessionState::Idle,
            error: None,
            pending_permissions: VecDeque::new(),
            active_permission: None,
            active_turn: None,
            turns: 0,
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

    pub(crate) fn permission(&self) -> Option<&PendingPermission> {
        self.active_permission.as_ref()
    }

    /// Sends a prompt and records it. `false` means the request never reached
    /// the agent, so the caller must keep the text.
    pub(crate) fn prompt(&mut self, text: String, cx: &mut Context<Self>) -> bool {
        self.turns += 1;
        let turn = TurnId::new(self.turns);
        if let Err(error) = self.backend.prompt(self.id.clone(), turn, text.clone()) {
            self.state = SessionState::Disconnected;
            self.error = Some(error);
            cx.notify();
            return false;
        }
        self.active_turn = Some(turn);
        self.conversation.push_user(text);
        self.state = SessionState::Prompting;
        cx.notify();
        true
    }

    pub(crate) fn cancel(&mut self, cx: &mut Context<Self>) {
        if !self.state.is_busy() {
            return;
        }
        let _ = self.backend.cancel(self.id.clone());
        self.active_permission = None;
        self.pending_permissions.clear();
        cx.notify();
    }

    pub(crate) fn apply(&mut self, update: SessionUpdate, cx: &mut Context<Self>) {
        self.conversation.apply(update);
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
                    .rows
                    .last()
                    .is_some_and(|row| row.kind != RowKind::User);
                self.conversation
                    .push(RowKind::Stopped { replied }, String::new());
            }
            Ok(_) => {}
        }
        cx.notify();
    }

    pub(crate) fn request_permission(
        &mut self,
        permission: PendingPermission,
        cx: &mut Context<Self>,
    ) {
        self.pending_permissions.push_back(permission);
        self.next_permission();
        cx.notify();
    }

    pub(crate) fn resolve_permission(&mut self, selection: Option<String>, cx: &mut Context<Self>) {
        if let Some(permission) = self.active_permission.take() {
            permission.select(selection.as_deref());
        }
        self.next_permission();
        cx.notify();
    }

    /// The connection is gone: the transcript stays readable, but the session
    /// can no longer answer and holds no pending permission.
    pub(crate) fn disconnect(&mut self, cx: &mut Context<Self>) {
        self.active_turn = None;
        self.state = SessionState::Disconnected;
        self.active_permission = None;
        self.pending_permissions.clear();
        cx.notify();
    }

    fn next_permission(&mut self) {
        if self.active_permission.is_some() {
            return;
        }
        self.active_permission = self.pending_permissions.pop_front();
    }
}
