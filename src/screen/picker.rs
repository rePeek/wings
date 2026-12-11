use crate::keys::{PickerNext, PickerPrev};
use agent_client_protocol::schema::v1::SessionInfo;
use gpui_kit::{
    component::{
        ActiveTheme, Selectable,
        button::{Button, ButtonVariants},
        input::{Input, InputEvent, InputState},
    },
    *,
};

/// Session search and selection. It reports intent; the app performs the load.
pub(crate) struct SessionPicker {
    search: Entity<InputState>,
    sessions: Vec<SessionInfo>,
    selected: usize,
    loading: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum PickerEvent {
    Open(String),
    New,
}

impl EventEmitter<PickerEvent> for SessionPicker {}

impl SessionPicker {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search sessions…"));
        search.read(cx).focus_handle(cx).focus(window, cx);
        cx.subscribe_in(&search, window, |this, _, event, _, cx| {
            if matches!(event, InputEvent::PressEnter { .. })
                && let Some(session) = this.highlighted(cx)
            {
                cx.emit(PickerEvent::Open(session.session_id.to_string()));
            }
        })
        .detach();
        Self {
            search,
            sessions: Vec::new(),
            selected: 0,
            loading: true,
        }
    }

    pub(crate) fn set_sessions(&mut self, sessions: Vec<SessionInfo>, cx: &mut Context<Self>) {
        self.sessions = sessions;
        self.selected = 0;
        self.loading = false;
        cx.notify();
    }

    pub(crate) fn set_failed(&mut self, cx: &mut Context<Self>) {
        self.loading = false;
        cx.notify();
    }

    /// The highlighted session, kept valid while the search text changes.
    pub(crate) fn highlighted(&self, cx: &App) -> Option<SessionInfo> {
        self.matches(cx).get(self.selected).cloned()
    }

    fn select_next(&mut self, cx: &mut Context<Self>) {
        let count = self.matches(cx).len();
        if count > 0 {
            self.selected = (self.selected + 1) % count;
            cx.notify();
        }
    }

    fn select_prev(&mut self, cx: &mut Context<Self>) {
        let count = self.matches(cx).len();
        if count > 0 {
            self.selected = (self.selected + count - 1) % count;
            cx.notify();
        }
    }

    /// Sessions matching the current search text, in agent order.
    pub(crate) fn matches(&self, cx: &App) -> Vec<SessionInfo> {
        let query = self.search.read(cx).value().to_lowercase();
        self.sessions
            .iter()
            .filter(|session| {
                query.is_empty()
                    || session.session_id.0.to_lowercase().contains(&query)
                    || session
                        .title
                        .as_deref()
                        .is_some_and(|title| title.to_lowercase().contains(&query))
            })
            .cloned()
            .collect()
    }
}

impl Render for SessionPicker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let sessions = self.matches(cx);
        let count = sessions.len();
        let selected = if count == 0 {
            None
        } else {
            Some(self.selected.min(count - 1))
        };
        let loading = self.loading;
        let muted = cx.theme().muted_foreground;
        div()
            .key_context("SessionPicker")
            .on_action(cx.listener(|this, _: &PickerNext, _, cx| this.select_next(cx)))
            .on_action(cx.listener(|this, _: &PickerPrev, _, cx| this.select_prev(cx)))
            .flex()
            .flex_col()
            .gap_3()
            .child(Input::new(&self.search))
            .child(
                div()
                    .id("session-list")
                    .max_h_72()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .children(sessions.into_iter().enumerate().map(|(ix, session)| {
                        let id = session.session_id.to_string();
                        let detail = session
                            .updated_at
                            .clone()
                            .unwrap_or_else(|| session.cwd.display().to_string());
                        Button::new(SharedString::from(format!("session-{id}")))
                            .ghost()
                            .w_full()
                            .justify_start()
                            .selected(selected == Some(ix))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .items_start()
                                    .gap_0p5()
                                    .min_w_0()
                                    .child(session.title.clone().unwrap_or_else(|| id.clone()))
                                    .child(div().text_xs().text_color(muted).child(detail)),
                            )
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.emit(PickerEvent::Open(id.clone()));
                            }))
                    })),
            )
            .children(
                (count == 0 && !loading)
                    .then(|| div().text_sm().text_color(muted).child("No sessions")),
            )
            .children(loading.then(|| div().text_sm().text_color(muted).child("Loading sessions…")))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        Button::new("picker-new")
                            .ghost()
                            .label("New session")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(PickerEvent::New))),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child("↑↓ Navigate · Enter · Esc"),
                    ),
            )
    }
}
