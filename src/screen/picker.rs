use agent_client_protocol::schema::v1::SessionInfo;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{
    component::{
        ActiveTheme,
        button::{Button, ButtonVariants},
    },
    *,
};

/// Reports which stored session to open, or that a new one is wanted.
pub(crate) struct SessionPicker {
    sessions: Vec<SessionInfo>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PickerEvent {
    Open(String),
    New,
}

impl EventEmitter<PickerEvent> for SessionPicker {}

impl SessionPicker {
    pub(crate) fn new(sessions: Vec<SessionInfo>) -> Self {
        Self { sessions }
    }

    /// A later listing replaces what the dialog shows without reopening it.
    pub(crate) fn set_sessions(&mut self, sessions: Vec<SessionInfo>, cx: &mut Context<Self>) {
        self.sessions = sessions;
        cx.notify();
    }
}

impl Render for SessionPicker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut rows = div().flex().flex_col().gap_1();
        for session in self.sessions.iter().take(20) {
            let id = session.session_id.to_string();
            let title = session
                .title
                .clone()
                .filter(|title| !title.trim().is_empty())
                .unwrap_or_else(|| id.clone());
            let updated = session.updated_at.clone().unwrap_or_default();
            rows = rows.child(
                Button::new(SharedString::from(format!("session-{id}")))
                    .ghost()
                    .w_full()
                    .label(if updated.is_empty() {
                        title
                    } else {
                        format!("{title}  ·  {updated}")
                    })
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(PickerEvent::Open(id.clone()));
                    })),
            );
        }
        let empty = self.sessions.is_empty();
        div()
            .flex()
            .flex_col()
            .gap_3()
            .when(empty, |this| {
                this.child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child("No stored sessions yet."),
                )
            })
            .child(rows)
            .child(
                Button::new("session-new")
                    .ghost()
                    .label("New session")
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(PickerEvent::New))),
            )
    }
}

impl SessionPicker {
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
                .title("Sessions")
                .content(move |content, _, _| content.child(body.clone()))
                .on_cancel(move |_, window, cx| {
                    on_cancel(window, cx);
                    false
                })
        });
    }
}
