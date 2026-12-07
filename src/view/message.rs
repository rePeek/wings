use crate::runtime::{Row, RowKind, ToolCall};
use gpui_kit::{
    component::{ActiveTheme, text::TextView},
    *,
};
pub(crate) struct MessageView {
    pub(crate) row: Row,
}
impl MessageView {
    /// The row as Markdown. A tool call shows its arguments, then what the
    /// tool answered.
    fn markdown(&self) -> String {
        match &self.row.kind {
            RowKind::Tool(tool) => tool_markdown(tool),
            _ => self.row.text.clone(),
        }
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
        let label = self.row.kind.label();
        div()
            .id(SharedString::from(self.row.id.clone()))
            .p_4()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(label),
            )
            .child(TextView::markdown(
                SharedString::from(self.row.id.clone()),
                self.markdown(),
            ))
    }
}
