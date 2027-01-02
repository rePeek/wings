mod actions;
pub(crate) mod component;
pub(crate) mod conversation;
mod view;

use self::component::{
    Composer, ComposerEvent, ComposerProps, ConversationView, ConversationViewEvent,
};
use self::conversation::{Conversation, storage};
use crate::pane::PaneContent;
use crate::workspace::{AgentError, ChatStatus, Workspace, WorkspaceEvent};
use agent_client_protocol::v1::schema as acp;
use gpui_kit::*;
use serde::{Deserialize, Serialize};
use std::{cell::Cell, fmt, path::PathBuf, rc::Rc};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub(crate) struct ChatId(uuid::Uuid);

impl fmt::Display for ChatId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl ChatId {
    pub(crate) fn new() -> Self {
        Self(uuid::Uuid::now_v7())
    }
}

#[derive(Clone)]
pub(crate) enum ChatEvent {
    OpenBranch { chat: ChatId, branch: ChatId },
}

impl EventEmitter<ChatEvent> for Chat {}

pub(crate) struct Chat {
    id: ChatId,
    workspace: Entity<Workspace>,
    conversation_path: PathBuf,
    conversation: Conversation,
    conversation_ready: bool,
    conversation_error: Option<AgentError>,
    viewer: Entity<ConversationView>,
    composer: Entity<Composer>,
    sidebar_visible: bool,
    can_go_back: bool,
    drag: Rc<Cell<bool>>,
    _viewer: Subscription,
    _composer: Subscription,
    _workspace: Subscription,
}

impl Chat {
    pub(crate) fn new(
        id: ChatId,
        workspace: Entity<Workspace>,
        conversation_path: PathBuf,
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
        let viewer_subscription =
            cx.subscribe_in(&viewer, window, |this, _, event, window, cx| match event {
                ConversationViewEvent::OpenBranch(branch) => {
                    cx.emit(ChatEvent::OpenBranch {
                        chat: this.id,
                        branch: *branch,
                    });
                }
                ConversationViewEvent::Fork(block) => this.fork_block(block.clone(), cx),
                ConversationViewEvent::Edit(block) => {
                    this.open_edit_dialog(block.clone(), window, cx)
                }
                ConversationViewEvent::Delete(block) => {
                    this.confirm_delete_block(block.clone(), window, cx)
                }
            });
        let mut chat = Self {
            id,
            workspace,
            conversation_path: conversation_path.clone(),
            conversation: Conversation::new(),
            conversation_ready: true,
            conversation_error: None,
            viewer,
            composer,
            sidebar_visible: true,
            can_go_back: false,
            drag: Rc::new(Cell::new(false)),
            _viewer: viewer_subscription,
            _composer: composer_subscription,
            _workspace: workspace_subscription,
        };
        chat.load_conversation(&conversation_path);
        chat.reset_conversation_view(cx);
        chat.sync_views(cx);
        chat
    }

    pub(crate) fn has_draft(&self, cx: &App) -> bool {
        !self.composer.read(cx).draft_text(cx).trim().is_empty()
    }

    pub(crate) fn can_close(&self) -> bool {
        self.conversation.pending().is_none()
    }

    pub(crate) fn set_chrome(
        &mut self,
        sidebar_visible: bool,
        can_go_back: bool,
        cx: &mut Context<Self>,
    ) {
        if self.sidebar_visible != sidebar_visible || self.can_go_back != can_go_back {
            self.sidebar_visible = sidebar_visible;
            self.can_go_back = can_go_back;
            cx.notify();
        }
    }

    pub(super) fn branch_latest(&mut self, cx: &mut Context<Self>) {
        if !self.block_actions_allowed(cx) {
            return;
        }
        if let Some(block) = self.conversation.blocks().last().cloned() {
            self.fork_block(block.id, cx);
        }
    }

    pub(crate) fn flush_pending(&mut self, cx: &mut Context<Self>) -> bool {
        if self.conversation.pending().is_none() {
            return true;
        }
        match self.save_pending(cx) {
            Ok(()) => {
                self.notify(cx);
                true
            }
            Err(error) => {
                self.conversation_error = Some(AgentError::new(format!(
                    "Could not save conversation: {error}"
                )));
                self.notify(cx);
                false
            }
        }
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
        let actions_enabled = self.block_actions_allowed(cx);
        self.viewer.update(cx, |viewer, cx| {
            viewer.set_empty_text(empty_text, cx);
            viewer.set_actions_enabled(actions_enabled, cx);
        });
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
        let actions_enabled = self.block_actions_allowed(cx);
        self.viewer.update(cx, |viewer, cx| {
            viewer.set_actions_enabled(actions_enabled, cx);
            match pending {
                Some(block) => viewer.update_pending(&block, streaming, cx),
                None => viewer.finish_pending(cx),
            }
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
        storage::append(&self.conversation_path, &pending).map_err(|error| error.to_string())?;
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
        if !self.flush_pending(cx) {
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

impl PaneContent for Chat {
    const NAME: &'static str = "chat";

    fn title(&self, _: &App) -> SharedString {
        "Chat".into()
    }

    fn can_close(&self, _: &App) -> bool {
        Chat::can_close(self)
    }
}
