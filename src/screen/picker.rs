use crate::agent::schema::SessionInfo;
use crate::keys::{PickerDown, PickerOpen, PickerUp};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{
    component::{
        ActiveTheme, Disableable,
        button::{Button, ButtonVariants},
        input::{Input, InputEvent, InputState},
    },
    *,
};

/// Reports which stored session to open, or that a new one is wanted.
pub(crate) struct SessionPicker {
    sessions: Vec<SessionInfo>,
    next_cursor: Option<String>,
    loading: bool,
    loading_more: bool,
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
    LoadMore,
}

impl EventEmitter<PickerEvent> for SessionPicker {}

impl SessionPicker {
    pub(crate) fn new(
        sessions: Vec<SessionInfo>,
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
            next_cursor: None,
            loading: false,
            loading_more: false,
            error: None,
            search,
            query: String::new(),
            selected: 0,
            focus,
            focus_pending: true,
            _search: search_subscription,
        }
    }

    /// What the catalog shows. The owner accumulates pages, so this only
    /// replaces the list and remembers whether another page exists.
    pub(crate) fn show(
        &mut self,
        sessions: Vec<SessionInfo>,
        next_cursor: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.sessions = sessions;
        self.next_cursor = next_cursor;
        self.loading = false;
        self.loading_more = false;
        self.error = None;
        self.selected = self.selected.min(self.matches().len().saturating_sub(1));
        cx.notify();
    }

    pub(crate) fn set_loading_more(&mut self, loading: bool, cx: &mut Context<Self>) {
        self.loading_more = loading;
        cx.notify();
    }

    /// True while the first page is on its way and nothing is shown yet.
    pub(crate) fn set_loading(&mut self, loading: bool, cx: &mut Context<Self>) {
        self.loading = loading;
        cx.notify();
    }

    /// A failed page is shown here and leaves the cursor in place, so the same
    /// page can be asked for again.
    pub(crate) fn set_error(&mut self, message: String, cx: &mut Context<Self>) {
        self.loading = false;
        self.loading_more = false;
        self.error = Some(message);
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    #[cfg(test)]
    pub(crate) fn is_loading_more(&self) -> bool {
        self.loading_more
    }

    /// Filters what the agent listed. ACP has no query parameter, so this narrows
    /// what is here rather than asking for matches.
    fn matches(&self) -> Vec<&SessionInfo> {
        let query = self.query.trim().to_lowercase();
        self.sessions
            .iter()
            .filter(|session| {
                query.is_empty()
                    || label(session).to_lowercase().contains(&query)
                    || session
                        .session_id
                        .to_string()
                        .to_lowercase()
                        .contains(&query)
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
    session
        .title
        .clone()
        .filter(|title| !title.trim().is_empty())
        .unwrap_or_else(|| session.session_id.to_string())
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
                this.child(
                    div()
                        .id(SharedString::from("session-error"))
                        .text_sm()
                        .text_color(cx.theme().danger)
                        .child(error),
                )
            })
            .when(empty && self.error.is_none(), |this| {
                this.child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(if self.loading {
                            "Loading…"
                        } else if self.query.trim().is_empty() {
                            "No stored sessions yet."
                        } else {
                            "No session matches that."
                        }),
                )
            })
            .child(rows)
            .when(self.next_cursor.is_some(), |this| {
                this.child(
                    Button::new("session-more")
                        .ghost()
                        .label(if self.loading_more {
                            "Loading…"
                        } else {
                            "Load more"
                        })
                        .disabled(self.loading_more)
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(PickerEvent::LoadMore))),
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
