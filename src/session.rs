use crate::client::{AgentCommand, AgentEvent, AgentOperation, PendingPermission};
use crate::conversation::{Conversation, RowKind};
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

/// Notifications for a session being loaded arrive before `session/load`
/// completes, so they are collected here until the load succeeds.
struct LoadingSession {
    id: SessionId,
    conversation: Conversation,
}

pub(crate) enum SessionEffect {
    ClearDraft,
    RestoreDraft(String),
    ShowPermission,
    ClosePermission,
}

pub(crate) struct Session {
    commands: async_channel::Sender<AgentCommand>,
    state: SessionState,
    id: Option<SessionId>,
    conversation: Conversation,
    loading: Option<LoadingSession>,
    pending_prompt: Option<String>,
    /// Provider Wings asks Goose to use for the next session.
    provider: Option<String>,
    error: Option<String>,
    pending_permissions: VecDeque<PendingPermission>,
    active_permission: Option<PendingPermission>,
}

impl Session {
    pub(crate) fn new(commands: async_channel::Sender<AgentCommand>) -> Self {
        Self {
            commands,
            state: SessionState::Idle,
            id: None,
            conversation: Conversation::new(),
            loading: None,
            pending_prompt: None,
            provider: None,
            error: None,
            pending_permissions: VecDeque::new(),
            active_permission: None,
        }
    }
    pub(crate) fn set_provider(&mut self, provider: Option<String>) {
        self.provider = provider;
    }
    pub(crate) fn state(&self) -> SessionState {
        self.state
    }
    pub(crate) fn id(&self) -> Option<&SessionId> {
        self.id.as_ref()
    }
    pub(crate) fn conversation(&self) -> &Conversation {
        &self.conversation
    }
    pub(crate) fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }
    pub(crate) fn permission(&self) -> Option<&PendingPermission> {
        self.active_permission.as_ref()
    }
    pub(crate) fn receive(&mut self, event: AgentEvent) -> Vec<SessionEffect> {
        let mut effects = Vec::new();
        match event {
            AgentEvent::Loading(id) => {
                self.loading = Some(LoadingSession {
                    id: SessionId::new(id),
                    conversation: Conversation::new(),
                });
                self.state = SessionState::LoadingSession;
            }
            AgentEvent::Loaded(id) => {
                let id = SessionId::new(id);
                // A loaded session keeps the history streamed during the load;
                // a new session starts from an empty transcript.
                let conversation = match self.loading.take() {
                    Some(loading) if loading.id == id => loading.conversation,
                    _ => Conversation::new(),
                };
                self.id = Some(id.clone());
                self.conversation = conversation;
                self.error = None;
                self.state = SessionState::Idle;
                // The text typed before the session existed is sent now.
                if let Some(text) = self.pending_prompt.take() {
                    effects.extend(self.prompt(id, text));
                }
            }
            AgentEvent::Update(notification) => {
                if let Some(loading) = self.loading.as_mut()
                    && loading.id == notification.session_id
                {
                    loading.conversation.apply(notification.update);
                    return effects;
                }
                if self.id.as_ref() == Some(&notification.session_id) {
                    self.conversation.apply(notification.update);
                }
            }
            AgentEvent::Sessions(_) | AgentEvent::DeviceCode(_) => {}
            AgentEvent::Permission(permission) => {
                self.pending_permissions.push_back(permission);
                effects.extend(self.next_permission());
            }
            AgentEvent::Finished(id, result) => {
                if self.id.as_ref() == Some(&SessionId::new(id)) {
                    self.state = SessionState::Idle;
                    match result {
                        Err(error) => self.error = Some(error.to_string()),
                        Ok(response)
                            if response.stop_reason
                                == agent_client_protocol::schema::v1::StopReason::Cancelled =>
                        {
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
                }
            }
            AgentEvent::Error { operation, message } => {
                self.error = Some(message);
                match operation {
                    AgentOperation::Connect => {
                        effects.extend(self.receive(AgentEvent::Disconnected))
                    }
                    AgentOperation::NewSession => {
                        effects.extend(self.restore_draft());
                        self.state = SessionState::Idle;
                    }
                    AgentOperation::LoadSession => {
                        self.loading = None;
                        if self.state == SessionState::LoadingSession {
                            self.state = SessionState::Idle;
                        }
                    }
                    AgentOperation::ListSessions | AgentOperation::Cancel => {}
                }
            }
            AgentEvent::Disconnected => {
                self.state = SessionState::Disconnected;
                // The transcript stays readable; the next message starts a new session.
                self.id = None;
                effects.extend(self.restore_draft());
                self.loading = None;
                self.active_permission = None;
                self.pending_permissions.clear();
                effects.push(SessionEffect::ClosePermission);
            }
        }
        effects
    }
    pub(crate) fn send(&mut self, text: String) -> Vec<SessionEffect> {
        if !self.state.is_ready() || text.trim().is_empty() {
            return vec![];
        }
        self.error = None;
        let mut effects = vec![SessionEffect::ClearDraft];
        if let Some(id) = self.id.clone() {
            effects.extend(self.prompt(id, text));
        } else {
            self.pending_prompt = Some(text);
            if self.command(AgentCommand::New {
                provider: self.provider.clone(),
            }) {
                self.state = SessionState::CreatingSession;
            } else {
                effects.extend(self.restore_draft());
            }
        }
        effects
    }
    fn prompt(&mut self, id: SessionId, text: String) -> Vec<SessionEffect> {
        if !self.command(AgentCommand::Prompt {
            session: id.to_string(),
            text: text.clone(),
        }) {
            return vec![SessionEffect::RestoreDraft(text)];
        }
        self.conversation.push_user(text);
        self.state = SessionState::Prompting;
        vec![]
    }
    fn restore_draft(&mut self) -> Vec<SessionEffect> {
        self.pending_prompt
            .take()
            .map(SessionEffect::RestoreDraft)
            .into_iter()
            .collect()
    }
    pub(crate) fn cancel(&mut self) -> Vec<SessionEffect> {
        if !self.state.is_busy() {
            return vec![];
        }
        if let Some(id) = self.id.clone() {
            self.command(AgentCommand::Cancel(id.to_string()));
        }
        self.active_permission = None;
        self.pending_permissions.clear();
        vec![SessionEffect::ClosePermission]
    }
    pub(crate) fn new_session(&mut self) -> Vec<SessionEffect> {
        if self.state.is_ready()
            && self.command(AgentCommand::New {
                provider: self.provider.clone(),
            })
        {
            self.error = None;
            self.state = SessionState::CreatingSession;
        }
        vec![]
    }
    fn next_permission(&mut self) -> Vec<SessionEffect> {
        if self.active_permission.is_some() {
            return vec![];
        }
        while let Some(permission) = self.pending_permissions.pop_front() {
            if self.id.as_ref().map(SessionId::to_string).as_deref() != Some(permission.session()) {
                permission.select(None);
                continue;
            }
            self.active_permission = Some(permission);
            return vec![SessionEffect::ShowPermission];
        }
        vec![]
    }
    pub(crate) fn resolve_permission(&mut self, selection: Option<String>) -> Vec<SessionEffect> {
        if let Some(permission) = self.active_permission.take() {
            permission.select(selection.as_deref());
        }
        let mut effects = vec![SessionEffect::ClosePermission];
        effects.extend(self.next_permission());
        effects
    }
    fn command(&mut self, command: AgentCommand) -> bool {
        if self.commands.send_blocking(command).is_ok() {
            return true;
        }
        self.state = SessionState::Disconnected;
        false
    }

    pub(crate) fn shutdown(&mut self) {
        self.cancel();
        self.active_permission = None;
        self.pending_permissions.clear();
        self.command(AgentCommand::Disconnect);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session() -> (Session, async_channel::Receiver<AgentCommand>) {
        let (tx, rx) = async_channel::unbounded();
        (Session::new(tx), rx)
    }

    #[test]
    fn first_prompt_waits_for_session() {
        let (mut session, commands) = session();
        assert!(matches!(
            session.send("hello".into()).as_slice(),
            [SessionEffect::ClearDraft]
        ));
        assert_eq!(
            commands.try_recv().unwrap(),
            AgentCommand::New { provider: None }
        );
        assert_eq!(session.state(), SessionState::CreatingSession);
        session.receive(AgentEvent::Loaded("one".into()));
        assert_eq!(
            commands.try_recv().unwrap(),
            AgentCommand::Prompt {
                session: "one".into(),
                text: "hello".into()
            }
        );
        assert_eq!(session.state(), SessionState::Prompting);
    }

    #[test]
    fn disconnect_restores_waiting_draft_and_closes_permission() {
        let (mut session, commands) = session();
        session.send("keep me".into());
        assert_eq!(
            commands.try_recv().unwrap(),
            AgentCommand::New { provider: None }
        );
        let effects = session.receive(AgentEvent::Disconnected);
        assert!(
            matches!(effects.as_slice(), [SessionEffect::RestoreDraft(text), SessionEffect::ClosePermission] if text == "keep me")
        );
        assert_eq!(session.state(), SessionState::Disconnected);
    }

    #[test]
    fn failed_delivery_restores_the_accepted_text() {
        let (mut session, commands) = session();
        session.receive(AgentEvent::Loaded("one".into()));
        drop(commands);
        assert!(
            matches!(session.send("keep me".into()).as_slice(), [SessionEffect::ClearDraft, SessionEffect::RestoreDraft(text)] if text == "keep me")
        );
        assert!(session.conversation().rows.is_empty());
    }
}

#[cfg(test)]
mod error_tests {
    use super::*;
    #[test]
    fn auxiliary_errors_do_not_finish_a_running_turn() {
        let (tx, _rx) = async_channel::unbounded();
        let mut session = Session::new(tx);
        session.receive(AgentEvent::Loaded("one".into()));
        session.send("hello".into());
        for operation in [AgentOperation::Cancel, AgentOperation::ListSessions] {
            let effects = session.receive(AgentEvent::Error {
                operation,
                message: "failed".into(),
            });
            assert!(effects.is_empty());
            assert_eq!(session.state(), SessionState::Prompting);
        }
    }
}
