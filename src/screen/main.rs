use super::chat::ChatScreen;
use super::{NewSession, OpenSessions};
use gpui_kit::{
    component::{ActiveTheme, Disableable, button::Button},
    *,
};

/// Everything the window chrome needs from the application.
pub(crate) struct MainScreen {
    pub(crate) status: SharedString,
    pub(crate) error: Option<SharedString>,
    pub(crate) navigation_enabled: bool,
}

/// Lays out the window: header chrome, the conversation screen, and any error line.
pub(crate) fn render(
    screen: MainScreen,
    chat: Entity<ChatScreen>,
    cx: &mut App,
) -> impl IntoElement {
    let danger = cx.theme().danger;
    let border = cx.theme().border;
    let muted = cx.theme().muted_foreground;
    div()
        .key_context("WingsApp")
        .flex()
        .flex_col()
        .size_full()
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .p_3()
                .gap_2()
                .border_b_1()
                .border_color(border)
                .child("Wings")
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_sm()
                        .text_color(muted)
                        .child(screen.status.clone()),
                )
                .child(
                    Button::new("new-session")
                        .label("New session")
                        .disabled(!screen.navigation_enabled)
                        .on_click(|_, window, cx| window.dispatch_action(Box::new(NewSession), cx)),
                )
                .child(
                    Button::new("open-sessions")
                        .label("Sessions…")
                        .disabled(!screen.navigation_enabled)
                        .on_click(|_, window, cx| {
                            window.dispatch_action(Box::new(OpenSessions), cx)
                        }),
                ),
        )
        .children(screen.error.map(|error| {
            div()
                .px_4()
                .pb_3()
                .text_sm()
                .text_color(danger)
                .child(error)
        }))
        .child(div().flex_1().min_h_0().child(chat))
}
