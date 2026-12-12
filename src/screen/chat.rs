use super::message::{self, MessageView};
use crate::chat::{Chat, ChatEffect};
use crate::general::session::Row;
use crate::general::session::SessionState;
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

/// Business state supplied by Chat; presentation is derived here.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ChatState {
    pub(crate) state: SessionState,
    pub(crate) has_session: bool,
    pub(crate) error: Option<SharedString>,
}

/// Conversation screen: transcript list plus composer. It observes [`Chat`] and
/// never talks to the agent or the ACP channel directly.
pub(crate) struct ChatScreen {
    chat: Entity<Chat>,
    input: Entity<TextareaState>,
    rows: Rc<Vec<Entity<MessageView>>>,
    scroll: Entity<MessageScrollerState>,
    state: ChatState,
    _input: Subscription,
    _chat: Subscription,
}

impl ChatScreen {
    pub(crate) fn new(chat: Entity<Chat>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder("Ask anything…")
                .submit_on_enter(true)
                .auto_grow(1, 8)
        });
        input.read(cx).focus_handle(cx).focus(window, cx);
        let input_subscription = cx.subscribe_in(&input, window, |this, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { shift: false, .. }) {
                this.submit(window, cx);
            }
        });
        let chat_subscription = cx.observe(&chat, |this, _, cx| this.sync_from_chat(cx));
        Self {
            chat,
            input,
            rows: Rc::new(Vec::new()),
            scroll: cx.new(|cx| MessageScrollerState::new(0, cx)),
            state: ChatState {
                state: SessionState::Idle,
                has_session: false,
                error: None,
            },
            _input: input_subscription,
            _chat: chat_subscription,
        }
    }

    fn sync_from_chat(&mut self, cx: &mut Context<Self>) {
        // G-04 replaces this full copy with incremental row updates.
        let rows = self.chat.read(cx).rows(cx).to_vec();
        self.sync(&rows, cx);
        let state = {
            let chat = self.chat.read(cx);
            ChatState {
                state: chat.state(cx),
                has_session: chat.id(cx).is_some(),
                error: chat.error(cx).map(Into::into),
            }
        };
        self.set_state(state, cx);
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

    pub(crate) fn apply_draft(
        &mut self,
        effects: Vec<ChatEffect>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for effect in effects {
            match effect {
                ChatEffect::ClearDraft => self.clear_input(window, cx),
                ChatEffect::RestoreDraft(text) => self.restore_draft(text, window, cx),
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn draft(&self, cx: &App) -> String {
        self.input.read(cx).value().to_string()
    }

    /// Accepts the draft; Chat clears it once it accepts the prompt.
    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.chat.read(cx).state(cx).is_ready() {
            return;
        }
        let text = self.input.read(cx).value().to_string();
        if text.trim().is_empty() {
            return;
        }
        let effects = self.chat.update(cx, |chat, cx| chat.send(text, cx));
        self.apply_draft(effects, window, cx);
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        self.chat.update(cx, |chat, cx| chat.cancel(cx));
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
                .on_click(cx.listener(|this, _, _, cx| this.cancel(cx)))
        } else {
            Button::new("submit")
                .icon(IconName::ArrowUp)
                .accessibility_label("Send message")
                .tooltip("Send")
                .disabled(!self.state.state.is_ready())
                .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx)))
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
    use super::{ChatScreen, ChatState};
    use crate::chat::Chat;
    use crate::general::acp::{Backend, BackendEvent, Command, SessionEvent, TurnId};
    use crate::general::session::{Row, RowKind, SessionState, Sessions};
    use agent_client_protocol::schema::v1::SessionId;
    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{AppContext, Entity, TestAppContext, WindowOptions};

    fn chat_entity(cx: &mut TestAppContext) -> Entity<Chat> {
        let (tx, _rx) = async_channel::unbounded();
        let sessions = cx.new(|_| Sessions::new(Backend::from_sender(tx)));
        cx.new(|cx| Chat::new(sessions, cx))
    }

    #[gpui_kit::test]
    fn session_state_controls_hints_and_submission(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let chat = chat_entity(cx);
        let (_, screen) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| ChatScreen::new(chat, window, cx))
            })
            .unwrap()
        });
        cx.update(|cx| {
            screen.update(cx, |screen, cx| {
                for (state, hint) in [
                    (SessionState::CreatingSession, "Starting the agent…"),
                    (SessionState::LoadingSession, "Loading the session…"),
                    (SessionState::Prompting, "Generating…"),
                    (
                        SessionState::Disconnected,
                        "Disconnected · press Enter to reconnect",
                    ),
                ] {
                    screen.set_state(
                        ChatState {
                            state,
                            has_session: false,
                            error: None,
                        },
                        cx,
                    );
                    assert_eq!(screen.hint(), Some(hint));
                }
                screen.set_state(
                    ChatState {
                        state: SessionState::Idle,
                        has_session: false,
                        error: None,
                    },
                    cx,
                );
                assert_eq!(screen.hint(), Some("Ask anything to start a session"));
                screen.set_state(
                    ChatState {
                        state: SessionState::Idle,
                        has_session: true,
                        error: None,
                    },
                    cx,
                );
                assert_eq!(screen.hint(), None);
            });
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
        let chat = chat_entity(cx);
        let (handle, screen) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| ChatScreen::new(chat, window, cx))
            })
            .unwrap()
        });
        cx.update(|cx| screen.update(cx, |screen, cx| screen.sync(&rows(100, "session-a"), cx)));
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();

        let first = cx.update(|cx| first_row(&screen, cx));
        let mut updated = rows(100, "session-a");
        updated[0].text.push_str(" streamed update");
        cx.update(|cx| screen.update(cx, |screen, cx| screen.sync(&updated, cx)));
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        assert_eq!(cx.update(|cx| first_row(&screen, cx)), first);
        assert!(
            cx.update(|cx| first.read(cx).row.text.clone())
                .ends_with(" streamed update")
        );

        cx.update(|cx| screen.update(cx, |screen, cx| screen.sync(&rows(1, "session-b"), cx)));
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        assert_ne!(cx.update(|cx| first_row(&screen, cx)), first);
    }

    fn first_row(screen: &Entity<ChatScreen>, cx: &gpui_kit::App) -> Entity<super::MessageView> {
        screen.read(cx).rows[0].clone()
    }

    #[gpui_kit::test]
    fn streaming_follows_only_when_the_reader_is_at_the_tail(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let chat = chat_entity(cx);
        let (handle, screen) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| ChatScreen::new(chat, window, cx))
            })
            .unwrap()
        });
        cx.update(|cx| screen.update(cx, |screen, cx| screen.sync(&rows(60, "session-a"), cx)));
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        assert!(cx.update(|cx| screen.read(cx).scroll.read(cx).is_following_tail()));

        let mut streamed = rows(60, "session-a");
        streamed.last_mut().unwrap().text.push_str(" stream");
        cx.update(|cx| screen.update(cx, |screen, cx| screen.sync(&streamed, cx)));
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        assert!(cx.update(|cx| screen.read(cx).scroll.read(cx).is_following_tail()));

        cx.update(|cx| {
            screen.read(cx).scroll.clone().update(cx, |scroll, cx| {
                scroll.scroll_to_item(5, cx);
            });
        });
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        assert!(!cx.update(|cx| screen.read(cx).scroll.read(cx).is_following_tail()));
        let reading = cx.update(|cx| screen.read(cx).scroll.read(cx).logical_scroll_top().item_ix);

        let mut more = streamed.clone();
        more.push(Row {
            id: "row-extra".into(),
            kind: RowKind::Answer,
            text: "more output".into(),
        });
        cx.update(|cx| screen.update(cx, |screen, cx| screen.sync(&more, cx)));
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        assert_eq!(
            cx.update(|cx| screen.read(cx).scroll.read(cx).logical_scroll_top().item_ix),
            reading,
            "reading position must survive streaming output"
        );
    }

    #[gpui_kit::test]
    fn submitting_sends_through_chat_and_clears_the_accepted_draft(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (tx, commands) = async_channel::unbounded();
        let sessions = cx.new(|_| Sessions::new(Backend::from_sender(tx)));
        let chat = cx.new(|cx| Chat::new(sessions.clone(), cx));
        // A session already exists, so sending emits a Prompt immediately.
        let notices = sessions.update(cx, |sessions, cx| {
            sessions.receive(
                BackendEvent::Session(SessionEvent::Loaded {
                    id: SessionId::new("session"),
                }),
                cx,
            )
        });
        chat.update(cx, |chat, cx| {
            for notice in notices {
                chat.receive(notice, cx);
            }
        });
        let (handle, screen) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| ChatScreen::new(chat, window, cx))
            })
            .unwrap()
        });
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.input("hello", cx);
            window.press("enter", cx);
        })
        .unwrap();
        assert_eq!(
            commands.try_recv().unwrap(),
            Command::Prompt {
                turn: TurnId::new(1),
                session: "session".into(),
                text: "hello".into()
            }
        );
        cx.update(|cx| assert_eq!(screen.read(cx).draft(cx), ""));
    }
}
