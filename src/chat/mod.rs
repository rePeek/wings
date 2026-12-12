//! Chat business logic: conversation organization on top of a generic [`Session`].

mod conversation;

pub(crate) use conversation::{Conversation, Row, RowKind, ToolCard};

use crate::general::acp::{Backend, BackendEvent, BackendOperation, PendingPermission};
use crate::general::session::{Session, SessionState};
use agent_client_protocol::schema::v1::{SessionId, StopReason};

/// Draft changes the screen applies after accepting or failing a prompt.
pub(crate) enum ChatEffect {
    ClearDraft,
    RestoreDraft(String),
}

/// History streamed while a session loads; committed only if the load succeeds.
struct LoadingConversation {
    id: SessionId,
    conversation: Conversation,
}

pub(crate) struct Chat {
    session: Session,
    conversation: Conversation,
    loading_conversation: Option<LoadingConversation>,
    pending_prompt: Option<String>,
}

impl Chat {
    pub(crate) fn new(backend: Backend) -> Self {
        Self {
            session: Session::new(backend),
            conversation: Conversation::new(),
            loading_conversation: None,
            pending_prompt: None,
        }
    }

    pub(crate) fn send(&mut self, text: String) -> Vec<ChatEffect> {
        if !self.session.state().is_ready() || text.trim().is_empty() {
            return vec![];
        }
        self.session.clear_error();
        let mut effects = vec![ChatEffect::ClearDraft];
        if let Some(id) = self.session.id().cloned() {
            effects.extend(self.prompt(id, text));
        } else {
            self.pending_prompt = Some(text);
            if self.session.new_session().is_err() {
                effects.extend(self.restore_draft());
            }
        }
        effects
    }

    fn prompt(&mut self, id: SessionId, text: String) -> Vec<ChatEffect> {
        if self.session.prompt(id, text.clone()).is_err() {
            return vec![ChatEffect::RestoreDraft(text)];
        }
        self.conversation.push_user(text);
        vec![]
    }

    fn restore_draft(&mut self) -> Vec<ChatEffect> {
        self.pending_prompt
            .take()
            .map(ChatEffect::RestoreDraft)
            .into_iter()
            .collect()
    }

    pub(crate) fn cancel(&mut self) {
        self.session.cancel();
    }

    pub(crate) fn new_conversation(&mut self) {
        let _ = self.session.new_session();
    }

    #[expect(dead_code, reason = "Session picker removed; ACP loading retained")]
    pub(crate) fn load_conversation(&mut self, id: SessionId) {
        let _ = self.session.load(id);
    }

    pub(crate) fn receive(&mut self, event: BackendEvent) -> Vec<ChatEffect> {
        let mut draft = Vec::new();
        match event {
            BackendEvent::Loading(id) => {
                self.loading_conversation = Some(LoadingConversation {
                    id: SessionId::new(id.clone()),
                    conversation: Conversation::new(),
                });
                self.session.receive(BackendEvent::Loading(id));
            }
            BackendEvent::Loaded(id) => {
                let id = SessionId::new(id.clone());
                // A loaded session keeps the history streamed during the load;
                // a new session starts from an empty transcript.
                let conversation = match self.loading_conversation.take() {
                    Some(loading) if loading.id == id => loading.conversation,
                    _ => Conversation::new(),
                };
                self.conversation = conversation;
                self.session.receive(BackendEvent::Loaded(id.to_string()));
                // The text typed before the session existed is sent now.
                if let Some(text) = self.pending_prompt.take() {
                    draft.extend(self.prompt(id, text));
                }
            }
            BackendEvent::Update(notification) => {
                if let Some(loading) = self.loading_conversation.as_mut()
                    && loading.id == notification.session_id
                {
                    loading.conversation.apply(notification.update);
                } else if self.session.id() == Some(&notification.session_id) {
                    self.conversation.apply(notification.update);
                }
            }
            BackendEvent::Sessions(_) | BackendEvent::DeviceCode(_) => {}
            BackendEvent::Permission(_) => {
                self.session.receive(event);
            }
            BackendEvent::Finished(id, result) => {
                let is_current = self.session.id() == Some(&SessionId::new(id.clone()));
                if is_current
                    && matches!(&result, Ok(response) if response.stop_reason == StopReason::Cancelled)
                {
                    let replied = self
                        .conversation
                        .rows
                        .last()
                        .is_some_and(|row| row.kind != RowKind::User);
                    self.conversation
                        .push(RowKind::Stopped { replied }, String::new());
                }
                self.session.receive(BackendEvent::Finished(id, result));
            }
            BackendEvent::Error { operation, message } => {
                if operation == BackendOperation::NewSession {
                    draft.extend(self.restore_draft());
                } else if operation == BackendOperation::LoadSession {
                    self.loading_conversation = None;
                }
                self.session
                    .receive(BackendEvent::Error { operation, message });
            }
            BackendEvent::Disconnected => {
                draft.extend(self.restore_draft());
                self.loading_conversation = None;
                self.session.receive(BackendEvent::Disconnected);
            }
        }
        draft
    }

    pub(crate) fn conversation(&self) -> &Conversation {
        &self.conversation
    }

    pub(crate) fn state(&self) -> SessionState {
        self.session.state()
    }

    pub(crate) fn id(&self) -> Option<&SessionId> {
        self.session.id()
    }

    pub(crate) fn error(&self) -> Option<&str> {
        self.session.error()
    }

    pub(crate) fn permission(&self) -> Option<&PendingPermission> {
        self.session.permission()
    }

    pub(crate) fn resolve_permission(&mut self, selection: Option<String>) {
        self.session.resolve_permission(selection);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::general::acp::{Backend, Command};

    fn chat() -> (Chat, async_channel::Receiver<Command>) {
        let (tx, rx) = async_channel::unbounded();
        (Chat::new(Backend::from_sender(tx)), rx)
    }

    #[test]
    fn first_prompt_waits_for_session() {
        let (mut chat, commands) = chat();
        assert!(matches!(
            chat.send("hello".into()).as_slice(),
            [ChatEffect::ClearDraft]
        ));
        assert_eq!(commands.try_recv().unwrap(), Command::New);
        assert_eq!(chat.state(), SessionState::CreatingSession);
        let draft = chat.receive(BackendEvent::Loaded("one".into()));
        assert!(draft.is_empty());
        assert_eq!(
            commands.try_recv().unwrap(),
            Command::Prompt {
                session: "one".into(),
                text: "hello".into()
            }
        );
        assert_eq!(chat.state(), SessionState::Prompting);
    }

    #[test]
    fn disconnect_restores_waiting_draft() {
        let (mut chat, commands) = chat();
        chat.send("keep me".into());
        assert_eq!(commands.try_recv().unwrap(), Command::New);
        let effects = chat.receive(BackendEvent::Disconnected);
        assert!(
            matches!(effects.as_slice(), [ChatEffect::RestoreDraft(text)] if text == "keep me")
        );
        assert_eq!(chat.state(), SessionState::Disconnected);
    }

    #[test]
    fn failed_delivery_restores_the_accepted_text() {
        let (mut chat, commands) = chat();
        chat.receive(BackendEvent::Loaded("one".into()));
        drop(commands);
        assert!(
            matches!(chat.send("keep me".into()).as_slice(), [ChatEffect::ClearDraft, ChatEffect::RestoreDraft(text)] if text == "keep me")
        );
        assert!(chat.conversation().rows.is_empty());
    }
}
