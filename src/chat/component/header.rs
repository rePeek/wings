use crate::chat::Chat;
use crate::keys::{GoBack, ToggleSidebar};
use gpui_kit::{
    assets::IconName as FullIconName,
    base::InteractiveElementExt,
    component::{
        ActiveTheme, Disableable, Icon, IconName, Sizable,
        button::{Button, ButtonVariants},
        dock::ClosePanel,
    },
    prelude::FluentBuilder,
    *,
};
use std::{cell::Cell, rc::Rc};

fn attach_window_drag(header: Stateful<Div>, should_move: Rc<Cell<bool>>) -> Stateful<Div> {
    let down = should_move.clone();
    let up = should_move.clone();
    header
        .window_control_area(WindowControlArea::Drag)
        .on_mouse_down(MouseButton::Left, move |_, window, _| {
            down.set(!window.default_prevented());
        })
        .on_mouse_up(MouseButton::Left, move |_, _, _| {
            up.set(false);
        })
        .on_mouse_move(move |event, window, cx| {
            if event.pressed_button != Some(MouseButton::Left) {
                should_move.set(false);
                return;
            }
            if should_move.replace(false) {
                cx.stop_active_drag(window);
                window.start_window_move();
            }
        })
        .on_double_click(|_, window, _| {
            if !window.default_prevented() {
                window.zoom_window();
            }
        })
}

fn icon_button(id: &'static str, icon: impl Into<Icon>, label: &'static str) -> Button {
    Button::new(id)
        .ghost()
        .small()
        .w(px(36.))
        .h(px(36.))
        .icon(icon)
        .accessibility_label(label)
        .tooltip(label)
}

pub(crate) fn render(chat: &Chat, cx: &mut Context<Chat>) -> impl IntoElement {
    let show_sidebar_toggle = !chat.sidebar_visible;
    let can_go_back = chat.can_go_back;
    let can_branch = chat.block_actions_allowed(cx) && chat.conversation.blocks().last().is_some();
    let can_close = chat.can_close();
    let drag = chat.drag.clone();
    let focus = chat.focus_handle(cx);
    let chat_for_branch = cx.entity();
    let focus_for_sidebar = focus.clone();
    let focus_for_back = focus.clone();
    let focus_for_close = focus.clone();

    let title_row =
        div()
            .flex()
            .items_center()
            .gap_1()
            .min_w_0()
            .when(show_sidebar_toggle, |this| {
                this.child(
                    icon_button(
                        "chat-sidebar-open",
                        IconName::PanelLeftOpen,
                        "Expand sidebar",
                    )
                    .on_click(move |_, window, cx| {
                        focus_for_sidebar.focus(window, cx);
                        window.dispatch_action(Box::new(ToggleSidebar), cx);
                    }),
                )
            });

    let actions = div()
        .flex()
        .items_center()
        .gap_1()
        .flex_shrink_0()
        .when(can_go_back, |this| {
            this.child(
                icon_button("chat-back", IconName::ArrowLeft, "Back to previous chat").on_click(
                    move |_, window, cx| {
                        focus_for_back.focus(window, cx);
                        window.dispatch_action(Box::new(GoBack), cx);
                    },
                ),
            )
        })
        .child(
            icon_button(
                "chat-branch",
                FullIconName::GitFork,
                "Branch from last message",
            )
            .disabled(!can_branch)
            .on_click(move |_, _, cx| {
                chat_for_branch.update(cx, |chat, cx| chat.branch_latest(cx));
            }),
        )
        .child(
            icon_button("chat-close", IconName::Close, "Close chat")
                .disabled(!can_close)
                .on_click(move |_, window, cx| {
                    focus_for_close.focus(window, cx);
                    window.dispatch_action(Box::new(ClosePanel), cx);
                }),
        );

    let header = div()
        .id("chat-header")
        .flex()
        .w_full()
        .h(px(52.))
        .flex_shrink_0()
        .items_center()
        .justify_between()
        .px_4()
        .bg(cx.theme().background)
        .child(title_row)
        .child(actions);

    attach_window_drag(header, drag)
}
