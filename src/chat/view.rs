use super::card::{Card, CardIndex};
use crate::chat::{Chat, ChatStatus, Message, Role, TranscriptChange};
use crate::keys::DismissPermissionOrCancelTurn;
use gpui_kit::{
    component::{ActiveTheme, message_scroller::MessageScroller},
    *,
};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

pub(super) const CONTENT_WIDTH: f32 = 880.;
pub(super) const CONTENT_RADIUS: f32 = 4.;

pub(super) fn surface(cx: &App) -> Div {
    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .rounded(px(CONTENT_RADIUS))
        .border_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().popover)
        .p_4()
        .gap_2()
}

impl Chat {
    pub(super) fn status_text(&self) -> Option<&'static str> {
        match self.status {
            ChatStatus::Loading if self.session_id.is_none() => Some("Starting session…"),
            ChatStatus::Loading => Some("Restoring session…"),
            ChatStatus::Executing => Some("Generating…"),
            ChatStatus::Cancelling => Some("Stopping…"),
            ChatStatus::Disconnected => Some("Disconnected · send a message to reconnect"),
            ChatStatus::Configuring | ChatStatus::Idle => None,
        }
    }

    pub(crate) fn sync_messages(&mut self, messages: &[Arc<Message>], cx: &mut Context<Self>) {
        let old_cards = self.cards.clone();
        let old_index = self.card_index.clone();
        let old_by_start: HashMap<usize, Entity<Card>> = old_index
            .starts()
            .iter()
            .copied()
            .zip(old_cards.iter().cloned())
            .collect();
        let next_index = CardIndex::from_messages(messages);
        let next_len = next_index.len();
        let mut remeasure = Vec::new();
        let mut next = Vec::with_capacity(next_len);
        for row in 0..next_len {
            let range = next_index.range(row);
            let slice = messages[range].to_vec();
            if let Some(card) = old_by_start.get(&next_index.start(row)).cloned() {
                let changed = card.update(cx, |card, cx| {
                    let changed = card.set_messages(slice, row);
                    if changed {
                        cx.notify();
                    }
                    changed
                });
                if changed {
                    remeasure.push(row);
                }
                next.push(card);
            } else {
                let scroll = self.scroll.downgrade();
                next.push(cx.new(|_| Card::new(slice, scroll, row)));
            }
        }
        let prefix = next
            .iter()
            .zip(old_cards.iter())
            .take_while(|(a, b)| a == b)
            .count();
        let old_len = old_cards.len();
        self.cards = Rc::new(next);
        self.card_index = next_index;
        self.scroll.update(cx, |scroll, cx| {
            if prefix != old_len || next_len != old_len {
                scroll.splice(prefix..old_len, next_len - prefix, cx);
            }
            for row in remeasure {
                scroll.remeasure_items(row..row + 1, cx);
            }
        });
        cx.notify();
    }

    pub(crate) fn reload_messages(&mut self, cx: &mut Context<Self>) {
        let messages = self.transcript.shared();
        self.sync_messages(&messages, cx);
    }

    pub(crate) fn apply_transcript_change(
        &mut self,
        change: TranscriptChange,
        cx: &mut Context<Self>,
    ) {
        let (index, appended) = match change {
            TranscriptChange::Reset => return self.reload_messages(cx),
            TranscriptChange::Appended { index } => (index, true),
            TranscriptChange::Updated { index } => (index, false),
        };
        let messages = self.transcript.shared();
        let Some(message) = messages.get(index).cloned() else {
            return self.reload_messages(cx);
        };
        if appended && index == self.card_index.message_len() {
            return self.append_card(&message, index, cx);
        }
        if index >= self.card_index.message_len() {
            return self.reload_messages(cx);
        }
        let Some(row) = self.card_index.card_for(index) else {
            return self.reload_messages(cx);
        };
        let range = self.card_index.range(row);
        let slice = messages[range].to_vec();
        let card = self.cards[row].clone();
        let changed = card.update(cx, |card, cx| {
            let changed = card.set_messages(slice, row);
            if changed {
                cx.notify();
            }
            changed
        });
        self.card_index.set_len(messages.len());
        if changed {
            self.scroll.update(cx, |scroll, cx| {
                scroll.remeasure_items(row..row + 1, cx);
            });
        }
        cx.notify();
    }

    fn append_card(&mut self, message: &Arc<Message>, index: usize, cx: &mut Context<Self>) {
        let messages = self.transcript.shared();
        if message.role == Role::User || self.cards.is_empty() {
            let start = if self.cards.is_empty() { 0 } else { index };
            let slice = messages[start..].to_vec();
            let row = self.cards.len();
            let scroll = self.scroll.downgrade();
            let card = cx.new(|_| Card::new(slice, scroll, row));
            let mut cards = self.cards.as_ref().clone();
            cards.push(card);
            self.cards = Rc::new(cards);
            self.card_index.push(start, messages.len());
            self.scroll
                .update(cx, |scroll, cx| scroll.splice(row..row, 1, cx));
            cx.notify();
            return;
        }
        let row = self.cards.len() - 1;
        let start = self.card_index.start(row);
        let slice = messages[start..].to_vec();
        let card = self.cards[row].clone();
        let changed = card.update(cx, |card, cx| {
            let changed = card.set_messages(slice, row);
            if changed {
                cx.notify();
            }
            changed
        });
        self.card_index.set_len(messages.len());
        if changed {
            self.scroll.update(cx, |scroll, cx| {
                scroll.remeasure_items(row..row + 1, cx);
            });
        }
        cx.notify();
    }

    fn render_transcript(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.cards.is_empty() {
            return div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .px_4()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .children(self.status_text())
                .into_any_element();
        }
        let cards = self.cards.clone();
        MessageScroller::new("transcript", self.scroll.clone(), move |ix, _, _| {
            cards[ix].clone()
        })
        .size_full()
        .into_any_element()
    }
}

impl Render for Chat {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(draft) = self.pending_draft.take() {
            self.input
                .update(cx, |input, cx| input.set_value(draft, window, cx));
        }
        div()
            .key_context("WingsChat")
            .flex()
            .flex_col()
            .size_full()
            .text_color(cx.theme().foreground)
            .on_action(
                cx.listener(|this, _: &DismissPermissionOrCancelTurn, _, cx| {
                    this.dismiss_permission_or_cancel_turn(cx)
                }),
            )
            .child(div().flex_1().min_h_0().child(self.render_transcript(cx)))
            .child(self.render_composer(window, cx))
    }
}
