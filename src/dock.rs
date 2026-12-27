use crate::pane::{Pane, PaneContent, PaneOptions};
use crate::screen::Screen;
use crate::sidebar::Sidebar;
use crate::workspace::Workspace;
use gpui_kit::{
    component::{
        ActiveTheme,
        dock::{DockArea, DockLayout, DockPlacement, DockSkin, PanelStyle, panel_handle},
    },
    *,
};

struct EmptyContent {
    focus: FocusHandle,
}

impl EmptyContent {
    fn new(cx: &mut Context<Self>) -> Self {
        Self {
            focus: cx.focus_handle(),
        }
    }
}

impl Focusable for EmptyContent {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl PaneContent for EmptyContent {
    const NAME: &'static str = "empty";

    fn title(&self, _: &App) -> SharedString {
        "Wings".into()
    }

    fn can_close(&self, _: &App) -> bool {
        false
    }
}

impl Render for EmptyContent {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .text_color(cx.theme().muted_foreground)
            .child("Select or create a workspace to start.")
    }
}

pub(crate) fn new(
    workspace: Entity<Workspace>,
    screen: WeakEntity<Screen>,
    window: &mut Window,
    cx: &mut App,
) -> (Entity<DockArea>, Entity<Sidebar>) {
    let sidebar = cx.new(|cx| Sidebar::new(workspace, screen, cx));
    let sidebar_pane = cx.new(|cx| {
        Pane::with_options(
            sidebar.clone(),
            PaneOptions::new()
                .title_bar(false)
                .zoomable(false)
                .border(false),
            window,
            cx,
        )
    });
    let empty = cx.new(EmptyContent::new);
    let empty_pane = cx.new(|cx| {
        Pane::with_options(
            empty,
            PaneOptions::new()
                .title_bar(false)
                .zoomable(false)
                .border(false),
            window,
            cx,
        )
    });
    let (dock, skin) = DockSkin::dock_area("wings", Some(1), window, cx);

    skin.set_panel_style(PanelStyle::Auto, cx);
    skin.set_toggle_button_visible(false, cx);
    skin.set_split_divider_line_visible(false, cx);
    skin.set_close_button_visible(true, cx);

    let left = DockLayout::tabs().panel_view(panel_handle(sidebar_pane), cx);
    let center = DockLayout::tabs().panel_view(panel_handle(empty_pane), cx);

    dock.update(cx, |dock, cx| {
        dock.set_center(center, window, cx);
        dock.set_dock(DockPlacement::Left, left, window, cx);
        dock.set_dock_size(DockPlacement::Left, px(260.), window, cx);
        dock.set_dock_collapsible(DockPlacement::Left, true, window, cx);
    });

    (dock, sidebar)
}
