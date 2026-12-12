use crate::general::keys::{PickerDown, PickerOpen, PickerUp};
use agent_client_protocol::schema::v1::SessionInfo;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{
    component::{
        ActiveTheme,
        button::{Button, ButtonVariants},
        input::{Input, InputEvent, InputState},
    },
    *,
};

/// Reports which stored session to open, that a new one is wanted, or that the
/// next page should be fetched.
pub(crate) struct SessionPicker {
    sessions: Vec<SessionInfo>,
    next_cursor: Option<String>,
    error: Option<String>,
    search: Entity<InputState>,
    query: String,
    selected: usize,
    focus: FocusHandle,
    /// The dialog takes focus when it mounts, so claim it on the first frame.
    focus_pending: bool,
    _search: Subscription,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PickerEvent {
    Open(String),
    New,
    More,
}

impl EventEmitter<PickerEvent> for SessionPicker {}

impl SessionPicker {
    pub(crate) fn new(
        sessions: Vec<SessionInfo>,
        next_cursor: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search sessions…"));
        let search_subscription = cx.subscribe_in(
            &search,
            window,
            |this, search, event: &InputEvent, _window, cx| {
                if matches!(event, InputEvent::Change) {
                    this.query = search.read(cx).value().to_string();
                    this.selected = 0;
                    cx.notify();
                }
            },
        );
        let _ = window;
        let focus = cx.focus_handle();
        Self {
            sessions,
            next_cursor,
            error: None,
            search,
            query: String::new(),
            selected: 0,
            focus,
            focus_pending: true,
            _search: search_subscription,
        }
    }

    /// A later listing replaces what the dialog shows without reopening it.
    pub(crate) fn set_sessions(
        &mut self,
        sessions: Vec<SessionInfo>,
        next_cursor: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.sessions = sessions;
        self.next_cursor = next_cursor;
        self.error = None;
        self.selected = self.selected.min(self.matches().len().saturating_sub(1));
        cx.notify();
    }

    /// A failed listing is shown here; it does not affect the connection.
    pub(crate) fn set_error(&mut self, message: String, cx: &mut Context<Self>) {
        self.error = Some(message);
        cx.notify();
    }

    /// Filters the pages already fetched. ACP has no query parameter, so the
    /// agent is asked for pages, not for matches.
    fn matches(&self) -> Vec<&SessionInfo> {
        let query = self.query.trim().to_lowercase();
        self.sessions
            .iter()
            .filter(|session| {
                query.is_empty()
                    || label(session).to_lowercase().contains(&query)
                    || session.session_id.to_string().contains(&query)
            })
            .collect()
    }

    fn move_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        let count = self.matches().len();
        if count == 0 {
            return;
        }
        let next = self.selected as isize + delta;
        self.selected = next.clamp(0, count as isize - 1) as usize;
        cx.notify();
    }

    fn open_selected(&mut self, cx: &mut Context<Self>) {
        let matches = self.matches();
        if let Some(session) = matches.get(self.selected) {
            let id = session.session_id.to_string();
            cx.emit(PickerEvent::Open(id));
        }
    }

    fn open_at(&mut self, id: String, cx: &mut Context<Self>) {
        cx.emit(PickerEvent::Open(id));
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
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if std::mem::take(&mut self.focus_pending) {
            self.focus.focus(window, cx);
        }
        let matches: Vec<_> = self
            .matches()
            .into_iter()
            .map(|session| (session.session_id.to_string(), label(session)))
            .collect();
        let selected = self.selected;
        let mut rows = div().flex().flex_col().gap_1();
        for (index, (id, label)) in matches.iter().enumerate() {
            let id = id.clone();
            let marker = if index == selected { "▸ " } else { "   " };
            rows = rows.child(
                Button::new(SharedString::from(format!("session-{id}")))
                    .ghost()
                    .w_full()
                    .label(format!("{marker}{label}"))
                    .on_click(cx.listener(move |this, _, _, cx| this.open_at(id.clone(), cx))),
            );
        }

        let empty = matches.is_empty();
        let more = self.next_cursor.is_some() && self.query.trim().is_empty();
        div()
            .flex()
            .flex_col()
            .gap_3()
            .track_focus(&self.focus)
            .key_context("SessionPicker")
            .on_action(cx.listener(|this, _: &PickerDown, _, cx| this.move_selection(1, cx)))
            .on_action(cx.listener(|this, _: &PickerUp, _, cx| this.move_selection(-1, cx)))
            .on_action(cx.listener(|this, _: &PickerOpen, _, cx| this.open_selected(cx)))
            .child(Input::new(&self.search).id("sessions-search"))
            .when_some(self.error.clone(), |this, error| {
                this.child(div().text_sm().text_color(cx.theme().danger).child(error))
            })
            .when(empty && self.error.is_none(), |this| {
                this.child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(if self.query.trim().is_empty() {
                            "No stored sessions yet."
                        } else {
                            "No session matches that."
                        }),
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
        })
    }
}
