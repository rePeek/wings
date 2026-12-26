use super::{Card, content_width};
use crate::chat::conversation::{Block, BlockId};
use gpui_kit::{
    StyleRefinement,
    component::{
        ActiveTheme,
        message_scroller::{MessageScroller, MessageScrollerState},
    },
    *,
};
use std::collections::HashMap;
use std::rc::Rc;

pub(crate) struct ConversationView {
    blocks: Vec<Block>,
    cards: Rc<Vec<Entity<Card>>>,
    scroll: Entity<MessageScrollerState>,
    empty_text: Option<SharedString>,
}

impl ConversationView {
    pub(crate) fn new(cx: &mut Context<Self>) -> Self {
        Self {
            blocks: Vec::new(),
            cards: Rc::new(Vec::new()),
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

    pub(crate) fn sync_blocks(
        &mut self,
        blocks: &[Block],
        streaming: Option<&BlockId>,
        cx: &mut Context<Self>,
    ) {
        let old_cards = self.cards.clone();
        let old_len = old_cards.len();
        let old_by_id: HashMap<BlockId, Entity<Card>> = old_cards
            .iter()
            .map(|card| (card.read(cx).block_id().clone(), card.clone()))
            .collect();

        let starts_new_pending = blocks.last().is_some_and(|block| {
            streaming == Some(&block.id) && !old_by_id.contains_key(&block.id)
        });
        if starts_new_pending && let Some(previous) = old_cards.last().cloned() {
            previous.update(cx, |card, cx| card.set_collapsed(true, cx));
        }

        let next_len = blocks.len();
        let mut remeasure = Vec::new();
        let mut next = Vec::with_capacity(next_len);
        for (row, block) in blocks.iter().enumerate() {
            let is_streaming = streaming == Some(&block.id);
            if let Some(card) = old_by_id.get(&block.id).cloned() {
                let changed = card.update(cx, |card, cx| {
                    let changed = card.set_block(block.clone(), row, is_streaming);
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
                next.push(cx.new(|_| Card::new(block.clone(), scroll, row, is_streaming)));
                remeasure.push(row);
            }
        }

        let prefix = next
            .iter()
            .zip(old_cards.iter())
            .take_while(|(left, right)| left == right)
            .count();
        self.blocks = blocks.to_vec();
        self.cards = Rc::new(next);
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
        .size_full()
        .with_row_style(StyleRefinement::default().pb(px(8.)))
        .into_any_element()
    }
}
