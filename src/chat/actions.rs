use super::conversation::{BlockId, ConversationError, storage};
use super::{Chat, ChatEvent, ChatId};
use crate::workspace::AgentError;
use gpui_kit::{
    component::{
        ActiveTheme, WindowExt,
        button::{Button, ButtonVariants},
        dialog::{DialogAction, DialogClose, DialogFooter},
        input::{Textarea, TextareaState},
    },
    *,
};
use std::cell::Cell;

impl Chat {
    pub(super) fn block_actions_allowed(&self, cx: &App) -> bool {
        self.conversation.pending().is_none()
            && !self.workspace.read(cx).is_streaming_for(self.id)
    }

    fn report_action_error(&mut self, error: impl Into<String>, cx: &mut Context<Self>) {
        self.conversation_error = Some(AgentError::new(error.into()));
        self.notify(cx);
    }

    pub(super) fn fork_block(&mut self, block_id: BlockId, cx: &mut Context<Self>) {
        if !self.block_actions_allowed(cx) {
            return;
        }
        let Some(workspace_path) = self.workspace.read(cx).path().map(ToOwned::to_owned) else {
            return;
        };
        let expected = self.conversation.blocks().to_vec();
        let Some(index) = expected.iter().position(|block| block.id == block_id) else {
            return;
        };
        let branch = ChatId::new();
        let branch_path = storage::path(&workspace_path, branch);
        let mut next = expected.clone();
        next[index].branches.push(branch);
        let updated = next[index].clone();
        if let Err(error) =
            storage::fork(&self.conversation_path, &branch_path, &expected, &next)
        {
            self.report_action_error(error.to_string(), cx);
            return;
        }
        self.conversation.set_blocks(next);
        self.conversation_error = None;
        self.viewer
            .update(cx, |viewer, cx| viewer.replace_block(&updated, cx));
        cx.emit(ChatEvent::OpenBranch {
            chat: self.id,
            branch,
        });
        self.notify(cx);
    }

    pub(super) fn open_edit_dialog(
        &mut self,
        block_id: BlockId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.block_actions_allowed(cx) {
            return;
        }
        let Some(block) = self
            .conversation
            .blocks()
            .iter()
            .find(|block| block.id == block_id)
            .cloned()
        else {
            return;
        };
        let question = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder("Question")
                .auto_grow(2, 6)
                .default_value(block.question)
        });
        let answer = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder("Answer")
                .auto_grow(3, 10)
                .default_value(block.answer)
        });
        let chat = cx.entity().downgrade();
        let initial_focus = Cell::new(true);
        window.open_dialog(cx, move |dialog, window, cx| {
            if initial_focus.replace(false) {
                question.read(cx).focus_handle(cx).focus(window, cx);
            }
            let chat = chat.clone();
            let block_id = block_id.clone();
            let question_value = question.clone();
            let answer_value = answer.clone();
            dialog
                .title("Edit block")
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(
                                    div()
                                        .text_sm()
                                        .text_color(cx.theme().muted_foreground)
                                        .child("Question"),
                                )
                                .child(
                                    Textarea::new(&question)
                                        .appearance(false)
                                        .w_full(),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(
                                    div()
                                        .text_sm()
                                        .text_color(cx.theme().muted_foreground)
                                        .child("Answer"),
                                )
                                .child(
                                    Textarea::new(&answer)
                                        .appearance(false)
                                        .w_full()
                                        .h(px(160.)),
                                ),
                        ),
                )
                .footer(
                    DialogFooter::new()
                        .child(DialogClose::new().trigger(|button| button.label("Cancel")))
                        .child(
                            DialogAction::new()
                                .child(Button::new("block-edit-save").label("Save")),
                        ),
                )
                .on_ok(move |_, _, cx| {
                    let question = question_value.read(cx).value().to_string();
                    let answer = answer_value.read(cx).value().to_string();
                    chat.upgrade().is_none_or(|chat| {
                        chat.update(cx, |chat, cx| {
                            chat.edit_block(block_id.clone(), question, answer, cx)
                        })
                        .is_ok()
                    })
                })
        });
    }

    pub(super) fn edit_block(
        &mut self,
        block_id: BlockId,
        question: String,
        answer: String,
        cx: &mut Context<Self>,
    ) -> Result<(), ConversationError> {
        if !self.block_actions_allowed(cx) {
            let error = ConversationError::new(
                "Block actions are unavailable while a response is running",
            );
            self.report_action_error(error.to_string(), cx);
            return Err(error);
        }
        let expected = self.conversation.blocks().to_vec();
        let Some(index) = expected.iter().position(|block| block.id == block_id) else {
            return Ok(());
        };
        let mut next = expected.clone();
        next[index].question = question;
        next[index].answer = answer;
        if next == expected {
            return Ok(());
        }
        if let Err(error) = storage::replace(&self.conversation_path, &expected, &next) {
            self.report_action_error(error.to_string(), cx);
            return Err(error);
        }
        let updated = next[index].clone();
        self.conversation.set_blocks(next);
        self.conversation_error = None;
        self.viewer
            .update(cx, |viewer, cx| viewer.replace_block(&updated, cx));
        self.notify(cx);
        Ok(())
    }

    pub(super) fn confirm_delete_block(
        &mut self,
        block_id: BlockId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.block_actions_allowed(cx) {
            return;
        }
        let Some(block) = self
            .conversation
            .blocks()
            .iter()
            .find(|block| block.id == block_id)
            .cloned()
        else {
            return;
        };
        if !block.branches.is_empty() {
            self.report_action_error("Cannot delete a block with branches", cx);
            return;
        }
        let chat = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _, _| {
            let chat = chat.clone();
            let block_id = block_id.clone();
            dialog
                .title("Delete block?")
                .child("This removes the block from this conversation.")
                .footer(
                    DialogFooter::new()
                        .child(DialogClose::new().trigger(|button| button.label("Cancel")))
                        .child(
                            DialogAction::new().child(
                                Button::new("block-delete-confirm")
                                    .danger()
                                    .label("Delete"),
                            ),
                        ),
                )
                .on_ok(move |_, _, cx| {
                    chat.upgrade().is_none_or(|chat| {
                        chat.update(cx, |chat, cx| {
                            chat.delete_block(block_id.clone(), cx)
                        })
                        .is_ok()
                    })
                })
        });
    }

    pub(super) fn delete_block(
        &mut self,
        block_id: BlockId,
        cx: &mut Context<Self>,
    ) -> Result<(), ConversationError> {
        if !self.block_actions_allowed(cx) {
            let error = ConversationError::new(
                "Block actions are unavailable while a response is running",
            );
            self.report_action_error(error.to_string(), cx);
            return Err(error);
        }
        let expected = self.conversation.blocks().to_vec();
        let Some(index) = expected.iter().position(|block| block.id == block_id) else {
            return Ok(());
        };
        if !expected[index].branches.is_empty() {
            let error = ConversationError::new("Cannot delete a block with branches");
            self.report_action_error(error.to_string(), cx);
            return Err(error);
        }
        let mut next = expected.clone();
        next.remove(index);
        if let Err(error) = storage::replace(&self.conversation_path, &expected, &next) {
            self.report_action_error(error.to_string(), cx);
            return Err(error);
        }
        self.conversation.set_blocks(next);
        self.conversation_error = None;
        self.viewer
            .update(cx, |viewer, cx| viewer.remove_block(&block_id, cx));
        self.notify(cx);
        Ok(())
    }
}
