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

/// Reading width for prose. A design token for now; it becomes a setting later.
pub(crate) const READING_WIDTH: f32 = 820.;

/// One transcript row. Retained so streaming text keeps its identity and place.
pub(crate) struct MessageView {
    pub(crate) row: Row,
    open: bool,
    remeasure: Option<(WeakEntity<MessageScrollerState>, usize)>,
}

impl MessageView {
    pub(crate) fn new(row: Row, scroll: WeakEntity<MessageScrollerState>, row_ix: usize) -> Self {
        // Reasoning and tool calls stay folded so answers read like a document.
        Self {
            row,
            open: false,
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

/// Fold header wording; user and assistant text need no label at all.
fn label(kind: &RowKind) -> Option<String> {
    match kind {
        RowKind::User | RowKind::Answer => None,
        RowKind::Reasoning => Some("Thinking".into()),
        RowKind::Tool(tool) if tool.failed => Some(format!("Tool · {} · failed", tool.name)),
        RowKind::Tool(tool) => Some(format!("Tool · {}", tool.name)),
        RowKind::Stopped { replied: true } => Some("Stopped".into()),
        RowKind::Stopped { replied: false } => Some("Stopped before replying".into()),
    }
}

fn is_foldable(kind: &RowKind) -> bool {
    matches!(kind, RowKind::Reasoning | RowKind::Tool(_))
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
        let failed = matches!(&self.row.kind, RowKind::Tool(tool) if tool.failed);
        let text = |id: &SharedString| {
            TextView::markdown(id.clone(), self.markdown())
                .selectable(true)
                .w_full()
                .min_w_0()
        };
        let body = if matches!(self.row.kind, RowKind::Stopped { .. }) {
            div()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(heading.unwrap_or_default())
                .into_any_element()
        } else if is_foldable(&self.row.kind) {
            let open = self.open;
            let color = if failed {
                cx.theme().danger
            } else {
                cx.theme().muted_foreground
            };
            Collapsible::new()
                .open(open)
                .child(
                    Button::new(SharedString::from(format!("{}-fold", self.row.id)))
                        .ghost()
                        .text_color(color)
                        .label(format!(
                            "{} {}",
                            if open { "▾" } else { "▸" },
                            heading.unwrap_or_default()
                        ))
                        .on_click(cx.listener(|this, _, _, cx| this.toggle(cx))),
                )
                .content(div().child(text(&id)))
                .into_any_element()
        } else {
            text(&id).into_any_element()
        };

        let mut row = div().flex().flex_col().gap_2();
        if matches!(self.row.kind, RowKind::User) {
            // Only the user turn gets a surface; answers read as documents.
            row = row
                .p_3()
                .bg(cx.theme().muted)
                .rounded(cx.theme().radius)
                .w_full();
        }
        // Keep prose at a readable measure inside the full-width viewport.
        div()
            .id(SharedString::from(format!("{}-row", self.row.id)))
            .w_full()
            .flex()
            .justify_center()
            .py_3()
            .child(
                div()
                    .w_full()
                    .max_w(px(READING_WIDTH))
                    .px_4()
                    .child(row.child(body)),
            )
    }
}
