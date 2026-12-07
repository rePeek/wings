use crate::runtime::{Row, RowKind, ToolCall};
use gpui_kit::{
    component::{
        ActiveTheme,
        button::{Button, ButtonVariants},
        collapsible::Collapsible,
        message_scroller::MessageScrollerState,
        text::TextView,
    },
    *,
};
pub(crate) struct MessageView {
    pub(crate) row: Row,
    open: bool,
    // The virtual row this view renders, so folding it can be remeasured.
    remeasure: Option<(WeakEntity<MessageScrollerState>, usize)>,
}
impl MessageView {
    pub(crate) fn new(row: Row, scroll: WeakEntity<MessageScrollerState>, row_ix: usize) -> Self {
        let open = row.kind.starts_open();
        Self {
            row,
            open,
            remeasure: Some((scroll, row_ix)),
        }
    }
    fn toggle(&mut self, cx: &mut Context<Self>) {
        self.open = !self.open;
        if let Some((scroll, row_ix)) = &self.remeasure {
            scroll
                .update(cx, |scroll, cx| {
                    scroll.remeasure_items(*row_ix..*row_ix + 1, cx);
                })
                .ok();
        }
        cx.notify();
    }
    /// The row as Markdown. A tool call shows its arguments, then what the
    /// tool answered.
    fn markdown(&self) -> String {
        match &self.row.kind {
            RowKind::Tool(tool) => tool_markdown(tool),
            _ => self.row.text.clone(),
        }
    }
    fn is_failed(&self) -> bool {
        matches!(&self.row.kind, RowKind::Tool(tool) if tool.failed)
    }
}
fn tool_markdown(tool: &ToolCall) -> String {
    let mut body = format!("```json\n{}\n```", tool.arguments);
    if let Some(result) = &tool.result {
        body.push_str("\n\n");
        body.push_str(result);
    }
    body
}
impl Render for MessageView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let id = SharedString::from(self.row.id.clone());
        let label = self.row.kind.label();
        let text = |id: &SharedString| {
            TextView::markdown(id.clone(), self.markdown())
                .selectable(true)
                .w_full()
                .min_w_0()
        };
        // Reasoning and tool calls fold, as the terminal view keeps them
        // out of the reading line until asked for.
        let body = if matches!(self.row.kind, RowKind::Stopped { .. }) {
            div()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(label)
                .into_any_element()
        } else if self.row.kind.is_foldable() {
            let open = self.open;
            Collapsible::new()
                .open(open)
                .child(
                    Button::new(SharedString::from(format!("{}-fold", self.row.id)))
                        .ghost()
                        .label(format!("{} {label}", if open { "▾" } else { "▸" }))
                        .on_click(cx.listener(|this, _, _, cx| this.toggle(cx))),
                )
                .content(div().child(text(&id)))
                .into_any_element()
        } else {
            let mut heading = div().text_sm().child(label);
            heading = if self.is_failed() {
                heading.text_color(cx.theme().danger)
            } else {
                heading.text_color(cx.theme().muted_foreground)
            };
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(heading)
                .child(text(&id))
                .into_any_element()
        };
        let mut row = div().id(id).p_4().flex().flex_col().gap_2();
        if matches!(self.row.kind, RowKind::User) {
            row = row.bg(cx.theme().muted).rounded(cx.theme().radius);
        }
        row.child(body)
    }
}
