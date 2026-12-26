use crate::chat::Chat;
use crate::keys::{APP_CONTEXT, FocusChat, NewWorkspace, ToggleSidebar};
use crate::sidebar::Sidebar;
use crate::{dock, titlebar};
use gpui_kit::{
    component::{
        ActiveTheme,
        dock::{DockArea, DockPlacement},
    },
    *,
};

pub(crate) struct Screen {
    dock: Entity<DockArea>,
    sidebar: Entity<Sidebar>,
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
        let (dock, sidebar) = dock::new(chat.clone(), window, cx);

        Self {
            dock,
            sidebar,
            chat,
            _quit: quit,
        }
    }

    fn is_sidebar_visible(&self, cx: &App) -> bool {
        self.dock.read(cx).is_dock_open(DockPlacement::Left)
    }

    fn toggle_sidebar(&mut self, _: &ToggleSidebar, window: &mut Window, cx: &mut Context<Self>) {
        self.dock.update(cx, |dock, cx| {
            dock.toggle_dock(DockPlacement::Left, window, cx);
        });
    }

    fn focus_chat(&mut self, _: &FocusChat, window: &mut Window, cx: &mut Context<Self>) {
        self.chat.read(cx).focus_handle(cx).focus(window, cx);
    }

    fn new_workspace(&mut self, _: &NewWorkspace, window: &mut Window, cx: &mut Context<Self>) {
        self.sidebar
            .update(cx, |sidebar, cx| sidebar.open_create_dialog(window, cx));
    }
}

impl Render for Screen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .key_context(APP_CONTEXT)
            .size_full()
            .flex()
            .flex_col()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .on_action(cx.listener(Self::toggle_sidebar))
            .on_action(cx.listener(Self::focus_chat))
            .on_action(cx.listener(Self::new_workspace))
            .child(titlebar::render(self.is_sidebar_visible(cx)))
            .child(div().flex_1().min_h_0().child(self.dock.clone()))
    }
}
