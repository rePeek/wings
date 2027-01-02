use super::{Card, CardEvent, content_width};
use crate::chat::ChatId;
use crate::chat::conversation::{Block, BlockId};
use gpui_kit::{
    StyleRefinement,
    component::{
        ActiveTheme,
        message_scroller::{MessageScroller, MessageScrollerState},
    },
    *,
};
use std::rc::Rc;

#[derive(Clone)]
pub(crate) enum ConversationViewEvent {
    OpenBranch(ChatId),
    Fork(BlockId),
    Delete(BlockId),
    Edit(BlockId),
}

impl EventEmitter<ConversationViewEvent> for ConversationView {}

pub(crate) struct ConversationView {
    cards: Rc<Vec<Entity<Card>>>,
    card_subscriptions: Vec<Subscription>,
    scroll: Entity<MessageScrollerState>,
    empty_text: Option<SharedString>,
    pending: Option<BlockId>,
    actions_enabled: bool,
}

impl ConversationView {
    pub(crate) fn new(cx: &mut Context<Self>) -> Self {
        Self {
            cards: Rc::new(Vec::new()),
            card_subscriptions: Vec::new(),
            scroll: cx.new(|cx| MessageScrollerState::new(0, cx)),
            empty_text: None,
            pending: None,
            actions_enabled: true,
        }
    }

