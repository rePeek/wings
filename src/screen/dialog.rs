use crate::client::PendingPermission;
use gpui_kit::{
    component::{
        ActiveTheme, WindowExt,
        button::{Button, ButtonVariants},
    },
    *,
};

/// Answers the agent's permission request once; the app advances its queue afterwards.
pub(crate) struct PermissionDialog {
    permission: Option<PendingPermission>,
    description: SharedString,
    options: Vec<(String, String)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PermissionEvent {
    Resolved,
}

impl EventEmitter<PermissionEvent> for PermissionDialog {}

impl PermissionDialog {
    pub(crate) fn new(permission: PendingPermission) -> Self {
        Self {
            description: permission.title().into(),
            options: permission.choices(),
            permission: Some(permission),
        }
    }

    /// Answers with an offered option ID, or cancels when `None` is passed.
    pub(crate) fn resolve(&mut self, id: Option<&str>, cx: &mut Context<Self>) {
        if let Some(permission) = self.permission.take() {
            permission.select(id);
            cx.emit(PermissionEvent::Resolved);
            cx.notify();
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
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.resolve(Some(&id), cx);
                                window.close_dialog(cx);
                            }))
                    })),
            )
            .child(
                Button::new("permission-cancel")
                    .ghost()
                    .label("Cancel")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.resolve(None, cx);
                        window.close_dialog(cx);
                    })),
            )
    }
}
