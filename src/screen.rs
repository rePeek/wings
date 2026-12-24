use crate::chat::Chat;
use crate::keys::{FocusContent, NewSession, ToggleSidebar};
use crate::sidebar::Sidebar;
use gpui_kit::{
    base::StyledExt,
    component::{
        ActiveTheme, IconName, Sizable, TitleBar,
        button::{Button, ButtonVariants},
        dock::{DockArea, DockLayout, DockPlacement, DockSkin, PanelStyle, panel_handle},
    },
    *,
};

pub(crate) struct Screen {
    dock: Entity<DockArea>,
    chat: Entity<Chat>,
    _quit: Subscription,
}

impl Screen {
    pub(crate) fn new(
        chat: Entity<Chat>,
        quit: Subscription,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let sidebar = cx.new(Sidebar::new);
        let (dock, skin) = DockSkin::dock_area("wings", Some(1), window, cx);
        skin.set_panel_style(PanelStyle::Auto, cx);
        skin.set_toggle_button_visible(false, cx);
        let left = DockLayout::tabs().panel_view(panel_handle(sidebar), cx);
        let center = DockLayout::tabs().panel_view(panel_handle(chat.clone()), cx);
        dock.update(cx, |dock, cx| {
            dock.set_center(center, window, cx);
            dock.set_dock(DockPlacement::Left, left, window, cx);
            dock.set_dock_size(DockPlacement::Left, px(260.), window, cx);
            dock.set_dock_collapsible(DockPlacement::Left, true, window, cx);
            dock.set_locked(true, window, cx);
        });
        Self {
            dock,
            chat,
            _quit: quit,
        }
    }

    pub(super) fn sidebar_visible(&self, cx: &App) -> bool {
        self.dock.read(cx).is_dock_open(DockPlacement::Left)
    }

    pub(super) fn toggle_sidebar(
        &mut self,
        _: &ToggleSidebar,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dock.update(cx, |dock, cx| {
            dock.toggle_dock(DockPlacement::Left, window, cx);
        });
    }

    pub(super) fn focus_content(
        &mut self,
        _: &FocusContent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.chat.read(cx).focus_handle(cx).focus(window, cx);
    }

    pub(super) fn new_session(
        &mut self,
        _: &NewSession,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.chat.update(cx, |chat, cx| chat.new_conversation(cx));
        self.chat.read(cx).focus_handle(cx).focus(window, cx);
    }
}

impl Render for Screen {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .key_context("WingsApp")
            .size_full()
            .flex()
            .flex_col()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .on_action(cx.listener(Self::toggle_sidebar))
            .on_action(cx.listener(Self::focus_content))
            .on_action(cx.listener(Self::new_session))
            .child(self.render_titlebar(cx))
            .child(div().flex_1().min_h_0().child(self.dock.clone()))
    }
}

impl Screen {
    fn render_titlebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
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
                        .on_click(|_, window, cx| {
                            window.dispatch_action(Box::new(ToggleSidebar), cx);
                        }),
                )
                .child(div().font_semibold().flex_shrink_0().child("Wings")),
        )
    }
}
