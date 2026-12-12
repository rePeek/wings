use agent_client_protocol::schema::v1::SessionInfo;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{
    component::{
        ActiveTheme,
        button::{Button, ButtonVariants},
    },
    *,
};

/// Reports which stored session to open, that a new one is wanted, or that the
/// next page should be fetched.
pub(crate) struct SessionPicker {
    sessions: Vec<SessionInfo>,
    next_cursor: Option<String>,
    error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PickerEvent {
    Open(String),
    New,
    More,
}

impl EventEmitter<PickerEvent> for SessionPicker {}

impl SessionPicker {
    pub(crate) fn new(sessions: Vec<SessionInfo>, next_cursor: Option<String>) -> Self {
        Self {
            sessions,
            next_cursor,
            error: None,
        }
    }

    /// A later listing replaces what the dialog shows without reopening it; a
    /// page from `More` is appended instead.
    pub(crate) fn set_sessions(
        &mut self,
        sessions: Vec<SessionInfo>,
        next_cursor: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.sessions = sessions;
        self.next_cursor = next_cursor;
        self.error = None;
        cx.notify();
    }

    /// A failed listing is shown here; it does not affect the connection.
    pub(crate) fn set_error(&mut self, message: String, cx: &mut Context<Self>) {
        self.error = Some(message);
        cx.notify();
    }
}

fn label(session: &SessionInfo) -> String {
    let id = session.session_id.to_string();
    let title = session
        .title
        .clone()
        .filter(|title| !title.trim().is_empty())
        .unwrap_or_else(|| id.clone());
    match &session.updated_at {
        Some(updated) if !updated.is_empty() => format!("{title}  ·  {updated}"),
        _ => title,
    }
}

impl Render for SessionPicker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut rows = div().flex().flex_col().gap_1();
        for session in &self.sessions {
            let id = session.session_id.to_string();
            rows = rows.child(
                Button::new(SharedString::from(format!("session-{id}")))
                    .ghost()
                    .w_full()
                    .label(label(session))
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(PickerEvent::Open(id.clone()));
                    })),
            );
        }

        let empty = self.sessions.is_empty();
        let more = self.next_cursor.is_some();
        div()
            .flex()
            .flex_col()
            .gap_3()
            .when_some(self.error.clone(), |this, error| {
                this.child(div().text_sm().text_color(cx.theme().danger).child(error))
            })
            .when(empty && self.error.is_none(), |this| {
                this.child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child("No stored sessions yet."),
                )
            })
            .child(rows)
            .when(more, |this| {
                this.child(
                    Button::new("sessions-more")
                        .ghost()
                        .label("More…")
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(PickerEvent::More))),
                )
            })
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
