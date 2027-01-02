use crate::chat::{Chat, component::render_header};
use crate::keys::DismissPermissionOrCancelTurn;
use gpui_kit::{component::ActiveTheme, *};

impl Render for Chat {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .key_context("WingsChat")
            .flex()
            .flex_col()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .on_action(
                cx.listener(|this, _: &DismissPermissionOrCancelTurn, _, cx| {
                    this.dismiss_permission_or_cancel_turn(cx)
                }),
            )
            .child(render_header(self, cx))
            .child(div().flex_1().min_h_0().child(self.viewer.clone()))
            .child(self.composer.clone())
    }
}
