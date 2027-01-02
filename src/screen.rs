use crate::chat::conversation::storage;
use crate::chat::{Chat, ChatEvent, ChatId};
use crate::dock;
use crate::keys::{APP_CONTEXT, FocusChat, GoBack, NewWorkspace, ToggleSidebar};
use crate::pane::{Pane, PaneEvent, PaneOptions};
use crate::sidebar::{Sidebar, SidebarEvent};
use crate::workspace::{Workspace, WorkspaceRecord};
use gpui_kit::{
    component::{
        ActiveTheme, WindowExt,
        button::Button,
        dialog::{DialogAction, DialogClose, DialogFooter},
        dock::{DockArea, DockLayout, DockPlacement, NodeId, PanelId, panel_handle},
        notification::Notification,
    },
    *,
};
use std::collections::HashMap;
use std::path::PathBuf;

struct OpenChat {
    chat: Entity<Chat>,
    pane: Entity<Pane<Chat>>,
    _focus_in: Subscription,
    _events: Subscription,
    _pane_events: Subscription,
}

pub(crate) struct Screen {
    dock: Entity<DockArea>,
    sidebar: Entity<Sidebar>,
    workspace: Entity<Workspace>,
    chats: HashMap<ChatId, OpenChat>,
    center_chats: Vec<ChatId>,
    history: Vec<Vec<ChatId>>,
    focused_chat: Option<ChatId>,
    _sidebar_events: Subscription,
    _quit: Subscription,
}

impl Screen {
    pub(crate) fn new(
        workspace: Entity<Workspace>,
        quit: Subscription,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (dock, sidebar) = dock::new(workspace.clone(), window, cx);
        let sidebar_events = cx.subscribe_in(
            &sidebar,
            window,
            |screen: &mut Screen, _, event: &SidebarEvent, window, cx| match event {
                SidebarEvent::OpenWorkspace(path) => {
                    screen.request_switch_workspace(path.clone(), window, cx);
                }
                SidebarEvent::CreateWorkspace(name) => {
                    screen.create_workspace(name.clone(), window, cx);
                }
            },
        );
        Self {
            dock,
            sidebar,
            workspace,
            chats: HashMap::new(),
            center_chats: Vec::new(),
            history: Vec::new(),
            focused_chat: None,
            _sidebar_events: sidebar_events,
            _quit: quit,
        }
    }

    pub(crate) fn can_switch_workspace(&self, cx: &App) -> bool {
        self.workspace.read(cx).can_switch_workspace()
            && self
                .chats
                .values()
                .all(|open| open.chat.read(cx).can_close())
    }

    fn is_sidebar_visible(&self, cx: &App) -> bool {
        self.dock.read(cx).is_dock_open(DockPlacement::Left)
    }

    fn toggle_sidebar(&mut self, _: &ToggleSidebar, window: &mut Window, cx: &mut Context<Self>) {
        self.dock.update(cx, |dock, cx| {
            dock.toggle_dock(DockPlacement::Left, window, cx);
        });
        self.sync_chat_chrome(cx);
    }

    fn sync_chat_chrome(&mut self, cx: &mut Context<Self>) {
        let sidebar_visible = self.is_sidebar_visible(cx);
        let can_go_back = !self.history.is_empty();
        for open in self.chats.values() {
            open.chat.update(cx, |chat, cx| {
                chat.set_chrome(sidebar_visible, can_go_back, cx);
            });
        }
    }

    fn focus_chat(&mut self, _: &FocusChat, window: &mut Window, cx: &mut Context<Self>) {
        let chat = self
            .focused_chat
            .and_then(|id| self.chats.get(&id))
            .filter(|open| self.pane_is_mounted(&open.pane, cx))
            .or_else(|| {
                self.chats
                    .values()
                    .find(|open| self.pane_is_mounted(&open.pane, cx))
            })
            .map(|open| open.chat.clone());
        if let Some(chat) = chat {
            chat.read(cx).focus_handle(cx).focus(window, cx);
        }
    }

