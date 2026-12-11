use super::message::{self, MessageView};
use crate::conversation::Row;
use crate::session::SessionState;
use gpui_kit::{
    component::{
        ActiveTheme, Disableable, IconName,
        alert::Alert,
        button::Button,
        input::{InputEvent, Textarea, TextareaState},
        message_scroller::{MessageScroller, MessageScrollerState},
    },
    *,
};
use std::{collections::HashMap, rc::Rc};

/// Raised by the conversation UI; the app turns it into agent commands.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ChatEvent {
    Send(String),
    Cancel,
}

/// Business state supplied by the controller; presentation is derived here.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ChatState {
    pub(crate) state: SessionState,
    pub(crate) has_session: bool,
    pub(crate) error: Option<SharedString>,
}

/// Conversation screen: transcript list plus composer. It never talks to the agent.
pub(crate) struct ChatScreen {
    input: Entity<TextareaState>,
    rows: Rc<Vec<Entity<MessageView>>>,
    scroll: Entity<MessageScrollerState>,
    state: ChatState,
    _input: Subscription,
}

impl EventEmitter<ChatEvent> for ChatScreen {}

impl ChatScreen {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder("Ask anything…")
                .submit_on_enter(true)
                .auto_grow(1, 8)
        });
        input.read(cx).focus_handle(cx).focus(window, cx);
        let subscription = cx.subscribe_in(&input, window, |this, _, event, _window, cx| {
            if matches!(event, InputEvent::PressEnter { shift: false, .. }) {
                this.submit(cx);
            }
        });
        Self {
            input,
            rows: Rc::new(Vec::new()),
            scroll: cx.new(|cx| MessageScrollerState::new(0, cx)),
            state: ChatState {
                state: SessionState::Idle,
                has_session: false,
                error: None,
            },
            _input: subscription,
        }
    }

    pub(crate) fn set_state(&mut self, state: ChatState, cx: &mut Context<Self>) {
        if self.state != state {
            self.state = state;
            cx.notify();
        }
    }

    fn hint(&self) -> Option<&'static str> {
        match self.state.state {
            SessionState::CreatingSession => Some("Starting the agent…"),
            SessionState::LoadingSession => Some("Loading the session…"),
            SessionState::Prompting => Some("Generating…"),
            SessionState::Disconnected => Some("Disconnected · press Enter to reconnect"),
            SessionState::Idle if !self.state.has_session => {
                Some("Ask anything to start a session")
            }
            SessionState::Idle => None,
        }
    }

    pub(crate) fn clear_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_input("", window, cx);
    }

    pub(crate) fn set_input(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.input
            .update(cx, |input, cx| input.set_value(text, window, cx));
    }

    /// Keep the undelivered prompt before any draft typed while waiting.
    pub(crate) fn restore_draft(
        &mut self,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current = self.input.read(cx).value().to_string();
        let restored = if current.is_empty() {
            text
        } else {
            format!("{text}\n\n{current}")
        };
        self.set_input(&restored, window, cx);
    }

    #[cfg(test)]
    pub(crate) fn draft(&self, cx: &App) -> String {
        self.input.read(cx).value().to_string()
    }

    /// Reports the draft; the app clears it once it accepts the prompt.
    fn submit(&mut self, cx: &mut Context<Self>) {
        if !self.state.state.is_ready() {
            return;
        }
        let text = self.input.read(cx).value().to_string();
        if text.trim().is_empty() {
            return;
        }
        cx.emit(ChatEvent::Send(text));
    }

    /// Reuses row entities by display ID and keeps only changed rows measured again.
    pub(crate) fn sync(&mut self, rows: &[Row], cx: &mut Context<Self>) {
        let old: HashMap<_, _> = self
            .rows
            .iter()
            .map(|view| (view.read(cx).row.id.clone(), view.clone()))
            .collect();
        let mut changed = Vec::new();
        let next: Vec<_> = rows
            .iter()
            .enumerate()
            .map(|(ix, row)| {
                if let Some(view) = old.get(&row.id) {
                    if view.read(cx).row != *row {
                        view.update(cx, |view, cx| {
                            view.row = row.clone();
                            cx.notify();
                        });
                        changed.push(ix);
                    }
                    view.clone()
                } else {
                    let scroll = self.scroll.downgrade();
                    cx.new(|_| MessageView::new(row.clone(), scroll, ix))
                }
            })
            .collect();
        let prefix = next
            .iter()
            .zip(self.rows.iter())
            .take_while(|(a, b)| a == b)
            .count();
        let old_len = self.rows.len();
        self.rows = Rc::new(next);
        self.scroll.update(cx, |scroll, cx| {
            if prefix != old_len || rows.len() != old_len {
                scroll.splice(prefix..old_len, rows.len() - prefix, cx);
            }
            for ix in changed {
                scroll.remeasure_items(ix..ix + 1, cx);
            }
        });
        cx.notify();
    }
    fn render_transcript(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.rows.is_empty() {
            return div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .px_4()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .children(self.hint())
                .into_any_element();
        }
        let rows = self.rows.clone();
        MessageScroller::new("transcript", self.scroll.clone(), move |ix, _, _| {
            rows[ix].clone()
        })
        .size_full()
        .into_any_element()
    }

    /// Composer: one surface, one action slot that sends or stops.
    fn render_composer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let notice = self.state.error.clone();
        let busy = self.state.state.is_busy();
        let status = (busy && notice.is_none()).then_some("Generating…");
        let action = if busy {
            Button::new("submit")
                .icon(IconName::Square)
                .accessibility_label("Stop generating")
                .tooltip("Stop")
                .on_click(cx.listener(|_, _, _, cx| cx.emit(ChatEvent::Cancel)))
        } else {
            Button::new("submit")
                .icon(IconName::ArrowUp)
                .accessibility_label("Send message")
                .tooltip("Send")
                .disabled(!self.state.state.is_ready())
                .on_click(cx.listener(|this, _, _, cx| this.submit(cx)))
        };
        div().w_full().flex().justify_center().child(
            div()
                .w_full()
                .max_w(px(message::READING_WIDTH))
                .px_4()
                .pt_2()
                .pb_4()
                .flex()
                .flex_col()
                .gap_2()
                .children(notice.map(|notice| Alert::error("chat-error", notice)))
                .children(status.map(|status| div().text_sm().text_color(muted).child(status)))
                .child(
                    div()
                        .flex()
                        .items_end()
                        .gap_2()
                        .child(Textarea::new(&self.input).flex_1())
                        .child(action),
                ),
        )
    }
}