    pub(crate) fn set_actions_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.actions_enabled == enabled {
            return;
        }
        self.actions_enabled = enabled;
        for card in self.cards.iter() {
            card.update(cx, |card, cx| {
                if card.set_actions_enabled(enabled) {
                    cx.notify();
                }
            });
        }
        cx.notify();
    }

    pub(crate) fn set_empty_text(&mut self, text: Option<SharedString>, cx: &mut Context<Self>) {
        if self.empty_text != text {
            self.empty_text = text;
            cx.notify();
        }
    }

    pub(crate) fn reset(&mut self, blocks: &[Block], cx: &mut Context<Self>) {
        let old_len = self.cards.len();
        let next_len = blocks.len();
        let scroll = self.scroll.downgrade();
        let mut subscriptions = Vec::with_capacity(next_len);
        let actions_enabled = self.actions_enabled;
        let next = blocks
            .iter()
            .enumerate()
            .map(|(row, block)| {
                let card = cx.new(|_| {
                    Card::new(
                        block.clone(),
                        scroll.clone(),
                        row,
                        false,
                        false,
                        actions_enabled,
                    )
                });
                subscriptions.push(self.subscribe_card(&card, cx));
                card
            })
            .collect::<Vec<_>>();
        self.cards = Rc::new(next);
        self.card_subscriptions = subscriptions;
        self.pending = None;
        if old_len == 0 && next_len == 0 {
            cx.notify();
            return;
        }
        self.scroll.update(cx, |scroll, cx| {
            scroll.splice(0..old_len, next_len, cx);
            for row in 0..next_len {
                scroll.remeasure_items(row..row + 1, cx);
            }
        });
        cx.notify();
    }

    pub(crate) fn push(&mut self, block: &Block, cx: &mut Context<Self>) {
        let old_len = self.cards.len();
        if let Some(card) = self.cards.last().cloned()
            && card.read(cx).block_id() == &block.id
        {
            self.update_card(&card, block, old_len - 1, false, false, cx);
            if self.pending.as_ref() == Some(&block.id) {
                self.pending = None;
            }
            cx.notify();
            return;
        }
        self.append(block, false, false, cx);
    }

    pub(crate) fn update_pending(
        &mut self,
        block: &Block,
        streaming: bool,
        cx: &mut Context<Self>,
    ) {
        let old_len = self.cards.len();
        self.pending = Some(block.id.clone());
        if let Some(card) = self.cards.last().cloned()
            && card.read(cx).block_id() == &block.id
        {
            self.update_card(&card, block, old_len - 1, streaming, true, cx);
        } else {
            if let Some(previous) = self.cards.last().cloned() {
                previous.update(cx, |card, cx| card.set_collapsed(true, cx));
            }
            self.append(block, streaming, true, cx);
        }
        cx.notify();
    }

    pub(crate) fn finish_pending(&mut self, cx: &mut Context<Self>) {
        self.pending = None;
        let Some(card) = self.cards.last().cloned() else {
            return;
        };
        let row = self.cards.len() - 1;
        let changed = card.update(cx, |card, cx| {
            let changed = card.finish_streaming();
            if changed {
                cx.notify();
            }
            changed
        });
        if changed {
            self.remeasure(row, cx);
            cx.notify();
        }
    }

    pub(crate) fn discard_pending(&mut self, cx: &mut Context<Self>) {
        let Some(pending) = self.pending.take() else {
            return;
        };
        let old_len = self.cards.len();
        if !self
            .cards
            .last()
            .is_some_and(|card| card.read(cx).block_id() == &pending)
        {
            return;
        }
        let mut next = (*self.cards).clone();
        next.pop();
        self.cards = Rc::new(next);
        self.card_subscriptions.pop();
        self.scroll.update(cx, |scroll, cx| {
            scroll.splice(old_len - 1..old_len, 0, cx);
        });
        cx.notify();
    }

    pub(crate) fn replace_block(&mut self, block: &Block, cx: &mut Context<Self>) {
        let Some(row) = self
            .cards
            .iter()
            .position(|card| card.read(cx).block_id() == &block.id)
        else {
            return;
        };
        let card = self.cards[row].clone();
        self.update_card(&card, block, row, false, false, cx);
    }

    pub(crate) fn remove_block(&mut self, id: &BlockId, cx: &mut Context<Self>) {
        let Some(row) = self
            .cards
            .iter()
            .position(|card| card.read(cx).block_id() == id)
        else {
            return;
        };
        let mut next = (*self.cards).clone();
        next.remove(row);
        for (new_row, card) in next.iter().enumerate().skip(row) {
            card.update(cx, |card, _| card.set_row(new_row));
        }
        self.cards = Rc::new(next);
        let _ = self.card_subscriptions.remove(row);
        if self.pending.as_ref() == Some(id) {
            self.pending = None;
        }
        self.scroll.update(cx, |scroll, cx| {
            scroll.splice(row..row + 1, 0, cx);
        });
        cx.notify();
    }

    fn append(&mut self, block: &Block, streaming: bool, pending: bool, cx: &mut Context<Self>) {
        let row = self.cards.len();
        let scroll = self.scroll.downgrade();
        let actions_enabled = self.actions_enabled;
        let card = cx.new(|_| {
            Card::new(
                block.clone(),
                scroll,
                row,
                streaming,
                pending,
                actions_enabled,
            )
        });
        let subscription = self.subscribe_card(&card, cx);
        let mut next = (*self.cards).clone();
        next.push(card);
        self.cards = Rc::new(next);
        self.card_subscriptions.push(subscription);
        self.scroll.update(cx, |scroll, cx| {
            scroll.splice(row..row, 1, cx);
            scroll.remeasure_items(row..row + 1, cx);
        });
    }

    fn subscribe_card(&self, card: &Entity<Card>, cx: &mut Context<Self>) -> Subscription {
        cx.subscribe(card, |_, _, event: &CardEvent, cx| match event {
            CardEvent::OpenBranch(chat) => {
                cx.emit(ConversationViewEvent::OpenBranch(*chat));
            }
            CardEvent::Fork(block) => cx.emit(ConversationViewEvent::Fork(block.clone())),
            CardEvent::Delete(block) => cx.emit(ConversationViewEvent::Delete(block.clone())),
            CardEvent::Edit(block) => cx.emit(ConversationViewEvent::Edit(block.clone())),
        })
    }

    fn update_card(
        &self,
        card: &Entity<Card>,
        block: &Block,
        row: usize,
        streaming: bool,
        pending: bool,
        cx: &mut Context<Self>,
    ) {
        let changed = card.update(cx, |card, cx| {
            let changed = card.set_block(block.clone(), row, streaming, pending);
            if changed {
                cx.notify();
            }
            changed
        });
        if changed {
            self.remeasure(row, cx);
            cx.notify();
        }
    }

    fn remeasure(&self, row: usize, cx: &mut Context<Self>) {
        self.scroll.update(cx, |scroll, cx| {
            scroll.remeasure_items(row..row + 1, cx);
        });
    }
}

impl Render for ConversationView {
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
        MessageScroller::new("conversation", self.scroll.clone(), move |ix, _, _| {
            cards[ix].clone()
        })
        .with_row_style(StyleRefinement::default().pb(px(8.)))
        .size_full()
        .into_any_element()
    }
}
