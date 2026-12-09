use crate::conversation::{Row, RowKind, ToolCard};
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

/// One transcript row. Retained so streaming text keeps its identity and scroll position.
pub(crate) struct MessageView {
    pub(crate) row: Row,
    open: bool,
    remeasure: Option<(WeakEntity<MessageScrollerState>, usize)>,
}

impl MessageView {
    pub(crate) fn new(row: Row, scroll: WeakEntity<MessageScrollerState>, row_ix: usize) -> Self {
        let open = starts_open(&row.kind);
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

    fn markdown(&self) -> String {
        match &self.row.kind {
            RowKind::Tool(tool) => tool_markdown(tool),
            _ => self.row.text.clone(),
        }
    }
}

fn label(kind: &RowKind) -> String {
    match kind {
        RowKind::User => "You".into(),
        RowKind::Answer => "Assistant".into(),
        RowKind::Reasoning => "Thinking".into(),
        RowKind::Tool(tool) if tool.failed => format!("Tool · {} · failed", tool.name),
        RowKind::Tool(tool) => format!("Tool · {}", tool.name),
        RowKind::Stopped { replied: true } => "Stopped".into(),
        RowKind::Stopped { replied: false } => "Stopped before replying".into(),
    }
}

fn is_foldable(kind: &RowKind) -> bool {
    matches!(kind, RowKind::Reasoning | RowKind::Tool(_))
}

fn starts_open(kind: &RowKind) -> bool {
    matches!(kind, RowKind::Tool(tool) if tool.result.is_some() && !is_long(tool))
}

fn is_long(tool: &ToolCard) -> bool {
    tool.arguments.lines().count()
        + tool
            .result
            .as_deref()
            .map_or(0, |text| text.lines().count())
        > 8
}

fn tool_markdown(tool: &ToolCard) -> String {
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
        let heading = label(&self.row.kind);
        let text = |id: &SharedString| {
            TextView::markdown(id.clone(), self.markdown())
                .selectable(true)
                .w_full()
                .min_w_0()
        };
        let failed = matches!(&self.row.kind, RowKind::Tool(tool) if tool.failed);
        let body = if matches!(self.row.kind, RowKind::Stopped { .. }) {
            div()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(heading)
                .into_any_element()
        } else if is_foldable(&self.row.kind) {
            let open = self.open;
            Collapsible::new()
                .open(open)
                .child(
                    Button::new(SharedString::from(format!("{}-fold", self.row.id)))
                        .ghost()
                        .label(format!("{} {heading}", if open { "▾" } else { "▸" }))
                        .on_click(cx.listener(|this, _, _, cx| this.toggle(cx))),
                )
                .content(div().child(text(&id)))
                .into_any_element()
        } else {
            let mut heading = div().text_sm().child(heading);
            heading = if failed {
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
