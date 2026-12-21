use super::Chat;
use crate::permission::{PermissionId, PermissionView};
use agent_client_protocol::v1::schema::PermissionOptionId;
use gpui_kit::{
    component::{
        ActiveTheme, WindowExt,
        button::{Button, ButtonVariants},
    },
    *,
};

/// Reports what the user chose; the app answers the agent's request.
pub(crate) struct PermissionDialog {
    description: SharedString,
    options: Vec<(String, String)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PermissionEvent {
    Select(String),
    Cancel,
}

impl EventEmitter<PermissionEvent> for PermissionDialog {}

impl PermissionDialog {
    pub(crate) fn new(description: SharedString, options: Vec<(String, String)>) -> Self {
        Self {
            description,
            options,
        }
    }
}

impl Render for PermissionDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let options = self.options.clone();
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(self.description.clone()),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .children(options.into_iter().map(|(id, name)| {
                        Button::new(SharedString::from(format!("permission-{id}")))
                            .label(name)
                            .w_full()
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.emit(PermissionEvent::Select(id.clone()));
                            }))
                    })),
            )
            .child(
                Button::new("permission-cancel")
                    .ghost()
                    .label("Cancel")
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(PermissionEvent::Cancel))),
            )
    }
}

impl PermissionDialog {
    pub(crate) fn open(
        body: Entity<Self>,
        window: &mut Window,
        cx: &mut App,
        on_cancel: impl Fn(&mut Window, &mut App) + Clone + 'static,
    ) {
        window.open_dialog(cx, move |dialog, _, _| {
            let body = body.clone();
            let on_cancel = on_cancel.clone();
            dialog
                .title("Agent permission")
                .content(move |content, _, _| content.child(body.clone()))
                .on_cancel(move |_, window, cx| {
                    on_cancel(window, cx);
                    // The owner closes this dialog before opening the next request.
                    false
                })
        });
    }
}

pub(super) struct ActivePermission {
    id: PermissionId,
    _dialog: Entity<PermissionDialog>,
    resolving: bool,
    _subscription: Subscription,
}

impl Chat {
    /// Schedules the dialog to follow the queue after the chat state settles.
    pub(super) fn sync_permission_later(&self, cx: &mut Context<Self>) {
        let window = self.window;
        let chat = cx.weak_entity();
        cx.spawn(async move |_, cx| {
            let _ = window.update(cx, |_, window, cx| {
                chat.update(cx, |chat, cx| chat.sync_permission(window, cx))
                    .ok();
            });
        })
        .detach();
    }

    /// Keeps the permission dialog showing the request that is actually active:
    /// a promoted request replaces the old dialog instead of reusing it.
    pub(crate) fn sync_permission(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let permission = self.permission_queue.view();
        if permission.as_ref().map(|request| request.id)
            == self.active_permission.as_ref().map(|active| active.id)
        {
            return;
        }
        self.close_permission(window, cx);
        if let Some(permission) = permission {
            self.show_permission(permission, window, cx);
        }
    }

    fn show_permission(
        &mut self,
        permission: PermissionView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let request_id = permission.id;
        let description = permission
            .request
            .tool_call
            .fields
            .title
            .clone()
            .or_else(|| {
                permission
                    .request
                    .tool_call
                    .fields
                    .kind
                    .map(|kind| format!("{kind:?}"))
            })
            .unwrap_or_else(|| "The agent needs permission".to_owned());
        let options = permission
            .request
            .options
            .iter()
            .map(|option| (option.option_id.to_string(), option.name.clone()))
            .collect();
        let dialog = cx.new(|_| PermissionDialog::new(description.into(), options));
        let subscription = cx.subscribe_in(&dialog, window, move |chat, _, event, _, cx| {
            let selection = match event {
                PermissionEvent::Select(id) => Some(PermissionOptionId::new(id.clone())),
                PermissionEvent::Cancel => None,
            };
            chat.on_permission_selected(request_id, selection, cx);
        });
        let weak = cx.weak_entity();
        PermissionDialog::open(dialog.clone(), window, cx, move |_, cx| {
            if let Some(chat) = weak.upgrade() {
                chat.update(cx, |chat, cx| {
                    chat.on_permission_selected(request_id, None, cx);
                });
            }
        });
        self.active_permission = Some(ActivePermission {
            id: request_id,
            _dialog: dialog,
            resolving: false,
            _subscription: subscription,
        });
    }

    pub(super) fn close_permission(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_permission.take().is_some() {
            window.close_dialog(cx);
        }
    }

    /// Answers the request the dialog was opened for. A dialog that outlived its
    /// request names an id that is no longer the one on screen, and does nothing.
    fn on_permission_selected(
        &mut self,
        request: PermissionId,
        selection: Option<PermissionOptionId>,
        cx: &mut Context<Self>,
    ) {
        if self
            .active_permission
            .as_ref()
            .is_none_or(|active| active.id != request || active.resolving)
        {
            return;
        }
        if let Some(active) = self.active_permission.as_mut() {
            active.resolving = true;
        }
        let resolved = self.resolve_permission(request, selection, cx);
        if !resolved && let Some(active) = self.active_permission.as_mut() {
            active.resolving = false;
        }
    }

    pub(super) fn cancel_permissions(&mut self, cx: &mut Context<Self>) {
        self.permission_queue.cancel();
        self.sync_permission_later(cx);
    }

    pub(crate) fn dismiss(&mut self, cx: &mut Context<Self>) {
        if let Some(request) = self.active_permission.as_ref().map(|active| active.id) {
            self.on_permission_selected(request, None, cx);
            return;
        }
        self.cancel(cx);
    }

    #[cfg(test)]
    pub(crate) fn has_permission_dialog(&self) -> bool {
        self.active_permission.is_some()
    }
}
