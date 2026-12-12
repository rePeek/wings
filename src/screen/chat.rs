use super::message::{self, MessageView};
use crate::chat::{Chat, ChatEffect};
use crate::general::session::SessionState;
use crate::general::session::{ConfigOptionView, ConversationChange, Message, Session};
use gpui_kit::{
    component::{
        ActiveTheme, Disableable, IconName,
        alert::Alert,
        button::{Button, ButtonVariants},
        input::{InputEvent, Textarea, TextareaState},
        menu::{DropdownMenu, PopupMenuItem},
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
    /// The agent's options as last read. Part of the state so a new value
    /// repaints the composer even when nothing else changed.
    pub(crate) config: Rc<Vec<ConfigOptionView>>,
    /// A config change is on its way; the composer waits for it.
    pub(crate) configuring: bool,
}

/// Conversation screen: transcript list plus composer. It observes [`Chat`] and
/// follows the session it shows, so a streamed chunk touches one message view.
pub(crate) struct ChatScreen {
    chat: Entity<Chat>,
    input: Entity<TextareaState>,
    session: Option<Entity<Session>>,
    messages: Rc<Vec<Entity<MessageView>>>,
    scroll: Entity<MessageScrollerState>,
    state: ChatState,
    _input: Subscription,
    _chat: Subscription,
    _session: Option<Subscription>,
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
            session: None,
            messages: Rc::new(Vec::new()),
            scroll: cx.new(|cx| MessageScrollerState::new(0, cx)),
            state: ChatState {
                state: SessionState::Idle,
                has_session: false,
                error: None,
                config: Rc::default(),
                configuring: false,
            },
            _input: input_subscription,
            _chat: chat_subscription,
            _session: None,
        }
    }

    /// Keeps the followed session current and the header state fresh. The
    /// transcript itself is reloaded only when the session changes.
    fn sync_from_chat(&mut self, cx: &mut Context<Self>) {
        let active = self.chat.read(cx).active_session();
        let switched = active != self.session;
        if switched {
            self._session = active.as_ref().map(|session| {
                let session = session.clone();
                cx.subscribe(
                    &session,
                    |this, session, change: &ConversationChange, cx| {
                        this.apply_change(&session, *change, cx)
                    },
                )
            });
            self.session = active;
        }
        if switched {
            self.reload(cx);
        }
        let state = {
            let chat = self.chat.read(cx);
            ChatState {
                state: chat.state(cx),
                has_session: chat.id(cx).is_some(),
                error: chat.error(cx).map(Into::into),
                config: chat.config_options(cx),
                configuring: chat.configuring(cx),
            }
        };
        self.set_state(state, cx);
    }

    /// One message changed: touch only that view.
    fn apply_change(
        &mut self,
        session: &Entity<Session>,
        change: ConversationChange,
        cx: &mut Context<Self>,
    ) {
        let index = match change {
            ConversationChange::Appended { index } => {
                let Some(message) = session.read(cx).message(index).cloned() else {
                    return;
                };
                let scroll = self.scroll.downgrade();
                let view = cx.new(|_| MessageView::new(message, scroll, index));
                let mut messages = (*self.messages).clone();
                messages.push(view);
                self.messages = Rc::new(messages);
                self.scroll.update(cx, |scroll, cx| {
                    cx.notify();
                    scroll.splice(index..index, 1, cx);
                });
                cx.notify();
                return;
            }
            ConversationChange::Updated { index } => index,
            ConversationChange::Reset => {
                self.reload(cx);
                return;
            }
        };
        let Some(message) = session.read(cx).message(index).cloned() else {
            return;
        };
        let Some(view) = self.messages.get(index).cloned() else {
            return;
        };
        if view.read(cx).message == message {
            return;
        }
        view.update(cx, |view, cx| {
            view.message = message;
            cx.notify();
        });
        self.scroll.update(cx, |scroll, cx| {
            scroll.remeasure_items(index..index + 1, cx);
        });
        cx.notify();
    }

    /// Replaces the transcript wholesale; used when the shown session changes.
    fn reload(&mut self, cx: &mut Context<Self>) {
        let messages = self.chat.read(cx).messages(cx);
        self.sync(&messages, cx);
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
            SessionState::Cancelling => Some("Stopping…"),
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
    pub(crate) fn views(&self) -> &[Entity<MessageView>] {
        &self.messages
    }

    #[cfg(test)]
    pub(crate) fn draft(&self, cx: &App) -> String {
        self.input.read(cx).value().to_string()
    }

    /// Accepts the draft; Chat clears it once it accepts the prompt.
    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.chat.read(cx).state(cx).is_ready() || self.state.configuring {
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

    /// Reuses message views by id and keeps only changed messages measured again.
    pub(crate) fn sync(&mut self, messages: &[Message], cx: &mut Context<Self>) {
        let old: HashMap<_, _> = self
            .messages
            .iter()
            .map(|view| (view.read(cx).message.id, view.clone()))
            .collect();
        let mut changed = Vec::new();
        let next: Vec<_> = messages
            .iter()
            .enumerate()
            .map(|(ix, message)| {
                if let Some(view) = old.get(&message.id) {
                    if view.read(cx).message != *message {
                        view.update(cx, |view, cx| {
                            view.message = message.clone();
                            cx.notify();
                        });
                        changed.push(ix);
                    }
                    view.clone()
                } else {
                    let scroll = self.scroll.downgrade();
                    cx.new(|_| MessageView::new(message.clone(), scroll, ix))
                }
            })
            .collect();
        let prefix = next
            .iter()
            .zip(self.messages.iter())
            .take_while(|(a, b)| a == b)
            .count();
        let old_len = self.messages.len();
        self.messages = Rc::new(next);
        self.scroll.update(cx, |scroll, cx| {
            if prefix != old_len || messages.len() != old_len {
                scroll.splice(prefix..old_len, messages.len() - prefix, cx);
            }
            for ix in changed {
                scroll.remeasure_items(ix..ix + 1, cx);
            }
        });
        cx.notify();
    }

    fn render_transcript(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.messages.is_empty() {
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
        let messages = self.messages.clone();
        MessageScroller::new("transcript", self.scroll.clone(), move |ix, _, _| {
            messages[ix].clone()
        })
        .size_full()
        .into_any_element()
    }

    /// One control per config option the agent reported. Nothing is shown when
    /// the agent offers nothing, so the composer stays a single surface.
    fn render_config_options(&self, cx: &mut Context<Self>) -> AnyElement {
        let options = self.state.config.clone();
        if options.is_empty() {
            return div().into_any_element();
        }
        // Changing a setting mid-turn would race the prompt it applies to.
        let enabled = self.state.state == SessionState::Idle && !self.state.configuring;
        let muted = cx.theme().muted_foreground;
        let screen = cx.entity();
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .children(options.iter().cloned().map(|option| {
                let screen = screen.clone();
                let current = option
                    .choices
                    .iter()
                    .find(|(id, _)| *id == option.current)
                    .map(|(_, label)| label.clone())
                    .unwrap_or_else(|| option.current.clone());
                Button::new(SharedString::from(format!("config-{}", option.id)))
                    .ghost()
                    .icon(IconName::ChevronDown)
                    .label(format!("{} · {current}", option.name))
                    .text_color(muted)
                    .disabled(!enabled)
                    .dropdown_menu(move |mut menu, _, _| {
                        for (value, label) in &option.choices {
                            let screen = screen.clone();
                            let config_id = option.id.clone();
                            let value = value.clone();
                            menu = menu.item(PopupMenuItem::new(label.clone()).on_click(
                                move |_, _, cx| {
                                    let config_id = config_id.clone();
                                    let value = value.clone();
                                    screen.update(cx, |screen, cx| {
                                        screen.choose_config(config_id, value, cx)
                                    });
                                },
                            ));
                        }
                        menu
                    })
            }))
            .into_any_element()
    }

    fn choose_config(&mut self, config_id: String, value: String, cx: &mut Context<Self>) {
        self.chat
            .update(cx, |chat, cx| chat.set_config_choice(config_id, value, cx));
    }

    /// Composer: one surface, one action slot that sends or stops.
    fn render_composer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let notice = self.state.error.clone();
        let busy = self.state.state.is_busy();
        let stopping = self.state.state.is_cancelling();
        let status = match (busy, stopping, notice.is_none()) {
            (true, true, true) => Some("Stopping…"),
            (true, false, true) => Some("Generating…"),
            _ => None,
        };
        let action = if busy {
            Button::new("submit")
                .icon(IconName::Square)
                .accessibility_label("Stop generating")
                .tooltip("Stop")
                .disabled(stopping)
                .on_click(cx.listener(|this, _, _, cx| this.cancel(cx)))
        } else {
            Button::new("submit")
                .icon(IconName::ArrowUp)
                .accessibility_label("Send message")
                .tooltip("Send")
                .disabled(!self.state.state.is_ready() || self.state.configuring)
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
                .child(self.render_config_options(cx))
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
    use crate::general::acp::{Backend, BackendEvent, Command, SessionEvent};
    use crate::general::permission::Permissions;
    use crate::general::session::{
        Message, MessageContent, MessageId, Role, SessionState, Sessions,
    };
    use agent_client_protocol::schema::v1::SessionId;
    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{AppContext, Entity, TestAppContext, WindowOptions};
    use std::rc::Rc;

    fn chat_entity(cx: &mut TestAppContext) -> Entity<Chat> {
        let (tx, _rx) = async_channel::unbounded();
        let sessions = cx.new(|_| Sessions::new(Backend::from_sender(tx)));
        let permissions = cx.new(|_| Permissions::new());
        cx.new(|cx| Chat::new(sessions, permissions, cx))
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
                            config: Rc::default(),
                            configuring: false,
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
                        config: Rc::default(),
                        configuring: false,
                    },
                    cx,
                );
                assert_eq!(screen.hint(), Some("Ask anything to start a session"));
                screen.set_state(
                    ChatState {
                        state: SessionState::Idle,
                        has_session: true,
                        error: None,
                        config: Rc::default(),
                        configuring: false,
                    },
                    cx,
                );
                assert_eq!(screen.hint(), None);
            });
        });
    }

    fn messages(count: usize, prefix: &str) -> Vec<Message> {
        // Ids must differ per transcript, the way real ones do.
        let base = prefix.bytes().map(u64::from).sum::<u64>() * 1000;
        (0..count)
            .map(|ix| Message {
                id: MessageId::new(base + ix as u64),
                role: Role::Assistant,
                content: vec![MessageContent::Text(format!("{prefix}: Message {ix}"))],
            })
            .collect()
    }

    #[gpui_kit::test]
    fn transcript_updates_keep_message_identity_and_switch_removes_old_messages(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let chat = chat_entity(cx);
        let (handle, screen) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| ChatScreen::new(chat, window, cx))
            })
            .unwrap()
        });
        cx.update(|cx| {
            screen.update(cx, |screen, cx| {
                screen.sync(&messages(100, "session-a"), cx)
            })
        });
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();

        let first = cx.update(|cx| first_message(&screen, cx));
        let mut updated = messages(100, "session-a");
        updated[0].content = vec![MessageContent::Text(format!(
            "{} streamed update",
            updated[0].text()
        ))];
        cx.update(|cx| screen.update(cx, |screen, cx| screen.sync(&updated, cx)));
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        assert_eq!(cx.update(|cx| first_message(&screen, cx)), first);
        assert!(
            cx.update(|cx| first.read(cx).message.text())
                .ends_with("streamed update")
        );

        cx.update(|cx| screen.update(cx, |screen, cx| screen.sync(&messages(1, "session-b"), cx)));
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        assert_ne!(cx.update(|cx| first_message(&screen, cx)), first);
    }

    fn first_message(
        screen: &Entity<ChatScreen>,
        cx: &gpui_kit::App,
    ) -> Entity<super::MessageView> {
        screen.read(cx).messages[0].clone()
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
        cx.update(|cx| screen.update(cx, |screen, cx| screen.sync(&messages(60, "session-a"), cx)));
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        assert!(cx.update(|cx| screen.read(cx).scroll.read(cx).is_following_tail()));

        let mut streamed = messages(60, "session-a");
        streamed.last_mut().unwrap().content = vec![MessageContent::Text(format!(
            "{} stream",
            streamed.last().unwrap().text()
        ))];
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
        more.push(Message {
            id: MessageId::new(999),
            role: Role::Assistant,
            content: vec![MessageContent::Text("more output".into())],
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
        let permissions = cx.new(|_| Permissions::new());
        let chat = cx.new(|cx| Chat::new(sessions.clone(), permissions, cx));
        // A session already exists, so sending emits a Prompt immediately.
        sessions.update(cx, |sessions, _| {
            sessions
                .load(SessionId::new("session"))
                .expect("the backend channel is open");
        });
        let request = sessions.read_with(cx, |sessions, _| sessions.pending_request());
        // The load command is not what this test is about.
        let _ = commands.try_recv();
        let notices = sessions.update(cx, |sessions, cx| {
            sessions.receive(
                BackendEvent::Session(SessionEvent::Loaded {
                    request,
                    id: SessionId::new("session"),
                    options: Vec::new(),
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
        let Command::Prompt { session, text, .. } = commands.try_recv().unwrap() else {
            panic!("expected a prompt");
        };
        assert_eq!(session, "session");
        assert_eq!(text, "hello");
        cx.update(|cx| assert_eq!(screen.read(cx).draft(cx), ""));
    }
}

#[cfg(test)]
mod config_tests {
    use crate::chat::Chat;
    use crate::general::acp::{Backend, BackendEvent, Command, SessionEvent};
    use crate::general::permission::Permissions;
    use crate::general::session::Sessions;
    use agent_client_protocol::schema::v1::{
        ConfigOptionUpdate, SessionConfigOption, SessionConfigSelectOption, SessionConfigValueId,
        SessionId, SessionNotification, SessionUpdate,
    };
    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{AppContext, Entity, TestAppContext, WindowOptions};

    fn option(current: &str) -> SessionConfigOption {
        SessionConfigOption::select(
            "thinking",
            "Thinking Effort",
            SessionConfigValueId::new(current),
            vec![
                SessionConfigSelectOption::new("low", "Low"),
                SessionConfigSelectOption::new("medium", "Medium"),
            ],
        )
    }

    /// A screen with one open session carrying `options`.
    struct Fixture {
        sessions: Entity<Sessions>,
        chat: Entity<Chat>,
        screen: Entity<super::ChatScreen>,
        handle: gpui_kit::AnyWindowHandle,
        commands: async_channel::Receiver<Command>,
    }

    fn fixture(cx: &mut TestAppContext, options: Vec<SessionConfigOption>) -> Fixture {
        cx.update(gpui_kit::init);
        let (tx, commands) = async_channel::unbounded();
        let sessions = cx.new(|_| Sessions::new(Backend::from_sender(tx)));
        let permissions = cx.new(|_| Permissions::new());
        let chat = cx.new(|cx| Chat::new(sessions.clone(), permissions, cx));
        let (handle, screen) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| super::ChatScreen::new(chat.clone(), window, cx))
            })
            .unwrap()
        });
        sessions.update(cx, |sessions, _| {
            sessions.load(SessionId::new("session")).unwrap()
        });
        let _ = commands.try_recv();
        let request = cx.update(|cx| sessions.read(cx).pending_request());
        let notices = sessions.update(cx, |sessions, cx| {
            sessions.receive(
                BackendEvent::Session(SessionEvent::Loaded {
                    request,
                    id: SessionId::new("session"),
                    options,
                }),
                cx,
            )
        });
        chat.update(cx, |chat, cx| {
            for notice in notices {
                chat.receive(notice, cx);
            }
        });
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        Fixture {
            sessions,
            chat,
            screen,
            handle,
            commands,
        }
    }

    fn window_find(
        handle: &gpui_kit::AnyWindowHandle,
        cx: &mut TestAppContext,
        id: &str,
    ) -> Option<()> {
        cx.update_window(*handle, |_, window, _| {
            window.try_find(id.to_owned()).map(|_| ())
        })
        .unwrap()
    }

    fn update(fixture: &Fixture, update: SessionUpdate, cx: &mut TestAppContext) {
        fixture.sessions.update(cx, |sessions, cx| {
            sessions.receive(
                BackendEvent::Session(SessionEvent::Update(Box::new(SessionNotification::new(
                    SessionId::new("session"),
                    update,
                )))),
                cx,
            );
        });
        cx.update_window(fixture.handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
    }

    #[gpui_kit::test]
    fn nothing_is_shown_without_options(cx: &mut TestAppContext) {
        let fixture = fixture(cx, Vec::new());
        assert!(window_find(&fixture.handle, cx, "config-thinking").is_none());
    }

    #[gpui_kit::test]
    fn the_composer_changes_an_option_through_the_agent(cx: &mut TestAppContext) {
        let fixture = fixture(cx, vec![option("medium")]);
        assert!(window_find(&fixture.handle, cx, "config-thinking").is_some());

        cx.update_window(fixture.handle, |_, window, cx| {
            window.click("config-thinking", cx);
            window.press("down", cx);
            window.press("enter", cx);
        })
        .unwrap();
        let Command::SetConfigOption {
            session,
            config_id,
            value,
        } = fixture.commands.try_recv().expect("a config change")
        else {
            panic!("expected a config change");
        };
        assert_eq!(session, "session");
        assert_eq!(config_id, "thinking");
        assert_eq!(
            value.as_value_id().map(ToString::to_string),
            Some("low".into())
        );
    }

    #[gpui_kit::test]
    fn a_new_option_value_repaints_without_a_turn_change(cx: &mut TestAppContext) {
        let fixture = fixture(cx, vec![option("medium")]);
        assert_eq!(
            cx.update(|cx| fixture.screen.read(cx).state.config[0].current.clone()),
            "medium"
        );

        // Only the options change; the turn state stays Idle.
        update(
            &fixture,
            SessionUpdate::ConfigOptionUpdate(ConfigOptionUpdate::new(vec![option("low")])),
            cx,
        );
        assert_eq!(
            cx.update(|cx| fixture.screen.read(cx).state.config[0].current.clone()),
            "low"
        );
    }

    #[gpui_kit::test]
    fn a_prompt_waits_for_the_config_answer(cx: &mut TestAppContext) {
        let fixture = fixture(cx, vec![option("medium")]);
        fixture.chat.update(cx, |chat, cx| {
            chat.set_config_choice("thinking".into(), "low".into(), cx)
        });
        assert!(matches!(
            fixture.commands.try_recv().unwrap(),
            Command::SetConfigOption { .. }
        ));

        // In flight: the prompt is not sent.
        fixture.chat.update(cx, |chat, cx| {
            chat.send("hello".into(), cx);
        });
        assert!(fixture.commands.try_recv().is_err());

        // The agent answers, and the prompt goes.
        fixture.sessions.update(cx, |sessions, cx| {
            sessions.receive(
                BackendEvent::Session(SessionEvent::ConfigOptions {
                    id: SessionId::new("session"),
                    options: vec![option("low")],
                }),
                cx,
            );
        });
        fixture.chat.update(cx, |chat, cx| {
            chat.send("hello".into(), cx);
        });
        assert!(matches!(
            fixture.commands.try_recv().unwrap(),
            Command::Prompt { .. }
        ));
    }
}
