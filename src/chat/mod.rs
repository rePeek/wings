pub(crate) mod component;
pub(crate) mod conversation;
pub(crate) mod session;
mod view;

pub use session::{AgentError, ChatStatus};

use self::component::{Composer, ComposerEvent, ComposerProps, ConversationView};
use self::conversation::{Conversation, storage};
use crate::workspace::{Workspace, WorkspaceEvent, WorkspaceRecord};
use agent_client_protocol::v1::schema as acp;
use gpui_kit::*;
use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ChatId(u64);

impl fmt::Display for ChatId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl ChatId {
    fn next() -> Self {
        static IDS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        Self(IDS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1)
    }
}

pub(crate) struct Chat {
    id: ChatId,
    workspace: Entity<Workspace>,
    conversation: Conversation,
    conversation_ready: bool,
    conversation_error: Option<AgentError>,
    viewer: Entity<ConversationView>,
    composer: Entity<Composer>,
    _composer: Subscription,
    _workspace: Subscription,
}

impl Chat {
    pub(crate) fn new(
        workspace: Entity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let viewer = cx.new(ConversationView::new);
        let composer = cx.new(|cx| Composer::new(window, cx));
        let composer_subscription = cx.subscribe_in(
            &composer,
            window,
            |this, _, event, window, cx| match event {
                ComposerEvent::Submit(text) => this.submit_prompt(text.clone(), window, cx),
                ComposerEvent::Stop => {
                    this.workspace
                        .update(cx, |workspace, cx| workspace.cancel_turn(this.id, cx));
                }
                ComposerEvent::ConfigSelected { id, value } => {
                    this.workspace.update(cx, |workspace, cx| {
                        workspace.set_config_choice(id.clone(), value.clone(), cx)
                    });
                }
            },
        );
        let workspace_subscription = cx.subscribe(&workspace, |this, _, event, cx| {
            this.on_workspace_event(event.clone(), cx)
        });
        let mut chat = Self {
            id: ChatId::next(),
            workspace,
            conversation: Conversation::new(),
            conversation_ready: true,
            conversation_error: None,
            viewer,
            composer,
            _composer: composer_subscription,
            _workspace: workspace_subscription,
        };
        chat.sync_views(cx);
        chat
    }

    pub(crate) fn workspace_path(&self, cx: &App) -> Option<std::path::PathBuf> {
        self.workspace.read(cx).path().map(ToOwned::to_owned)
    }

    fn conversation_path(&self, cx: &App) -> Option<std::path::PathBuf> {
        let workspace = self.workspace_path(cx)?;
        Some(storage::path(&workspace, self.id))
    }

    pub(crate) fn can_switch_workspace(&self, cx: &App) -> bool {
        self.workspace.read(cx).can_switch_workspace()
    }

    pub(crate) fn has_draft(&self, cx: &App) -> bool {
        !self.composer.read(cx).draft_text(cx).trim().is_empty()
    }

    fn discard_draft(&mut self, cx: &mut Context<Self>) {
        self.composer
            .update(cx, |composer, cx| composer.clear_draft(cx));
    }

    fn can_send(&self, cx: &App) -> bool {
        let workspace = self.workspace.read(cx);
        workspace.status().is_ready_to_send()
            && workspace.has_workspace()
            && self.conversation_ready
    }

    fn notify(&mut self, cx: &mut Context<Self>) {
        self.sync_views(cx);
        cx.notify();
    }

    fn sync_views(&mut self, cx: &mut Context<Self>) {
        let (status, workspace_error, active_for_me, empty_text, status_text, config_options) = {
            let workspace = self.workspace.read(cx);
            let status = workspace.status();
            let active_for_me = workspace.is_turn_active_for(self.id);
            let status_text = if status.is_turn_active() && active_for_me {
                workspace.status_text().map(SharedString::from)
            } else {
                None
            };
            (
                status,
                workspace.error_message(),
                active_for_me,
                workspace.status_text().map(SharedString::from),
                status_text,
                workspace.config_options().to_vec(),
            )
        };
        let mut messages = Vec::new();
        if let Some(error) = &self.conversation_error {
            messages.push(error.message().to_owned());
        }
        if let Some(error) = workspace_error {
            messages.push(error);
        }
        let error = (!messages.is_empty()).then(|| SharedString::from(messages.join(" ")));
        let status_text = error.is_none().then_some(status_text).flatten();
        let props = ComposerProps {
            config_options,
            config_enabled: status == ChatStatus::Idle,
            turn_active: status.is_turn_active() && active_for_me,
            can_send: self.can_send(cx),
            cancelling: status == ChatStatus::Cancelling && active_for_me,
            status_text,
            error,
        };
        self.viewer
            .update(cx, |viewer, cx| viewer.set_empty_text(empty_text, cx));
        self.composer
            .update(cx, |composer, cx| composer.set_props(props, cx));
    }

    pub(crate) fn restore_draft_text(&mut self, text: String, cx: &mut Context<Self>) {
        self.composer
            .update(cx, |composer, cx| composer.restore_draft_text(text, cx));
        self.notify(cx);
    }

    pub(super) fn sync_pending_view(&mut self, cx: &mut Context<Self>) {
        let pending = self.conversation.pending().cloned();
        let streaming = self.workspace.read(cx).is_streaming_for(self.id);
        self.viewer.update(cx, |viewer, cx| match pending {
            Some(block) => viewer.update_pending(&block, streaming, cx),
            None => viewer.finish_pending(cx),
        });
    }

