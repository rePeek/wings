use crate::pane::{EmptyPane, Pane};
use crate::screen::Screen;
use crate::sidebar::Sidebar;
use crate::workspace::Workspace;
use gpui_kit::{
    component::dock::{DockArea, DockLayout, DockPlacement, DockSkin, PanelStyle, panel_handle},
    *,
};

pub(crate) fn new(
    workspace: Entity<Workspace>,
    screen: WeakEntity<Screen>,
    window: &mut Window,
    cx: &mut App,
) -> (Entity<DockArea>, Entity<Sidebar>) {
    let sidebar = cx.new(|cx| Sidebar::new(workspace, screen, cx));
    let empty = cx.new(EmptyPane::new);
    let pane = cx.new(|cx| Pane::new(empty, window, cx));
    let (dock, skin) = DockSkin::dock_area("wings", Some(1), window, cx);

    skin.set_panel_style(PanelStyle::Auto, cx);
    skin.set_toggle_button_visible(false, cx);
    skin.set_split_divider_line_visible(false, cx);

    let left = DockLayout::tabs().panel_view(panel_handle(sidebar.clone()), cx);
    let center = DockLayout::tabs().panel_view(panel_handle(pane), cx);

    dock.update(cx, |dock, cx| {
        dock.set_center(center, window, cx);
        dock.set_dock(DockPlacement::Left, left, window, cx);
        dock.set_dock_size(DockPlacement::Left, px(260.), window, cx);
        dock.set_dock_collapsible(DockPlacement::Left, true, window, cx);
        dock.set_locked(true, window, cx);
    });

    (dock, sidebar)
}