impl Render for ChatScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(div().flex_1().min_h_0().child(self.render_transcript(cx)))
            .child(self.render_composer(cx))
    }
}
#[cfg(test)]
mod tests {
    use super::{ChatEvent, ChatScreen};
    use crate::conversation::{Row, RowKind};
    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{AppContext, Entity, TestAppContext, WindowOptions};

    #[gpui_kit::test]
    fn session_state_controls_hints_and_submission(cx: &mut TestAppContext) {
        use crate::session::SessionState;
        cx.update(gpui_kit::init);
        let (_, chat) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| ChatScreen::new(window, cx))
            })
            .unwrap()
        });
        cx.update(|cx| {
            let events = std::rc::Rc::new(std::cell::Cell::new(0));
            let count = events.clone();
            let _subscription =
                cx.subscribe(&chat, move |_, _: &ChatEvent, _| count.set(count.get() + 1));
            chat.update(cx, |chat, cx| {
                for (state, hint) in [
                    (SessionState::CreatingSession, "Starting the agent…"),
                    (SessionState::LoadingSession, "Loading the session…"),
                    (SessionState::Prompting, "Generating…"),
                    (
                        SessionState::Disconnected,
                        "Disconnected · press Enter to reconnect",
                    ),
                ] {
                    chat.set_state(
                        super::ChatState {
                            state,
                            has_session: false,
                            error: None,
                        },
                        cx,
                    );
                    assert_eq!(chat.hint(), Some(hint));
                    if state != SessionState::Disconnected {
                        chat.submit(cx);
                    }
                }
                chat.set_state(
                    super::ChatState {
                        state: SessionState::Idle,
                        has_session: false,
                        error: None,
                    },
                    cx,
                );
                assert_eq!(chat.hint(), Some("Ask anything to start a session"));
                chat.set_state(
                    super::ChatState {
                        state: SessionState::Idle,
                        has_session: true,
                        error: None,
                    },
                    cx,
                );
                assert_eq!(chat.hint(), None);
            });
            assert_eq!(events.get(), 0);
        });
    }

    fn rows(count: usize, prefix: &str) -> Vec<Row> {
        (0..count)
            .map(|ix| Row {
                id: format!("{prefix}:{ix}"),
                kind: RowKind::Answer,
                text: format!("Message {ix}"),
            })
            .collect()
    }

    #[gpui_kit::test]
    fn transcript_updates_keep_row_identity_and_switch_removes_old_rows(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, chat) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| ChatScreen::new(window, cx))
            })
            .unwrap()
        });
        cx.update(|cx| chat.update(cx, |chat, cx| chat.sync(&rows(100, "session-a"), cx)));
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();

        let first = cx.update(|cx| first_row(&chat, cx));
        let mut updated = rows(100, "session-a");
        updated[0].text.push_str(" streamed update");
        cx.update(|cx| chat.update(cx, |chat, cx| chat.sync(&updated, cx)));
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        assert_eq!(cx.update(|cx| first_row(&chat, cx)), first);
        assert!(
            cx.update(|cx| first.read(cx).row.text.clone())
                .ends_with("streamed update")
        );

        cx.update(|cx| chat.update(cx, |chat, cx| chat.sync(&rows(1, "session-b"), cx)));
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        assert_ne!(cx.update(|cx| first_row(&chat, cx)), first);
    }

    fn first_row(chat: &Entity<ChatScreen>, cx: &gpui_kit::App) -> Entity<super::MessageView> {
        chat.read(cx).rows[0].clone()
    }

    #[gpui_kit::test]
    fn streaming_follows_only_when_the_reader_is_at_the_tail(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, chat) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| ChatScreen::new(window, cx))
            })
            .unwrap()
        });
        cx.update(|cx| chat.update(cx, |chat, cx| chat.sync(&rows(60, "session-a"), cx)));
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        assert!(cx.update(|cx| chat.read(cx).scroll.read(cx).is_following_tail()));

        let mut streamed = rows(60, "session-a");
        streamed.last_mut().unwrap().text.push_str(" stream");
        cx.update(|cx| chat.update(cx, |chat, cx| chat.sync(&streamed, cx)));
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        assert!(cx.update(|cx| chat.read(cx).scroll.read(cx).is_following_tail()));

        cx.update(|cx| {
            chat.read(cx).scroll.clone().update(cx, |scroll, cx| {
                scroll.scroll_to_item(5, cx);
            });
        });
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        assert!(!cx.update(|cx| chat.read(cx).scroll.read(cx).is_following_tail()));
        let reading = cx.update(|cx| chat.read(cx).scroll.read(cx).logical_scroll_top().item_ix);

        let mut more = streamed.clone();
        more.push(Row {
            id: "row-extra".into(),
            kind: RowKind::Answer,
            text: "more output".into(),
        });
        cx.update(|cx| chat.update(cx, |chat, cx| chat.sync(&more, cx)));
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        assert_eq!(
            cx.update(|cx| chat.read(cx).scroll.read(cx).logical_scroll_top().item_ix),
            reading,
            "reading position must survive streaming output"
        );
    }

    #[gpui_kit::test]
    fn submitting_emits_the_draft_and_leaves_clearing_to_the_owner(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, chat) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| ChatScreen::new(window, cx))
            })
            .unwrap()
        });
        cx.update(|cx| {
            chat.update(cx, |chat, cx| {
                chat.set_state(
                    crate::screen::chat::ChatState {
                        state: crate::session::SessionState::Idle,
                        has_session: true,
                        error: None,
                    },
                    cx,
                )
            });
            cx.subscribe(&chat, |_, event: &ChatEvent, _| {
                assert_eq!(event, &ChatEvent::Send("hello".into()));
            })
            .detach();
        });
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.input("hello", cx);
            window.press("enter", cx);
        })
        .unwrap();
        // The screen reports intent only; the app clears the accepted draft.
        cx.update(|cx| assert_eq!(chat.read(cx).draft(cx), "hello"));
    }
}
