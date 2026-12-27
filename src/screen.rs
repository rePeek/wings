use crate::chat::{Chat, ChatEvent, ChatId};
use crate::chat::conversation::storage;
use crate::keys::{APP_CONTEXT, FocusChat, NewWorkspace, ToggleSidebar};
use crate::pane::{Pane, PaneEvent};
use crate::sidebar::{Sidebar, SidebarEvent};
use crate::workspace::{Workspace, WorkspaceRecord};
use crate::{dock, titlebar};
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
use gpui_kit::base::Placement;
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
            focused_chat: None,
            _sidebar_events: sidebar_events,
            _quit: quit,
        }
    }

    pub(crate) fn can_switch_workspace(&self, cx: &App) -> bool {
        self.workspace.read(cx).can_switch_workspace()
            && self.chats.values().all(|open| open.chat.read(cx).can_close())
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
        let chat = self
            .focused_chat
            .and_then(|id| self.chats.get(&id))
            .filter(|open| self.pane_is_mounted(&open.pane, cx))
            .or_else(|| self.chats.values().find(|open| self.pane_is_mounted(&open.pane, cx)))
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
        beside: Option<ChatId>,
        placement: Placement,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(open) = self.chats.get(&id) {
            let chat = open.chat.clone();
            let pane = open.pane.clone();
            if self.pane_is_mounted(&pane, cx) {
                let panel = PanelId::from(pane.entity_id());
                self.dock.update(cx, |dock, cx| {
                    dock.select_panel(panel, window, cx);
                });
            } else {
                self.mount_chat_pane(pane, beside, placement, window, cx);
            }
            self.focused_chat = Some(id);
            chat.read(cx).focus_handle(cx).focus(window, cx);
            cx.notify();
            return;
        }

        let Some(path) = self.workspace.read(cx).path().map(ToOwned::to_owned) else {
            return;
        };
        let conversation_path = storage::path(&path, id);
        let workspace = self.workspace.clone();
        let chat = cx.new(|cx| Chat::new(id, workspace, conversation_path, window, cx));
        let pane = cx.new(|cx| Pane::new(chat.clone(), window, cx));
        let focus = pane.read(cx).focus_handle(cx);
        let focus_in = cx.on_focus_in(&focus, window, move |screen: &mut Screen, _, cx| {
            screen.focused_chat = Some(id);
            cx.notify();
        });
        let events = cx.subscribe_in(
            &chat,
            window,
            |screen, _, event: &ChatEvent, window, cx| match event {
                ChatEvent::OpenBranch { chat, branch } => screen.open_chat_pane(
                    *branch,
                    Some(*chat),
                    Placement::Right,
                    window,
                    cx,
                ),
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
                let Some(id) = screen
                    .chats
                    .iter()
                    .find_map(|(id, open)| {
                        (open.pane.entity_id() == pane.entity_id()).then_some(*id)
                    })
                else {
                    return;
                };
                if screen.focused_chat == Some(id) {
                    screen.focused_chat = None;
                }
                screen.chats.remove(&id);
                cx.notify();
            },
        );
        self.chats.insert(
            id,
            OpenChat {
                chat: chat.clone(),
                pane: pane.clone(),
                _focus_in: focus_in,
                _events: events,
                _pane_events: pane_events,
            },
        );
        self.mount_chat_pane(pane, beside, placement, window, cx);
        self.focused_chat = Some(id);
        chat.read(cx).focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    fn mount_chat_pane(
        &mut self,
        pane: Entity<Pane<Chat>>,
        beside: Option<ChatId>,
        placement: Placement,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = beside
            .and_then(|id| self.chats.get(&id))
            .and_then(|open| self.pane_node(&open.pane, cx))
            .or_else(|| {
                self.chats
                    .values()
                    .find_map(|open| self.pane_node(&open.pane, cx))
            });

        let Some(target) = target else {
            let layout = DockLayout::tabs().panel_view(panel_handle(pane), cx);
            self.dock
                .update(cx, |dock, cx| dock.set_center(layout, window, cx));
            return;
        };

        let panel = PanelId::from(pane.entity_id());
        let handle = panel_handle(pane);
        self.dock.update(cx, |dock, cx| {
            dock.add_panel_view(handle, DockPlacement::Center, None, window, cx);
            dock.split_at(target, panel, placement, window, cx);
        });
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
        if !self.chats.values().all(|open| open.chat.read(cx).can_close()) {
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
        self.focused_chat = None;
        let Some(id) = self.workspace.read(cx).main_chat() else {
            return;
        };
        self.open_chat_pane(id, None, Placement::Right, window, cx);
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