    pub(super) fn reset_conversation_view(&mut self, cx: &mut Context<Self>) {
        let blocks = self.conversation.blocks().to_vec();
        self.viewer
            .update(cx, |viewer, cx| viewer.reset(&blocks, cx));
    }

    pub(super) fn save_pending(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        let Some(pending) = self.conversation.pending().cloned() else {
            return Ok(());
        };
        let path = self
            .conversation_path(cx)
            .ok_or_else(|| "No workspace is selected.".to_owned())?;
        storage::append(&path, &pending).map_err(|error| error.to_string())?;
        self.conversation.commit();
        self.conversation_error = None;
        self.viewer
            .update(cx, |viewer, cx| viewer.push(&pending, cx));
        Ok(())
    }

    fn load_conversation(&mut self, path: &std::path::Path) {
        match storage::load(path) {
            Ok(loaded) => {
                self.conversation = Conversation::from_blocks(loaded.blocks);
                self.conversation_ready = true;
                self.conversation_error = loaded.warning.map(AgentError::new);
            }
            Err(error) => {
                self.conversation = Conversation::new();
                self.conversation_ready = false;
                self.conversation_error = Some(AgentError::new(format!(
                    "Could not load conversation: {error}"
                )));
            }
        }
    }

    fn submit_prompt(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_send(cx) || text.trim().is_empty() {
            return;
        }
        if self.conversation.pending().is_some()
            && let Err(error) = self.save_pending(cx)
        {
            self.conversation_error = Some(AgentError::new(format!(
                "Could not save conversation: {error}"
            )));
            self.notify(cx);
            return;
        }
        self.composer
            .update(cx, |composer, cx| composer.clear_input(window, cx));
        if !self.send_prompt(text.clone(), cx) {
            self.composer.update(cx, |composer, cx| {
                composer.restore_draft_in(text, window, cx)
            });
        }
    }

    fn send_prompt(&mut self, text: String, cx: &mut Context<Self>) -> bool {
        if !self.can_send(cx) || text.trim().is_empty() {
            return false;
        }
        self.conversation.begin(text.clone());
        let content = vec![acp::ContentBlock::Text(acp::TextContent::new(text))];
        let accepted = self
            .workspace
            .update(cx, |workspace, cx| workspace.prompt(self.id, content, cx));
        if !accepted {
            self.conversation.discard_pending();
            return false;
        }
        self.sync_pending_view(cx);
        self.notify(cx);
        true
    }

    pub(crate) fn open_workspace(
        &mut self,
        record: WorkspaceRecord,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.can_switch_workspace(cx) {
            return false;
        }
        if self.workspace_path(cx).as_deref() == Some(record.path()) {
            return true;
        }
        if self.conversation.pending().is_some()
            && let Err(error) = self.save_pending(cx)
        {
            self.conversation_error = Some(AgentError::new(format!(
                "Could not save conversation: {error}"
            )));
            self.notify(cx);
            return false;
        }
        self.discard_draft(cx);
        self.conversation = Conversation::new();
        self.conversation_ready = true;
        self.conversation_error = None;
        self.reset_conversation_view(cx);
        if !self
            .workspace
            .update(cx, |workspace, cx| workspace.open(record, cx))
        {
            return false;
        }
        if let Some(path) = self.conversation_path(cx) {
            self.load_conversation(&path);
        }
        self.reset_conversation_view(cx);
        self.notify(cx);
        true
    }

    fn on_workspace_event(&mut self, event: WorkspaceEvent, cx: &mut Context<Self>) {
        match event {
            WorkspaceEvent::StateChanged => self.notify(cx),
            WorkspaceEvent::PromptSent { chat } if chat == self.id => {
                self.sync_pending_view(cx);
                cx.notify();
            }
            WorkspaceEvent::AnswerChunk { chat, text } if chat == self.id => {
                self.conversation.append_answer(&text);
                self.sync_pending_view(cx);
                cx.notify();
            }
            WorkspaceEvent::TurnFinished { chat } if chat == self.id => {
                if let Err(error) = self.save_pending(cx) {
                    self.conversation_error = Some(AgentError::new(format!(
                        "Could not save conversation: {error}"
                    )));
                }
                self.sync_pending_view(cx);
                cx.notify();
            }
            WorkspaceEvent::Disconnected { chat } if chat == self.id => {
                if let Err(error) = self.save_pending(cx) {
                    self.conversation_error = Some(AgentError::new(format!(
                        "Could not save conversation: {error}"
                    )));
                }
                self.sync_pending_view(cx);
                cx.notify();
            }
            WorkspaceEvent::PromptRestored { chat, draft } if chat == self.id => {
                self.conversation.discard_pending();
                self.viewer
                    .update(cx, |viewer, cx| viewer.discard_pending(cx));
                self.restore_draft_text(draft, cx);
            }
            _ => {}
        }
    }

    pub(super) fn dismiss_permission_or_cancel_turn(&mut self, cx: &mut Context<Self>) {
        let chat = self.id;
        self.workspace.update(cx, |workspace, cx| {
            workspace.dismiss_permission_or_cancel_turn(chat, cx)
        });
    }
}

impl Focusable for Chat {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.composer.read(cx).focus_handle(cx)
    }
}
