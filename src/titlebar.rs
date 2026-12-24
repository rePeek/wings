use gpui_kit::{
    base::StyledExt,
    component::{
        IconName, Sizable, TitleBar,
        button::{Button, ButtonVariants},
    },
    *,
};

use crate::keys::ToggleSidebar;

pub(crate) fn render(sidebar_visible: bool) -> impl IntoElement {
    let icon = if sidebar_visible {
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
                    .icon(icon)
                    .accessibility_label("Toggle sidebar")
                    .tooltip("Toggle sidebar")
                    .on_click(|_, window, cx| {
                        window.dispatch_action(Box::new(ToggleSidebar), cx);
                    }),
            )
            .child(div().font_semibold().flex_shrink_0().child("Wings")),
    )
}
