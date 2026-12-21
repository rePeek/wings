use super::Screen;
use crate::content::Content;
use gpui_kit::{
    base::StyledExt,
    component::{
        ActiveTheme, IconName, Sizable, TitleBar,
        button::{Button, ButtonVariants},
    },
    *,
};

impl<C: Content> Screen<C> {
    pub(super) fn render_titlebar(
        &self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let title = self.title.clone();
        let sidebar_icon = if self.sidebar_visible {
            IconName::PanelLeftClose
        } else {
            IconName::PanelLeftOpen
        };
        TitleBar::new().child(
            div()
                .flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap_2()
                .child(
                    Button::new("sidebar-toggle")
                        .ghost()
                        .small()
                        .icon(sidebar_icon)
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_sidebar(cx))),
                )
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
