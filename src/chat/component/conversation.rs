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
use std::rc::Rc;

const CONNECTOR_HEIGHT: f32 = 16.0;

pub(crate) struct ConversationView {
    cards: Rc<Vec<Entity<Card>>>,
    scroll: Entity<MessageScrollerState>,
    empty_text: Option<SharedString>,
    pending: Option<BlockId>,
    links: Rc<Vec<bool>>,
}

impl ConversationView {
    pub(crate) fn new(cx: &mut Context<Self>) -> Self {
        Self {
            cards: Rc::new(Vec::new()),
            scroll: cx.new(|cx| MessageScrollerState::new(0, cx)),
            empty_text: None,
            pending: None,
            links: Rc::new(Vec::new()),
        }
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
        let next = blocks
            .iter()
            .enumerate()
            .map(|(row, block)| cx.new(|_| Card::new(block.clone(), scroll.clone(), row, false)))
            .collect::<Vec<_>>();
        let mut links = blocks
            .windows(2)
            .map(|pair| pair[1].parents.contains(&pair[0].id))
            .collect::<Vec<_>>();
        if next_len > 0 {
            links.push(false);
        }
        self.links = Rc::new(links);
        self.cards = Rc::new(next);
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
            self.update_card(&card, block, old_len - 1, false, cx);
            if self.pending.as_ref() == Some(&block.id) {
                self.pending = None;
            }
            cx.notify();
            return;
        }
        self.append(block, false, cx);
    }

    pub(crate) fn update_pending(
        &mut self,
        block: &Block,
        streaming: bool,
        cx: &mut Context<Self>,
    ) {
        let old_len = self.cards.len();
        if let Some(card) = self.cards.last().cloned()
            && card.read(cx).block_id() == &block.id
        {
            self.update_card(&card, block, old_len - 1, streaming, cx);
        } else {
            if let Some(previous) = self.cards.last().cloned() {
                previous.update(cx, |card, cx| card.set_collapsed(true, cx));
            }
            self.append(block, streaming, cx);
        }
        self.pending = Some(block.id.clone());
        cx.notify();
    }

    pub(crate) fn finish_pending(&mut self, cx: &mut Context<Self>) {
        let Some(card) = self.cards.last().cloned() else {
            return;
        };
        let row = self.cards.len() - 1;
        let changed = card.update(cx, |card, cx| {
            let changed = card.set_streaming(false);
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
        let mut links = (*self.links).clone();
        links.pop();
        let prev_changed = if let Some(last) = links.last_mut() {
            *last = false;
            true
        } else {
            false
        };
        self.links = Rc::new(links);
        self.scroll.update(cx, |scroll, cx| {
            scroll.splice(old_len - 1..old_len, 0, cx);
        });
        if prev_changed {
            self.remeasure(old_len - 2, cx);
        }
        cx.notify();
    }

    fn append(&mut self, block: &Block, streaming: bool, cx: &mut Context<Self>) {
        let row = self.cards.len();
        let connected = row > 0
            && self
                .cards
                .last()
                .is_some_and(|previous| block.parents.contains(previous.read(cx).block_id()));
        let scroll = self.scroll.downgrade();
        let card = cx.new(|_| Card::new(block.clone(), scroll, row, streaming));
        let mut next = (*self.cards).clone();
        next.push(card);
        self.cards = Rc::new(next);
        let mut links = (*self.links).clone();
        if let Some(link) = links.last_mut() {
            *link = connected;
        }
        links.push(false);
        self.links = Rc::new(links);
        self.scroll.update(cx, |scroll, cx| {
            scroll.splice(row..row, 1, cx);
            if row > 0 {
                scroll.remeasure_items(row - 1..row, cx);
            }
            scroll.remeasure_items(row..row + 1, cx);
        });
    }

    fn update_card(
        &self,
        card: &Entity<Card>,
        block: &Block,
        row: usize,
        streaming: bool,
        cx: &mut Context<Self>,
    ) {
        let changed = card.update(cx, |card, cx| {
            let changed = card.set_block(block.clone(), row, streaming);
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
        let links = self.links.clone();
        MessageScroller::new("conversation", self.scroll.clone(), move |ix, _, cx| {
            let connected = links.get(ix).copied().unwrap_or(false);
            let row = div()
                .w_full()
                .flex()
                .flex_col()
                .items_center()
                .child(cards[ix].clone());
            if connected {
                row.child(render_connector(cx))
            } else {
                row
            }
        })
        .with_row_style(StyleRefinement::default().pb(px(0.)))
        .size_full()
        .into_any_element()
    }
}

fn render_connector(cx: &App) -> impl IntoElement {
    div()
        .w_full()
        .h(px(CONNECTOR_HEIGHT))
        .flex()
        .justify_center()
        .child(div().w(px(1.0)).h_full().bg(cx.theme().border))
}
