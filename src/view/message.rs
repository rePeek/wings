use crate::runtime::Row;
use gpui_kit::{
    component::{ActiveTheme, text::TextView},
    *,
};
pub(crate) struct MessageView {
    pub(crate) row: Row,
}
impl Render for MessageView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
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
                    .child(self.row.role.clone()),
            )
            .child(TextView::markdown(
                SharedString::from(self.row.id.clone()),
                self.row.body.clone(),
            ))
    }
}
