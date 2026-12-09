use crate::client::SessionSummary;
use gpui_kit::{
    component::{
        ActiveTheme, WindowExt,
        button::{Button, ButtonVariants},
        input::{Input, InputEvent, InputState},
    },
    *,
};

/// Session search and selection. It reports intent; the app performs the load.
pub(crate) struct SessionPicker {
    search: Entity<InputState>,
    sessions: Vec<SessionSummary>,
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
        cx.subscribe_in(&search, window, |this, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. })
                && let Some(session) = this.matches(cx).into_iter().next()
            {
                cx.emit(PickerEvent::Open(session.id));
                window.close_dialog(cx);
            }
        })
        .detach();
        Self {
            search,
            sessions: Vec::new(),
            loading: true,
        }
    }

    pub(crate) fn set_sessions(&mut self, sessions: Vec<SessionSummary>, cx: &mut Context<Self>) {
        self.sessions = sessions;
        self.loading = false;
        cx.notify();
    }

    pub(crate) fn set_failed(&mut self, cx: &mut Context<Self>) {
        self.loading = false;
        cx.notify();
    }

    /// Sessions matching the current search text, in agent order.
    pub(crate) fn matches(&self, cx: &App) -> Vec<SessionSummary> {
        let query = self.search.read(cx).value().to_lowercase();
        self.sessions
            .iter()
            .filter(|session| {
                query.is_empty()
                    || session.id.to_lowercase().contains(&query)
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
        let empty = sessions.is_empty();
        let muted = cx.theme().muted_foreground;
        let loading = self.loading;
        div()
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
                    .children(sessions.into_iter().map(|session| {
                        let id = session.id.clone();
                        let detail = session.updated_at.unwrap_or_else(|| id.clone());
                        Button::new(SharedString::from(format!("session-{id}")))
                            .ghost()
                            .w_full()
                            .justify_start()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .items_start()
                                    .gap_0p5()
                                    .min_w_0()
                                    .child(session.title.unwrap_or_else(|| id.clone()))
                                    .child(div().text_xs().text_color(muted).child(detail)),
                            )
                            .on_click(cx.listener(move |_, _, window, cx| {
                                cx.emit(PickerEvent::Open(id.clone()));
                                window.close_dialog(cx);
                            }))
                    })),
            )
            .children(
                (empty && !loading).then(|| div().text_sm().text_color(muted).child("No sessions")),
            )
            .children(loading.then(|| div().text_sm().text_color(muted).child("Loading sessions…")))
            .child(
                Button::new("picker-new")
                    .ghost()
                    .label("New session")
                    .on_click(cx.listener(|_, _, window, cx| {
                        cx.emit(PickerEvent::New);
                        window.close_dialog(cx);
                    })),
            )
    }
}
