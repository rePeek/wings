use super::Screen;
use crate::content::Content;
use gpui_kit::{
    base::StyledExt,
    component::{ActiveTheme, TitleBar},
    *,
};

impl<C: Content> Screen<C> {
    pub(super) fn render_titlebar(
        &self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let title = self.title.clone();
        TitleBar::new().child(
            div()
                .flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap_2()
                .child(div().font_semibold().flex_shrink_0().child("Wings"))
                .child(
                    div().flex().flex_1().min_w_0().justify_center().child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(title),
                    ),
                ),
        )
    }
}