    fn pane_node(&self, pane: &Entity<Pane<Chat>>, cx: &App) -> Option<NodeId> {
        let panel = PanelId::from(pane.entity_id());
        self.dock
            .read(cx)
            .layout(DockPlacement::Center)?
            .find_panel_node(panel)
    }

    fn pane_is_mounted(&self, pane: &Entity<Pane<Chat>>, cx: &App) -> bool {
        self.pane_node(pane, cx).is_some()
    }

    pub(crate) fn open_chat_pane(
        &mut self,
        id: ChatId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(chat) = self.ensure_chat(id, window, cx) else {
            return;
        };
        self.center_chats = vec![id];
        self.history.clear();
        self.mount_center(window, cx);
        self.focused_chat = Some(id);
        chat.read(cx).focus_handle(cx).focus(window, cx);
        self.sync_chat_chrome(cx);
        cx.notify();
    }

    fn open_branch(
        &mut self,
        from: ChatId,
        branch: ChatId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let next = vec![from, branch];
        for id in self.center_chats.clone() {
            if next.contains(&id) {
                continue;
            }
            let closable = self
                .chats
                .get(&id)
                .is_none_or(|open| open.chat.read(cx).can_close());
            if !closable {
                window.push_notification(
                    Notification::warning("Cannot switch branch while a response is running."),
                    cx,
                );
                return;
            }
        }
        if self.ensure_chat(from, window, cx).is_none()
            || self.ensure_chat(branch, window, cx).is_none()
        {
            return;
        }
        if self.center_chats != next && !self.center_chats.is_empty() {
            self.history.push(self.center_chats.clone());
        }
        self.center_chats = next;
        self.mount_center(window, cx);
        self.focused_chat = Some(branch);
        if let Some(open) = self.chats.get(&branch) {
            open.chat.read(cx).focus_handle(cx).focus(window, cx);
        }
        self.sync_chat_chrome(cx);
        cx.notify();
    }

    fn go_back(&mut self, _: &GoBack, window: &mut Window, cx: &mut Context<Self>) {
        let Some(previous) = self.history.last().cloned() else {
            return;
        };
        for id in self.center_chats.clone() {
            if previous.contains(&id) {
                continue;
            }
            let closable = self
                .chats
                .get(&id)
                .is_none_or(|open| open.chat.read(cx).can_close());
            if !closable {
                window.push_notification(
                    Notification::warning("Cannot switch branch while a response is running."),
                    cx,
                );
                return;
            }
        }
        for id in &previous {
            if self.ensure_chat(*id, window, cx).is_none() {
                return;
            }
        }
        self.history.pop();
        self.center_chats = previous;
        self.mount_center(window, cx);
        self.focused_chat = self.center_chats.last().copied();
        if let Some(id) = self.focused_chat
            && let Some(open) = self.chats.get(&id)
        {
            open.chat.read(cx).focus_handle(cx).focus(window, cx);
        }
        self.sync_chat_chrome(cx);
        cx.notify();
    }

