use super::{content_width, surface};
use crate::chat::ChatId;
use crate::chat::conversation::{Block, BlockId};
use gpui_kit::{
    component::{
        ActiveTheme, IconName, Sizable,
        button::{Button, ButtonVariants},
        clipboard::Clipboard,
        message_scroller::MessageScrollerState,
        text::TextView,
    },
    prelude::FluentBuilder as _,
    *,
};

#[derive(Clone)]
pub(crate) enum CardEvent {
    OpenBranch(ChatId),
}

impl EventEmitter<CardEvent> for Card {}

pub(crate) struct Card {
    block: Block,
    collapsed: bool,
    streaming: bool,
    scroll: WeakEntity<MessageScrollerState>,
    row: usize,
}

impl Card {
    pub(super) fn new(
        block: Block,
        scroll: WeakEntity<MessageScrollerState>,
        row: usize,
        streaming: bool,
    ) -> Self {
        Self {
            block,
            collapsed: false,
            streaming,
            scroll,
            row,
        }
    }

    pub(super) fn block_id(&self) -> &BlockId {
        &self.block.id
    }

    pub(super) fn set_block(&mut self, block: Block, row: usize, streaming: bool) -> bool {
        let mut changed = self.row != row;
        if self.block != block {
            self.block = block;
            changed = true;
        }
        if self.set_streaming(streaming) {
            changed = true;
        }
        changed
    }

    pub(super) fn set_streaming(&mut self, streaming: bool) -> bool {
        if self.streaming == streaming {
            return false;
        }
        self.streaming = streaming;
        if streaming && self.collapsed {
            self.collapsed = false;
        }
        true
    }

    pub(super) fn set_collapsed(&mut self, collapsed: bool, cx: &mut Context<Self>) {
        if self.streaming || self.collapsed == collapsed {
            return;
        }
        self.collapsed = collapsed;
        self.remeasure(cx);
        cx.notify();
    }

    fn remeasure(&self, cx: &mut Context<Self>) {
        let row = self.row;
        self.scroll
            .update(cx, |scroll, cx| {
                scroll.remeasure_items(row..row + 1, cx);
            })
            .ok();
    }

    fn render_body(&self) -> Option<AnyElement> {
        if self.block.answer.trim().is_empty() {
            return None;
        }
        let id = SharedString::from(format!("card-answer-{}", self.block.id));
        let answer = SharedString::from(self.block.answer.clone());
        let text = if self.collapsed {
            TextView::markdown(id, answer).selectable(false)
        } else {
            TextView::markdown(id, answer).selectable(true)
        };
        Some(
            text.w_full()
                .min_w_0()
                .when(self.collapsed, |this| this.max_lines(3))
                .into_any_element(),
        )
    }

    fn render_footer(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let branches = (!self.block.branches.is_empty()).then(|| {
            let mut row = div().flex().flex_wrap().items_center().gap_1();
            for (index, target) in self.block.branches.iter().copied().enumerate() {
                row = row.child(
                    Button::new(SharedString::from(format!(
                        "card-branch-{}-{index}",
                        self.block.id
                    )))
                    .ghost()
                    .xsmall()
                    .label(format!("Branch {}", index + 1))
                    .tooltip(format!("Open branch {target}"))
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(CardEvent::OpenBranch(target));
                    })),
                );
            }
            row.into_any_element()
        });
        let copy = (!self.collapsed && !self.block.answer.trim().is_empty()).then(|| {
            Clipboard::new(SharedString::from(format!("card-copy-{}", self.block.id)))
                .value(SharedString::from(self.block.answer.clone()))
                .tooltip("Copy")
                .into_any_element()
        });
        if branches.is_none() && copy.is_none() {
            return None;
        }
        let mut footer = div().flex().items_center().gap_2();
        if let Some(branches) = branches {
            footer = footer.child(branches);
        }
        if let Some(copy) = copy {
            footer = footer.child(div().ml_auto().child(copy));
        }
        Some(footer.into_any_element())
    }
}

impl Render for Card {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let id = self.block.id.clone();
        let streaming = self.streaming;
        let collapsed = self.collapsed;
        let prompt = div().flex_1().min_w_0().child(
            TextView::markdown(
                SharedString::from(format!("card-question-{id}")),
                SharedString::from(self.block.question.clone()),
            )
            .selectable(true)
            .w_full()
            .min_w_0(),
        );
        let toggle = Button::new(SharedString::from(format!("card-toggle-{id}")))
            .ghost()
            .xsmall()
            .icon(if collapsed {
                IconName::ChevronDown
            } else {
                IconName::ChevronUp
            })
            .tooltip(if collapsed { "Expand" } else { "Collapse" })
            .accessibility_label(if collapsed { "Expand" } else { "Collapse" })
            .on_click(cx.listener(|this, _, _, cx| {
                if !this.streaming {
                    let collapsed = !this.collapsed;
                    this.set_collapsed(collapsed, cx);
                }
            }));
        let header = div()
            .flex()
            .w_full()
            .items_start()
            .gap_2()
            .child(prompt)
            .child(div().flex_shrink_0().ml_auto().child(toggle));
        let body = self.render_body();
        let divider = body.is_some();
        let footer = self.render_footer(cx);
        let _ = streaming;
        div()
            .id(SharedString::from(format!("card-row-{id}")))
            .w_full()
            .flex()
            .justify_center()
            .child(
                div().w_full().max_w(content_width(cx)).child(
                    surface(cx)
                        .id(SharedString::from(format!("card-{id}")))
                        .child(header)
                        .children(divider.then(|| div().w_full().h(px(1.)).bg(cx.theme().border)))
                        .children(body)
                        .children(footer),
                ),
            )
            .into_any_element()
    }
}
