use super::{Card, content_width};
use crate::chat::transcript::{MessageId, TranscriptChange};
use crate::chat::{Message, Role};
use gpui_kit::{
    StyleRefinement,
    component::{
        ActiveTheme,
        message_scroller::{MessageScroller, MessageScrollerState},
    },
    *,
};
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

#[derive(Clone, Debug, Default)]
pub(super) struct CardIndex {
    starts: Vec<usize>,
    len: usize,
}

impl CardIndex {
    pub(super) fn from_messages(messages: &[Arc<Message>]) -> Self {
        Self::from_roles(messages.iter().map(|message| message.role))
    }

    fn from_roles(roles: impl IntoIterator<Item = Role>) -> Self {
        let mut starts = Vec::new();
        let mut len = 0;
        for role in roles {
            if len == 0 || role == Role::User {
                starts.push(len);
            }
            len += 1;
        }
        Self { starts, len }
    }

    pub(super) fn len(&self) -> usize {
        self.starts.len()
    }

    pub(super) fn message_len(&self) -> usize {
        self.len
    }

    pub(super) fn start(&self, row: usize) -> usize {
        self.starts[row]
    }

    pub(super) fn range(&self, row: usize) -> Range<usize> {
        let start = self.starts[row];
        let end = self.starts.get(row + 1).copied().unwrap_or(self.len);
        start..end
    }

    pub(super) fn card_for(&self, message_index: usize) -> Option<usize> {
        self.starts
            .partition_point(|start| *start <= message_index)
            .checked_sub(1)
    }

    pub(super) fn push(&mut self, start: usize, len: usize) {
        self.starts.push(start);
        self.len = len;
    }

    pub(super) fn set_len(&mut self, len: usize) {
        self.len = len;
    }
}

pub(crate) struct Conversation {
    messages: Vec<Arc<Message>>,
    cards: Rc<Vec<Entity<Card>>>,
    index: CardIndex,
    scroll: Entity<MessageScrollerState>,
    empty_text: Option<SharedString>,
}

impl Conversation {
    pub(crate) fn new(cx: &mut Context<Self>) -> Self {
        Self {
            messages: Vec::new(),
            cards: Rc::new(Vec::new()),
            index: CardIndex::default(),
            scroll: cx.new(|cx| MessageScrollerState::new(0, cx)),
            empty_text: None,
        }
    }

    pub(crate) fn set_empty_text(&mut self, text: Option<SharedString>, cx: &mut Context<Self>) {
        if self.empty_text != text {
            self.empty_text = text;
            cx.notify();
        }
    }

    pub(crate) fn sync_messages(
        &mut self,
        messages: &Arc<Vec<Arc<Message>>>,
        cx: &mut Context<Self>,
    ) {
        let old_cards = self.cards.clone();
        let old_len = self.index.len();
        let old_by_id: HashMap<MessageId, Entity<Card>> = old_cards
            .iter()
            .filter_map(|card| Some((card.read(cx).first_message_id()?, card.clone())))
            .collect();
        let next_index = CardIndex::from_messages(messages);
        let next_len = next_index.len();
        let mut remeasure = Vec::new();
        let mut next = Vec::with_capacity(next_len);

        for row in 0..next_len {
            let slice = messages[next_index.range(row)].to_vec();
            let reused = slice
                .first()
                .and_then(|message| old_by_id.get(&message.id).cloned());
            if let Some(card) = reused {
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
                remeasure.push(row);
            }
        }

        let prefix = next
            .iter()
            .zip(old_cards.iter())
            .take_while(|(a, b)| a == b)
            .count();
        self.cards = Rc::new(next);
        self.index = next_index;
        self.messages = messages.to_vec();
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

    pub(crate) fn apply_transcript_change(
        &mut self,
        messages: &Arc<Vec<Arc<Message>>>,
        change: TranscriptChange,
        cx: &mut Context<Self>,
    ) {
        let (index, appended) = match change {
            TranscriptChange::Reset => return self.sync_messages(messages, cx),
            TranscriptChange::Appended { index } => (index, true),
            TranscriptChange::Updated { index } => (index, false),
        };
        let Some(message) = messages.get(index).cloned() else {
            return self.sync_messages(messages, cx);
        };
        if appended && index == self.index.message_len() {
            return self.append_card(messages, &message, index, cx);
        }
        if index >= self.index.message_len() {
            return self.sync_messages(messages, cx);
        }
        let Some(row) = self.index.card_for(index) else {
            return self.sync_messages(messages, cx);
        };
        let slice = messages[self.index.range(row)].to_vec();
        let card = self.cards[row].clone();
        let changed = card.update(cx, |card, cx| {
            let changed = card.set_messages(slice, row);
            if changed {
                cx.notify();
            }
            changed
        });
        self.index.set_len(messages.len());
        self.messages = messages.to_vec();
        if changed {
            self.scroll.update(cx, |scroll, cx| {
                scroll.remeasure_items(row..row + 1, cx);
            });
        }
        cx.notify();
    }

    fn append_card(
        &mut self,
        messages: &Arc<Vec<Arc<Message>>>,
        message: &Arc<Message>,
        index: usize,
        cx: &mut Context<Self>,
    ) {
        if message.role == Role::User || self.cards.is_empty() {
            let start = if self.cards.is_empty() { 0 } else { index };

            if message.role == Role::User && !self.cards.is_empty() {
                let previous = self.cards.len() - 1;
                let card = self.cards[previous].clone();
                card.update(cx, |card, cx| card.set_collapsed(true, cx));
            }

            let row = self.cards.len();
            let scroll = self.scroll.downgrade();
            let card = cx.new(|_| Card::new(messages[start..].to_vec(), scroll, row));
            let mut cards = self.cards.as_ref().clone();
            cards.push(card);
            self.cards = Rc::new(cards);
            self.messages = messages.to_vec();
            self.index.push(start, messages.len());
            self.scroll
                .update(cx, |scroll, cx| scroll.splice(row..row, 1, cx));
            cx.notify();
            return;
        }

        let row = self.cards.len() - 1;
        let start = self.index.start(row);
        let slice = messages[start..].to_vec();
        let card = self.cards[row].clone();
        let changed = card.update(cx, |card, cx| {
            let changed = card.set_messages(slice, row);
            if changed {
                cx.notify();
            }
            changed
        });
        self.index.set_len(messages.len());
        self.messages = messages.to_vec();
        if changed {
            self.scroll.update(cx, |scroll, cx| {
                scroll.remeasure_items(row..row + 1, cx);
            });
        }
        cx.notify();
    }
}

impl Render for Conversation {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.cards.is_empty() {
            let text = self
                .empty_text
                .clone()
                .unwrap_or_else(|| SharedString::from("Start a conversation."));
            return div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .px_6()
                .child(
                    div()
                        .max_w(content_width(cx))
                        .text_color(cx.theme().muted_foreground)
                        .child(text),
                )
                .into_any_element();
        }

        let cards = self.cards.clone();
        MessageScroller::new("transcript", self.scroll.clone(), move |ix, _, _| {
            cards[ix].clone()
        })
        .size_full()
        .with_row_style(StyleRefinement::default().pb(px(8.)))
        .into_any_element()
    }
}