    fn ensure_chat(
        &mut self,
        id: ChatId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<Chat>> {
        if let Some(open) = self.chats.get(&id) {
            return Some(open.chat.clone());
        }

        let path = self.workspace.read(cx).path().map(ToOwned::to_owned)?;
        let conversation_path = storage::path(&path, id);
        let workspace = self.workspace.clone();
        let chat = cx.new(|cx| Chat::new(id, workspace, conversation_path, window, cx));
        let pane = cx.new(|cx| {
            Pane::with_options(
                chat.clone(),
                PaneOptions::new()
                    .title_bar(false)
                    .border(false)
                    .zoomable(false),
                window,
                cx,
            )
        });
        let focus = pane.read(cx).focus_handle(cx);
        let focus_in = cx.on_focus_in(&focus, window, move |screen: &mut Screen, _, cx| {
            screen.focused_chat = Some(id);
            cx.notify();
        });
        let events =
            cx.subscribe_in(
                &chat,
                window,
                |screen, _, event: &ChatEvent, window, cx| match event {
                    ChatEvent::OpenBranch { chat, branch } => {
                        screen.open_branch(*chat, *branch, window, cx);
                    }
                },
            );
        let pane_events = cx.subscribe_in(
            &pane,
            window,
            |screen: &mut Screen,
             pane: &Entity<Pane<Chat>>,
             _: &PaneEvent,
             _: &mut Window,
             cx: &mut Context<Screen>| {
                let Some(id) = screen.chats.iter().find_map(|(id, open)| {
                    (open.pane.entity_id() == pane.entity_id()).then_some(*id)
                }) else {
                    return;
                };
                if screen.focused_chat == Some(id) {
                    screen.focused_chat = None;
                }
                screen.chats.remove(&id);
                screen.center_chats.retain(|chat| *chat != id);
                cx.notify();
            },
        );
        self.chats.insert(
            id,
            OpenChat {
                chat: chat.clone(),
                pane,
                _focus_in: focus_in,
                _events: events,
                _pane_events: pane_events,
            },
        );
        Some(chat)
    }

    fn mount_center(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let panes: Vec<_> = self
            .center_chats
            .iter()
            .filter_map(|id| self.chats.get(id).map(|open| open.pane.clone()))
            .collect();
        let layout = match panes.as_slice() {
            [] => return,
            [pane] => DockLayout::tabs().panel_view(panel_handle(pane.clone()), cx),
            [left, right, ..] => DockLayout::h_split()
                .child(
                    DockLayout::tabs().panel_view(panel_handle(left.clone()), cx),
                    None,
                )
                .child(
                    DockLayout::tabs().panel_view(panel_handle(right.clone()), cx),
                    None,
                ),
        };
        self.dock
            .update(cx, |dock, cx| dock.set_center(layout, window, cx));
    }

    fn new_workspace(&mut self, _: &NewWorkspace, window: &mut Window, cx: &mut Context<Self>) {
        self.sidebar
            .update(cx, |sidebar, cx| sidebar.open_create_dialog(window, cx));
    }

    fn create_workspace(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_switch_workspace(cx) {
            window.push_notification(
                Notification::warning("Cannot switch workspace while the agent is busy."),
                cx,
            );
            return;
        }
        match WorkspaceRecord::create(&name) {
            Ok(workspace) => {
                let path = workspace.path().to_path_buf();
                self.sidebar
                    .update(cx, |sidebar, cx| sidebar.refresh_workspaces(cx));
                let screen = cx.weak_entity();
                window.defer(cx, move |window, cx| {
                    if let Some(screen) = screen.upgrade() {
                        screen.update(cx, |screen, cx| {
                            screen.request_switch_workspace(path, window, cx);
                        });
                    }
                });
            }
            Err(error) => {
                window.push_notification(Notification::error(error.to_string()), cx);
            }
        }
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
        if self.chats.is_empty() {
            self.switch_workspace(path, window, cx);
            return;
        }
        if !self
            .chats
            .values()
            .all(|open| open.chat.read(cx).can_close())
        {
            window.push_notification(
                Notification::warning(
                    "Cannot switch workspace while a conversation has an unsaved answer.",
                ),
                cx,
            );
            return;
        }
        if self
            .chats
            .values()
            .any(|open| open.chat.read(cx).has_draft(cx))
        {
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
        let chats: Vec<_> = self.chats.values().map(|open| open.chat.clone()).collect();
        for chat in &chats {
            if !chat.update(cx, |chat, cx| chat.flush_pending(cx)) {
                window.push_notification(
                    Notification::warning(
                        "Cannot switch workspace until the conversation is saved.",
                    ),
                    cx,
                );
                return;
            }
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
        self.chats.clear();
        self.center_chats.clear();
        self.history.clear();
        self.focused_chat = None;
        let Some(id) = self.workspace.read(cx).main_chat() else {
            return;
        };
        self.open_chat_pane(id, window, cx);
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
            .on_action(cx.listener(Self::go_back))
            .on_action(cx.listener(Self::new_workspace))
            .child(self.dock.clone())
    }
}
