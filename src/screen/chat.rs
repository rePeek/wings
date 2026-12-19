use super::message::{self, MessageView};
use crate::agent::{AgentStatus, Message, TranscriptChange};
use crate::chat::ConfigOption;
use crate::chat::{Chat, ChatEffect, ChatEvent};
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
use std::collections::HashMap;
use std::rc::Rc;

/// Business state supplied by Chat; presentation is derived here.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ChatState {
    pub(crate) state: AgentStatus,
    pub(crate) has_session: bool,
    pub(crate) error: Option<SharedString>,
    /// The agent's options as last read. Part of the state so a new value
    /// repaints the composer even when nothing else changed.
    pub(crate) config: Rc<Vec<ConfigOption>>,
    /// A config change is on its way; the composer waits for it.
    pub(crate) configuring: bool,
}

/// Conversation screen: transcript list plus composer. It observes [`Chat`] and
/// follows the snapshot Chat publishes, so a streamed chunk touches one message
/// view.
pub(crate) struct ChatScreen {
    chat: Entity<Chat>,
    input: Entity<TextareaState>,
    messages: Rc<Vec<Entity<MessageView>>>,
    scroll: Entity<MessageScrollerState>,
    state: ChatState,
    _input: Subscription,
    _chat: Subscription,
    _chat_events: Subscription,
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
        // What the agent says about a prompt and about the transcript arrives as
        // events, so a streamed chunk touches one message instead of the history.
        let chat_events = cx.subscribe_in(
            &chat,
            window,
            |this, _, event: &ChatEvent, window, cx| match event {
                ChatEvent::RestoreDraft(text) => this.restore_draft(text.clone(), window, cx),
                ChatEvent::Transcript(change) => this.apply(*change, cx),
            },
        );
        let mut screen = Self {
            chat,
            input,
            messages: Rc::new(Vec::new()),
            scroll: cx.new(|cx| MessageScrollerState::new(0, cx)),
            state: ChatState {
                state: AgentStatus::Idle,
                has_session: false,
                error: None,
                config: Rc::default(),
                configuring: false,
            },
            _input: input_subscription,
            _chat: chat_subscription,
            _chat_events: chat_events,
        };
        // Start in step with the agent the business already holds.
        screen.reload(cx);
        screen.sync_header(cx);
        screen
    }

    /// Keeps the header in step with the chat's snapshot. The transcript is not
    /// touched here: it changes through [`ChatEvent::Transcript`].
    fn sync_from_chat(&mut self, cx: &mut Context<Self>) {
        self.sync_header(cx);
    }

    fn sync_header(&mut self, cx: &mut Context<Self>) {
        let state = {
            let chat = self.chat.read(cx);
            ChatState {
                state: chat.state(),
                has_session: true,
                error: chat.error().map(|error| error.message().to_owned().into()),
                config: chat.config_options(),
                configuring: chat.configuring(),
            }
        };
        self.set_state(state, cx);
    }

    /// Applies what the agent reported, touching the one message it names.
    fn apply(&mut self, change: TranscriptChange, cx: &mut Context<Self>) {
        let index = match change {
            TranscriptChange::Reset => return self.reload(cx),
            TranscriptChange::Appended { index } | TranscriptChange::Updated { index } => index,
        };
        let messages = self.chat.read(cx).messages();
        let Some(message) = messages.get(index) else {
            // The change and the transcript disagree, which is what a lost event
            // leaves behind: read the whole transcript instead of guessing.
            return self.reload(cx);
        };
        if index < self.messages.len() {
            let view = self.messages[index].clone();
            if view.read(cx).message != *message {
                view.update(cx, |view, cx| {
                    view.message = message.clone();
                    cx.notify();
                });
                self.scroll.update(cx, |scroll, cx| {
                    scroll.remeasure_items(index..index + 1, cx)
                });
            }
            return;
        }
        if index > self.messages.len() {
            return self.reload(cx);
        }
        let scroll = self.scroll.downgrade();
        let appended = cx.new(|_| MessageView::new(message.clone(), scroll, index));
        let mut views = self.messages.as_ref().clone();
        views.push(appended);
        self.messages = Rc::new(views);
        self.scroll
            .update(cx, |scroll, cx| scroll.splice(index..index, 1, cx));
        cx.notify();
    }

    /// Replaces the transcript; message views keep their identity by id.
    fn reload(&mut self, cx: &mut Context<Self>) {
        let messages = self.chat.read(cx).messages();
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
            AgentStatus::Loading => Some("Loading the session…"),
            AgentStatus::Executing => Some("Generating…"),
            AgentStatus::Cancelling => Some("Stopping…"),
            AgentStatus::Disconnected => Some("Disconnected · press Enter to reconnect"),
            AgentStatus::Configuring | AgentStatus::Closed => None,
            AgentStatus::Idle => None,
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
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn draft(&self, cx: &App) -> String {
        self.input.read(cx).value().to_string()
    }

    /// How many message views the transcript holds, for tests that check that a
    /// change replaced the conversation instead of appending to it.
    #[cfg(test)]
    pub(crate) fn views(&self) -> usize {
        self.messages.len()
    }

    /// Accepts the draft; Chat clears it once it accepts the prompt.
    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.chat.read(cx).state().is_ready() || self.state.configuring {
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
        let enabled = self.state.state == AgentStatus::Idle && !self.state.configuring;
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
    use super::ChatScreen;
    use crate::agent::schema::SessionId;
    use crate::agent::testing::{Command, SessionEvent, TestClient};
    use crate::agent::{Message, MessageContent, MessageId, ModelConfig, Role};
    use crate::chat::Chat;
    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{AppContext, Entity, TestAppContext, WindowOptions};

    /// A screen showing one empty conversation, and the agent behind it.
    fn screen(
        cx: &mut TestAppContext,
    ) -> (gpui_kit::AnyWindowHandle, Entity<ChatScreen>, TestClient) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            // The agent lives on its own thread; let the test wait for it.
            cx.background_executor().allow_parking();
        });
        let agents = TestClient::start();
        let client = agents.client().clone();
        let chat = cx.new(|cx| Chat::new(client, ModelConfig::default(), cx));
        let (handle, screen) = cx
            .update(|cx| {
                gpui_kit::open_window(WindowOptions::default(), cx, move |window, cx| {
                    cx.new(|cx| ChatScreen::new(chat, window, cx))
                })
            })
            .unwrap();
        (handle, screen, agents)
    }

    fn messages(count: usize, prefix: &str) -> Vec<Message> {
        // Ids must differ per transcript, the way real ones do.
        let base = prefix.bytes().map(u64::from).sum::<u64>() * 1000;
        (0..count)
            .map(|ix| Message {
                id: MessageId::new(base + ix as u64),
                role: Role::Assistant,
                content: vec![MessageContent::Text(format!("{prefix}: Message {ix}"))],
                submission: None,
            })
            .collect()
    }

    fn first_message(screen: &Entity<ChatScreen>, cx: &gpui_kit::App) -> Entity<MessageView> {
        screen.read(cx).messages[0].clone()
    }

    use super::MessageView;

    #[gpui_kit::test]
    fn transcript_updates_keep_message_identity_and_switch_removes_old_messages(
        cx: &mut TestAppContext,
    ) {
        let (handle, screen, _agents) = screen(cx);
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

    #[gpui_kit::test]
    fn streaming_follows_only_when_the_reader_is_at_the_tail(cx: &mut TestAppContext) {
        let (handle, screen, _agents) = screen(cx);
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
            submission: None,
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
    fn a_streamed_chunk_touches_one_message(cx: &mut TestAppContext) {
        let (handle, screen, agents) = screen(cx);

        // Send through the chat, the way the composer does.
        cx.update(|cx| {
            screen.read(cx).chat.clone().update(cx, |chat, cx| {
                chat.send("hello".to_owned(), cx);
            });
        });
        // A blank conversation creates its agent first, then sends the prompt.
        let next = |cx: &mut TestAppContext| -> Command {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            loop {
                cx.run_until_parked();
                if let Ok(command) = agents.commands().try_recv() {
                    return command;
                }
                assert!(std::time::Instant::now() < deadline, "no command");
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        };
        assert!(matches!(next(cx), Command::New { .. }));
        agents.feed_blocking(crate::agent::testing::BackendEvent::Session(
            SessionEvent::Created {
                id: SessionId::new("stream-session"),
                options: Vec::new(),
            },
        ));
        let session = SessionId::new("stream-session");
        assert!(matches!(next(cx), Command::Prompt { .. }));

        // The answer streams in two chunks; both extend the one message.
        for text in ["first", " answer"] {
            feed(&agents, chunk(&session, text));
        }
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        let views = cx.update(|cx| screen.read(cx).messages.len());
        assert_eq!(views, 2, "one view for the prompt and one for the answer");
    }

    fn feed(agents: &TestClient, event: crate::agent::testing::SessionEvent) {
        agents.feed_blocking(crate::agent::testing::BackendEvent::Session(event));
    }

    fn chunk(session: &SessionId, text: &str) -> crate::agent::testing::SessionEvent {
        crate::agent::testing::SessionEvent::Update(Box::new(
            agent_client_protocol::v1::schema::SessionNotification::new(
                agent_client_protocol::v1::schema::SessionId::new(session.to_string()),
                agent_client_protocol::v1::schema::SessionUpdate::AgentMessageChunk(
                    agent_client_protocol::v1::schema::ContentChunk::new(text.to_owned().into()),
                ),
            ),
        ))
    }
}
