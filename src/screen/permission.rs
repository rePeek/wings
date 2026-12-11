use gpui_kit::{
    component::{
        ActiveTheme,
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
        use gpui_kit::component::WindowExt;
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
