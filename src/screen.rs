use crate::keys::{FocusContent, NewSession, ToggleSidebar};
use gpui_kit::{
    base::StyledExt,
    component::{
        ActiveTheme, IconName, Sizable, TitleBar,
        button::{Button, ButtonVariants},
        dock::{DockArea, DockLayout, DockPlacement, DockSkin, Panel, PanelStyle, panel_handle},
    },
    *,
};

pub(crate) struct Screen {
    dock: Entity<DockArea>,
    _quit: Subscription,
}

impl Screen {
    pub(crate) fn new<L, C>(
        sidebar: Entity<L>,
        content: Entity<C>,
        quit: Subscription,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self
    where
        L: Panel + 'static,
        C: Panel + 'static,
    {
        let (dock, skin) = DockSkin::dock_area("wings", Some(1), window, cx);
        skin.set_panel_style(PanelStyle::Auto, cx);
        skin.set_toggle_button_visible(false, cx);
        let left = DockLayout::tabs().panel_view(panel_handle(sidebar), cx);
        let center = DockLayout::tabs().panel_view(panel_handle(content), cx);
        dock.update(cx, |dock, cx| {
            dock.set_center(center, window, cx);
            dock.set_dock(DockPlacement::Left, left, window, cx);
            dock.set_dock_size(DockPlacement::Left, px(260.), window, cx);
            dock.set_dock_collapsible(DockPlacement::Left, true, window, cx);
            dock.set_locked(true, window, cx);
        });
        Self { dock, _quit: quit }
    }

    pub(crate) fn sidebar_visible(&self, cx: &App) -> bool {
        self.dock.read(cx).is_dock_open(DockPlacement::Left)
    }

    pub(super) fn toggle_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.dock.update(cx, |dock, cx| {
            dock.toggle_dock(DockPlacement::Left, window, cx);
        });
    }

    fn toggle_sidebar_action(
        &mut self,
        _: &ToggleSidebar,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_sidebar(window, cx);
    }

    fn content_focus_handle(&self, cx: &App) -> Option<FocusHandle> {
        let dock = self.dock.read(cx);
        let panel = dock
            .layout(DockPlacement::Center)
            .and_then(|tree| tree.panels().next())
            .and_then(|id| dock.panel(id))?;
        Some(panel.focus_handle(cx))
    }

    pub(super) fn focus_content(
        &mut self,
        _: &FocusContent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(focus) = self.content_focus_handle(cx) {
            focus.focus(window, cx);
        }
    }

    pub(super) fn new_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(focus) = self.content_focus_handle(cx) {
            focus.focus(window, cx);
            focus.dispatch_action(&NewSession, window, cx);
        }
    }

    pub(super) fn new_session_action(
        &mut self,
        _: &NewSession,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.new_session(window, cx);
    }
}

impl Render for Screen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .key_context("WingsApp")
            .size_full()
            .flex()
            .flex_col()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .on_action(cx.listener(Self::toggle_sidebar_action))
            .on_action(cx.listener(Self::focus_content))
            .on_action(cx.listener(Self::new_session_action))
            .child(self.render_titlebar(window, cx))
            .child(div().flex_1().min_h_0().child(self.dock.clone()))
    }
}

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
