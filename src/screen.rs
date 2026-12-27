use crate::chat::Chat;
use crate::chat::conversation::storage;
use crate::keys::{APP_CONTEXT, FocusChat, NewWorkspace, ToggleSidebar};
use crate::pane::Pane;
use crate::sidebar::Sidebar;
use crate::workspace::{Workspace, WorkspaceRecord};
use crate::{dock, titlebar};
use gpui_kit::{
    component::{
        ActiveTheme, WindowExt,
        button::Button,
        dialog::{DialogAction, DialogClose, DialogFooter},
        dock::{DockArea, DockLayout, DockPlacement, panel_handle},
        notification::Notification,
    },
    *,
};
use std::path::PathBuf;

pub(crate) struct Screen {
    dock: Entity<DockArea>,
    sidebar: Entity<Sidebar>,
    workspace: Entity<Workspace>,
    chat: Option<Entity<Chat>>,
    _quit: Subscription,
}

impl Screen {
    pub(crate) fn new(
        workspace: Entity<Workspace>,
        quit: Subscription,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let screen = cx.weak_entity();
        let (dock, sidebar) = dock::new(workspace.clone(), screen, window, cx);
        Self {
            dock,
            sidebar,
            workspace,
            chat: None,
            _quit: quit,
        }
    }

    pub(crate) fn can_switch_workspace(&self, cx: &App) -> bool {
        self.workspace.read(cx).can_switch_workspace()
            && self
                .chat
                .as_ref()
                .map_or(true, |chat| chat.read(cx).can_close())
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
        if let Some(chat) = &self.chat {
            chat.read(cx).focus_handle(cx).focus(window, cx);
        }
    }

    fn new_workspace(&mut self, _: &NewWorkspace, window: &mut Window, cx: &mut Context<Self>) {
        self.sidebar
            .update(cx, |sidebar, cx| sidebar.open_create_dialog(window, cx));
    }

    pub(crate) fn request_switch_workspace(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.workspace.read(cx).can_switch_workspace() {
            window.push_notification(
                Notification::warning("Cannot switch workspace while the agent is busy."),
                cx,
            );
            return;
        }
        if self.workspace.read(cx).path() == Some(path.as_path()) {
            return;
        }
        let Some(chat) = self.chat.clone() else {
            self.switch_workspace(path, window, cx);
            return;
        };
        if !chat.read(cx).can_close() {
            window.push_notification(
                Notification::warning(
                    "Cannot switch workspace while a conversation has an unsaved answer.",
                ),
                cx,
            );
            return;
        }
        if chat.read(cx).has_draft(cx) {
            self.confirm_switch(path, window, cx);
            return;
        }
        self.switch_workspace(path, window, cx);
    }

    fn confirm_switch(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let screen = cx.weak_entity();
        window.open_dialog(cx, move |dialog, _, _| {
            let screen = screen.clone();
            let path = path.clone();
            dialog
                .title("Switch workspace?")
                .child("Your current draft will be discarded.")
                .footer(
                    DialogFooter::new()
                        .child(DialogClose::new().trigger(|button| button.label("Cancel")))
                        .child(
                            DialogAction::new()
                                .child(Button::new("workspace-switch-confirm").label("Switch")),
                        ),
                )
                .on_ok(move |_, window, cx| {
                    let path = path.clone();
                    if let Some(screen) = screen.upgrade() {
                        screen.update(cx, |screen, cx| {
                            screen.switch_workspace(path, window, cx);
                        });
                    }
                    true
                })
        });
    }

    fn switch_workspace(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let record = match WorkspaceRecord::open(path) {
            Ok(record) => record,
            Err(error) => {
                window.push_notification(Notification::error(error.to_string()), cx);
                return;
            }
        };
        if let Some(chat) = &self.chat
            && !chat.update(cx, |chat, cx| chat.flush_pending(cx))
        {
            window.push_notification(
                Notification::warning("Cannot switch workspace until the conversation is saved."),
                cx,
            );
            return;
        }
        if !self
            .workspace
            .update(cx, |workspace, cx| workspace.open(record, cx))
        {
            window.push_notification(
                Notification::warning("Cannot switch workspace while the agent is busy."),
                cx,
            );
            return;
        }
        let Some(path) = self.workspace.read(cx).path().map(ToOwned::to_owned) else {
            return;
        };
        let Some(id) = self.workspace.read(cx).main_chat() else {
            return;
        };
        let conversation_path = storage::path(&path, id.clone());
        let workspace = self.workspace.clone();
        let chat = cx.new(|cx| Chat::new(id, workspace, conversation_path, window, cx));
        let pane = cx.new(|cx| Pane::new(chat.clone(), window, cx));
        let layout = DockLayout::tabs().panel_view(panel_handle(pane), cx);
        self.dock
            .update(cx, |dock, cx| dock.set_center(layout, window, cx));
        self.chat = Some(chat);
        cx.notify();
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
