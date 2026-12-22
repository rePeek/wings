use super::Screen;
use gpui_kit::{
    base::StyledExt,
    component::{
        ActiveTheme, IconName, Sizable, TitleBar,
        button::{Button, ButtonVariants},
    },
    *,
};

impl Screen {
    pub(super) fn render_titlebar(
        &self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let sidebar_icon = if self.sidebar_visible(cx) {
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
                        .on_click(
                            cx.listener(|this, _, window, cx| this.toggle_sidebar(window, cx)),
                        ),
                )
                .child(div().font_semibold().flex_shrink_0().child("Wings"))
                .child(
                    div().flex().flex_1().min_w_0().justify_center().child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child("New Chat"),
                    ),
                ),
        )
    }
}
