use super::chat::ChatScreen;
use super::permission::{PermissionDialog, PermissionEvent};
use super::picker::{PickerEvent, SessionPicker};
use super::settings::SettingsScreen;
use crate::chat::Chat;
use crate::chat::schema::{ListSessionsRequest, PermissionOptionId, SessionInfo};
use crate::chat::{AcpConnection, ModelConfig, PermissionId, PermissionView};
use crate::config::Config;
use crate::keys::{Dismiss, NewSession, OpenSessions, OpenSettings};
use gpui_kit::{component::WindowExt, *};

/// Root of the application: assembles the chat and owns the overlay lifecycles.
///
/// The agent side is not built or routed here: the client is started once by the
/// application and the screen only reads what it publishes.
pub(crate) struct MainScreen {
    client: AcpConnection,
    config: Entity<Config>,
    chat: Entity<Chat>,
    chat_screen: Entity<ChatScreen>,
    settings: Option<Entity<SettingsScreen>>,
    permission: Option<Entity<PermissionDialog>>,
    /// The request the open dialog belongs to, so a stale answer is ignored.
    permission_id: Option<PermissionId>,
    permission_resolving: bool,
    permission_subscription: Option<Subscription>,
    picker: Option<Entity<SessionPicker>>,
    picker_subscription: Option<Subscription>,
    stored: Vec<SessionInfo>,
    stored_cursor: Option<String>,
    /// The page request in flight, and the generation it belongs to. Replacing
    /// either one drops the task, so a late answer cannot touch a newer picker.
    listing: Option<Task<()>>,
    listing_generation: u64,
    _permissions: Subscription,
    _quit: Subscription,
}

impl MainScreen {
    pub(crate) fn new(
        client: AcpConnection,
        quit: Subscription,
        config: Entity<Config>,
        model: ModelConfig,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // Appearance is applied before anything draws, then remembered.
        config.update(cx, |config, cx| config.apply(window, cx));

        let chat = cx.new(|cx| Chat::new(client.clone(), model, cx));
        let chat_screen = cx.new(|cx| ChatScreen::new(chat.clone(), window, cx));

        let permission_listener = cx.observe_in(&chat, window, |screen, _, window, cx| {
            screen.sync_permission(window, cx);
        });

        Self {
            client,
            config,
            chat,
            chat_screen,
            settings: None,
            permission: None,
            permission_id: None,
            permission_resolving: false,
            permission_subscription: None,
            picker: None,
            picker_subscription: None,
            stored: Vec::new(),
            stored_cursor: None,
            listing: None,
            listing_generation: 0,
            _permissions: permission_listener,
            _quit: quit,
        }
    }

    /// Keeps the permission dialog showing the request that is actually active:
    /// a promoted request replaces the old dialog instead of reusing it.
    fn sync_permission(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let permission = self.chat.read(cx).permission();
        if permission.as_ref().map(|request| request.id) == self.permission_id {
            return;
        }
        self.close_permission(window, cx);
        if let Some(permission) = permission {
            self.show_permission(permission, window, cx);
        }
    }

    fn show_permission(
        &mut self,
        permission: PermissionView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let request_id = permission.id;
        self.close_picker(window, cx);
        self.close_settings(window, cx);
        let description = permission
            .request
            .tool_call
            .fields
            .title
            .clone()
            .or_else(|| {
                permission
                    .request
                    .tool_call
                    .fields
                    .kind
                    .map(|kind| format!("{kind:?}"))
            })
            .unwrap_or_else(|| "The agent needs permission".to_owned());
        let options = permission
            .request
            .options
            .iter()
            .map(|option| (option.option_id.to_string(), option.name.clone()))
            .collect();
        let dialog = cx.new(|_| PermissionDialog::new(description.into(), options));
        self.permission_subscription =
            Some(
                cx.subscribe_in(&dialog, window, move |this, _, event, _, cx| {
                    let selection = match event {
                        PermissionEvent::Select(id) => Some(PermissionOptionId::new(id.clone())),
                        PermissionEvent::Cancel => None,
                    };
                    this.resolve_permission(request_id, selection, cx);
                }),
            );
        let weak = cx.entity().downgrade();
        PermissionDialog::open(dialog.clone(), window, cx, move |_, cx| {
            if let Some(owner) = weak.upgrade() {
                owner.update(cx, |this, cx| this.resolve_permission(request_id, None, cx));
            }
        });
        self.permission_id = Some(request_id);
        self.permission = Some(dialog);
    }

    fn close_permission(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.permission_id = None;
        self.permission_resolving = false;
        if self.permission.take().is_some() {
            self.permission_subscription = None;
            window.close_dialog(cx);
        }
    }

    /// Answers the request the dialog was opened for. A dialog that outlived its
    /// request names an id that is no longer the one on screen, and does nothing.
    fn resolve_permission(
        &mut self,
        request: PermissionId,
        selection: Option<PermissionOptionId>,
        cx: &mut Context<Self>,
    ) {
        if self.permission_id != Some(request) || self.permission_resolving {
            return;
        }
        self.permission_resolving = true;
        let resolved = self.chat.update(cx, |chat, cx| {
            chat.resolve_permission(request, selection, cx)
        });
        if !resolved {
            self.permission_resolving = false;
        }
    }

    /// Lists the sessions Goose has stored and shows them. The dialog opens right
    /// away so the request is visible even before the answer arrives.
    fn open_sessions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.picker.is_some() || self.permission.is_some() {
            return;
        }
        self.close_settings(window, cx);
        let picker = cx.new(|cx| SessionPicker::new(self.stored.clone(), window, cx));
        self.picker_subscription =
            Some(
                cx.subscribe_in(&picker, window, |this, _, event, window, cx| match event {
                    PickerEvent::Open(id) => this.open_stored(id.clone(), window, cx),
                    PickerEvent::New => {
                        this.close_picker(window, cx);
                        this.new_session(window, cx);
                    }
                    PickerEvent::LoadMore => {
                        this.fetch_sessions(this.stored_cursor.clone(), window, cx)
                    }
                }),
            );
        let weak = cx.entity().downgrade();
        SessionPicker::open(picker.clone(), window, cx, move |window, cx| {
            if let Some(owner) = weak.upgrade() {
                owner.update(cx, |this, cx| this.close_picker(window, cx));
            }
        });
        self.picker = Some(picker);
        self.fetch_sessions(None, window, cx);
        cx.notify();
    }

    /// Asks for one page of the catalog. `cursor` names the page after the ones
    /// already shown; `None` starts over from the first page. A newer request
    /// cancels the one in flight, and its generation guards the answer anyway.
    fn fetch_sessions(
        &mut self,
        cursor: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let first_page = cursor.is_none();
        if first_page {
            self.stored.clear();
            self.stored_cursor = None;
        }
        self.listing_generation += 1;
        let generation = self.listing_generation;
        if let Some(picker) = self.picker.clone() {
            picker.update(cx, |picker, cx| {
                if first_page {
                    picker.set_loading(true, cx);
                } else {
                    picker.set_loading_more(true, cx);
                }
            });
        }
        let client = self.client.clone();
        let request = ListSessionsRequest::new()
            .cwd(std::env::current_dir().ok())
            .cursor(cursor.clone());
        let spawned = cx.spawn_in(window, async move |screen, cx| {
            let page = client.list_sessions(request).await;
            let _ = screen.update_in(cx, |screen, _, cx| {
                if screen.listing_generation != generation {
                    return;
                }
                screen.apply_listing(page, first_page, cx);
            });
        });
        self.listing = Some(spawned);
    }

    fn apply_listing(
        &mut self,
        page: Result<crate::chat::schema::ListSessionsResponse, crate::chat::AgentError>,
        first_page: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(picker) = self.picker.clone() else {
            return;
        };
        match page {
            Ok(page) => {
                for session in page.sessions {
                    if first_page
                        || !self
                            .stored
                            .iter()
                            .any(|had| had.session_id == session.session_id)
                    {
                        self.stored.push(session);
                    }
                }
                self.stored_cursor = page.next_cursor.clone();
                let stored = self.stored.clone();
                picker.update(cx, |picker, cx| picker.show(stored, page.next_cursor, cx));
            }
            Err(error) => {
                let message = error.message().to_owned();
                picker.update(cx, |picker, cx| picker.set_error(message, cx));
            }
        }
        cx.notify();
    }

    fn open_stored(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        if !self.chat.read(cx).state().is_ready() {
            if let Some(picker) = self.picker.clone() {
                picker.update(cx, |picker, cx| {
                    picker.set_error(
                        "Finish the running turn before switching sessions.".into(),
                        cx,
                    )
                });
            }
            return;
        }
        self.close_picker(window, cx);
        self.chat
            .update(cx, |chat, cx| chat.load_conversation(id, cx));
    }

    fn close_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.listing = None;
        self.listing_generation += 1;
        if self.picker.take().is_some() {
            self.picker_subscription = None;
            window.close_dialog(cx);
        }
    }

    fn new_session(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.settings.is_some() {
            return;
        }
        self.chat.update(cx, |chat, cx| chat.new_conversation(cx));
    }

    fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Chat clears this session's permission requests, so Escape and the
        // composer's Stop do exactly the same thing.
        self.chat.update(cx, |chat, cx| chat.cancel(cx));
        self.sync_permission(window, cx);
    }

    fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Keep one application overlay active; permission requests take priority.
        if !self.chat.read(cx).state().is_ready()
            || self.settings.is_some()
            || self.permission.is_some()
        {
            return;
        }

        let config = self.config.clone();
        let settings = cx.new(|cx| SettingsScreen::new(config, cx));
        let weak = cx.entity().downgrade();
        SettingsScreen::open(settings.clone(), window, cx, move |_, cx| {
            if let Some(owner) = weak.upgrade() {
                owner.update(cx, |this, cx| {
                    this.settings = None;
                    cx.notify();
                });
            }
        });
        self.settings = Some(settings);
        cx.notify();
    }

    fn close_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings.take().is_some() {
            window.close_dialog(cx);
            cx.notify();
        }
    }

    fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The topmost overlay owns Escape; dismissing it never cancels the turn.
        if let Some(request) = self.permission_id {
            self.resolve_permission(request, None, cx);
            return;
        }
        if self.picker.is_some() {
            self.close_picker(window, cx);
            return;
        }
        if self.settings.is_some() {
            self.close_settings(window, cx);
            return;
        }
        self.cancel(window, cx);
    }
}

impl Render for MainScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .key_context("WingsApp")
            .size_full()
            .on_action(cx.listener(|this, _: &Dismiss, window, cx| this.dismiss(window, cx)))
            .on_action(cx.listener(|this, _: &NewSession, window, cx| this.new_session(window, cx)))
            .on_action(
                cx.listener(|this, _: &OpenSettings, window, cx| this.open_settings(window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &OpenSessions, window, cx| this.open_sessions(window, cx)),
            )
            .child(self.chat_screen.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::MainScreen;
    use crate::chat::schema::{ListSessionsResponse, SessionId, SessionInfo};
    use crate::chat::testing::{BackendEvent, Command, ConnectionEvent, SessionEvent, TestClient};
    use crate::chat::{AgentStatus, Message, ModelConfig};
    use crate::config::Config;
    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{AnyWindowHandle, AppContext, Entity, TestAppContext, WindowOptions};
    use std::time::{Duration, Instant};

    const SESSION: &str = "session";

    struct Harness {
        handle: AnyWindowHandle,
        app: Entity<MainScreen>,
        agents: TestClient,
    }

    fn open(cx: &mut TestAppContext) -> Harness {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::keys::bind_keys(cx);
            // The agent runtime is its own thread; let the test wait for it.
            cx.background_executor().allow_parking();
        });
        let agents = TestClient::start();
        let client = agents.client().clone();
        let (handle, app) = cx
            .update(|cx| {
                gpui_kit::open_window(WindowOptions::default(), cx, move |window, cx| {
                    let config = cx.new(|_| {
                        Config::with_path(std::env::temp_dir().join("wings-main-test.json"))
                    });
                    let quit = cx.on_app_quit(|_| async {});
                    cx.new(|cx| {
                        MainScreen::new(client, quit, config, ModelConfig::default(), window, cx)
                    })
                })
            })
            .unwrap();
        Harness {
            handle,
            app,
            agents,
        }
    }

    impl Harness {
        /// Runs the window's tasks until `done` holds, so a spawned future that
        /// waits on the agent runtime gets its turn.
        fn wait(&self, cx: &mut TestAppContext, mut done: impl FnMut(&mut TestAppContext) -> bool) {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                cx.run_until_parked();
                if done(cx) {
                    return;
                }
                assert!(Instant::now() < deadline, "the window did not settle");
                std::thread::sleep(Duration::from_millis(2));
            }
        }

        fn send(&self, event: BackendEvent, cx: &mut TestAppContext) {
            self.agents.feed_blocking(event);
            self.wait(cx, |_| true);
        }

        fn state(&self, cx: &mut TestAppContext) -> AgentStatus {
            self.wait(cx, |_| true);
            cx.update(|cx| self.app.read(cx).chat.read(cx).state())
        }

        fn messages(&self, cx: &mut TestAppContext) -> Vec<Message> {
            self.wait(cx, |_| true);
            cx.update(|cx| {
                self.app
                    .read(cx)
                    .chat
                    .read(cx)
                    .messages()
                    .iter()
                    .map(|message| (**message).clone())
                    .collect()
            })
        }

        fn session_id(&self, cx: &mut TestAppContext) -> Option<String> {
            self.wait(cx, |_| true);
            cx.update(|cx| {
                self.app
                    .read(cx)
                    .chat
                    .read(cx)
                    .id()
                    .map(|id| id.to_string())
            })
        }

        fn draft(&self, cx: &mut TestAppContext) -> String {
            cx.update(|cx| self.app.read(cx).chat_screen.read(cx).draft(cx))
        }

        fn type_and_send(&self, cx: &mut TestAppContext, text: &str) {
            cx.update_window(self.handle, |_, window, cx| {
                window.render_frame(cx);
                window.input(text, cx);
                window.press("enter", cx);
            })
            .unwrap();
        }

        fn wait_for_draft(&self, cx: &mut TestAppContext, text: &str) {
            self.wait(cx, |cx| self.draft(cx) == text);
        }

        fn wait_messages(&self, cx: &mut TestAppContext, count: usize) {
            self.wait(cx, |cx| {
                cx.update(|cx| self.app.read(cx).chat.read(cx).messages().len()) == count
            });
        }

        /// The next command the runtime sent, pumping the window until it is there.
        fn next(&self, cx: &mut TestAppContext) -> Command {
            loop {
                let command = self.next_raw(cx);
                if !matches!(command, Command::Close(_)) {
                    return command;
                }
            }
        }

        fn next_raw(&self, cx: &mut TestAppContext) -> Command {
            self.wait(cx, |_| !self.agents.commands().is_empty());
            self.agents.next_blocking()
        }

        fn no_commands(&self) -> bool {
            loop {
                match self.agents.commands().try_recv() {
                    Ok(Command::Close(_)) => continue,
                    Ok(_) => return false,
                    Err(_) => return true,
                }
            }
        }

        fn wait_for_status(&self, cx: &mut TestAppContext, status: AgentStatus) {
            self.wait(cx, |cx| {
                cx.update(|cx| self.app.read(cx).chat.read(cx).state()) == status
            });
        }

        fn load(&self, id: &str, cx: &mut TestAppContext) {
            let chat = cx.update(|cx| self.app.read(cx).chat.clone());
            chat.update(cx, |chat, cx| chat.load_conversation(id.to_owned(), cx));
            self.wait(cx, |cx| {
                cx.update(|cx| self.app.read(cx).chat.read(cx).state()) == AgentStatus::Loading
            });
            let Command::Load { .. } = self.next(cx) else {
                panic!("expected a load request");
            };
        }

        fn open_session(&self, id: &str, cx: &mut TestAppContext) {
            self.load(id, cx);
            self.send(
                BackendEvent::Session(SessionEvent::Loaded {
                    id: SessionId::new(id.to_owned()),
                    options: Vec::new(),
                }),
                cx,
            );
            self.wait_for_status(cx, AgentStatus::Idle);
        }

        fn open_sessions(&self, cx: &mut TestAppContext) {
            cx.update_window(self.handle, |_, window, cx| {
                window.dispatch_action(Box::new(crate::keys::OpenSessions), cx);
                window.render_frame(cx);
            })
            .unwrap();
            self.wait(cx, |cx| cx.update(|cx| self.app.read(cx).picker.is_some()));
        }
    }

    fn history(session: &str, text: &str) -> BackendEvent {
        BackendEvent::Session(SessionEvent::Update(Box::new(
            agent_client_protocol::v1::schema::SessionNotification::new(
                agent_client_protocol::v1::schema::SessionId::new(session.to_owned()),
                agent_client_protocol::v1::schema::SessionUpdate::AgentMessageChunk(
                    agent_client_protocol::v1::schema::ContentChunk::new(text.to_owned().into()),
                ),
            ),
        )))
    }

    fn prompt_text(content: &[crate::chat::schema::ContentBlock]) -> String {
        crate::chat::testing::prompt_text(content)
    }

    #[gpui_kit::test]
    fn wings_starts_without_touching_the_agent(cx: &mut TestAppContext) {
        let harness = open(cx);
        cx.update_window(harness.handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        assert_eq!(harness.state(cx), AgentStatus::Idle);
        assert!(harness.no_commands());
        assert_eq!(harness.session_id(cx), None);
    }

    #[gpui_kit::test]
    fn a_new_conversation_stays_blank_until_the_first_prompt(cx: &mut TestAppContext) {
        let harness = open(cx);
        cx.update_window(harness.handle, |_, window, cx| {
            window.dispatch_action(Box::new(crate::keys::NewSession), cx);
        })
        .unwrap();
        assert_eq!(harness.state(cx), AgentStatus::Idle);
        assert!(harness.no_commands());
        assert_eq!(harness.session_id(cx), None);

        harness.type_and_send(cx, "fresh topic");
        let Command::New { .. } = harness.next(cx) else {
            panic!("the new conversation creates its agent on the first prompt");
        };
        harness.send(
            BackendEvent::Session(SessionEvent::Created {
                id: SessionId::new("fresh-session"),
                options: Vec::new(),
            }),
            cx,
        );
        harness.wait_for_status(cx, AgentStatus::Executing);
        let Command::Prompt { session, content } = harness.next(cx) else {
            panic!("expected a prompt after creating the session");
        };
        assert_eq!(session, SessionId::new("fresh-session"));
        assert_eq!(prompt_text(&content), "fresh topic");
        harness.send(
            BackendEvent::Session(SessionEvent::Finished {
                id: session,
                result: Ok(agent_client_protocol::v1::schema::PromptResponse::new(
                    agent_client_protocol::v1::schema::StopReason::EndTurn,
                )),
            }),
            cx,
        );
        harness.wait_for_status(cx, AgentStatus::Idle);
    }

    #[gpui_kit::test]
    fn the_initial_session_answers_the_first_message(cx: &mut TestAppContext) {
        let harness = open(cx);
        harness.type_and_send(cx, "hello");
        let Command::New { .. } = harness.next(cx) else {
            panic!("the first prompt creates the agent");
        };
        harness.send(
            BackendEvent::Session(SessionEvent::Created {
                id: SessionId::new("session-1"),
                options: Vec::new(),
            }),
            cx,
        );
        harness.wait_for_status(cx, AgentStatus::Executing);
        let Command::Prompt { session, content } = harness.next(cx) else {
            panic!("expected a prompt");
        };
        assert_eq!(session, SessionId::new("session-1"));
        assert_eq!(prompt_text(&content), "hello");
        assert_eq!(harness.draft(cx), "");
        harness.send(
            BackendEvent::Session(SessionEvent::Finished {
                id: session,
                result: Ok(agent_client_protocol::v1::schema::PromptResponse::new(
                    agent_client_protocol::v1::schema::StopReason::EndTurn,
                )),
            }),
            cx,
        );
        harness.wait_for_status(cx, AgentStatus::Idle);
    }

    #[gpui_kit::test]
    fn a_message_after_a_dropped_connection_resumes_the_session(cx: &mut TestAppContext) {
        let harness = open(cx);
        harness.open_session(SESSION, cx);

        harness.send(BackendEvent::Connection(ConnectionEvent::Disconnected), cx);
        harness.wait_for_status(cx, AgentStatus::Disconnected);

        harness.type_and_send(cx, "again");
        harness.wait_for_status(cx, AgentStatus::Loading);
        let Command::Resume { session: id, .. } = harness.next(cx) else {
            panic!("expected a resume request");
        };
        assert_eq!(id, SessionId::new(SESSION));
        harness.send(
            BackendEvent::Session(SessionEvent::Resumed {
                id: SessionId::new(SESSION),
                options: Vec::new(),
            }),
            cx,
        );
        harness.wait_for_status(cx, AgentStatus::Executing);
        let Command::Prompt { session, content } = harness.next(cx) else {
            panic!("expected a prompt");
        };
        assert_eq!(session, SessionId::new(SESSION));
        assert_eq!(prompt_text(&content), "again");
    }

    #[gpui_kit::test]
    fn a_failed_resume_returns_the_draft_and_never_sends_it_elsewhere(cx: &mut TestAppContext) {
        let harness = open(cx);
        harness.open_session(SESSION, cx);
        harness.send(BackendEvent::Connection(ConnectionEvent::Disconnected), cx);
        harness.wait_for_status(cx, AgentStatus::Disconnected);
        harness.type_and_send(cx, "keep me");

        let Command::Resume { session: id, .. } = harness.next(cx) else {
            panic!("expected a resume request");
        };
        assert_eq!(id, SessionId::new(SESSION));
        harness.send(
            BackendEvent::Session(SessionEvent::ResumeFailed {
                id: SessionId::new(SESSION),
                message: "reload failed".into(),
            }),
            cx,
        );
        harness.wait_for_draft(cx, "keep me");

        // A new conversation starts empty without touching the agent.
        cx.update_window(harness.handle, |_, window, cx| {
            window.dispatch_action(Box::new(crate::keys::NewSession), cx);
        })
        .unwrap();
        assert!(harness.no_commands());
        harness.wait_for_status(cx, AgentStatus::Idle);
        assert_eq!(harness.session_id(cx), None);
        assert_eq!(harness.draft(cx), "keep me");
    }

    #[gpui_kit::test]
    fn running_turn_keeps_the_input_until_it_finishes(cx: &mut TestAppContext) {
        let harness = open(cx);
        harness.open_session(SESSION, cx);
        harness.type_and_send(cx, "first");
        harness.wait_for_status(cx, AgentStatus::Executing);
        let Command::Prompt { .. } = harness.next(cx) else {
            panic!("expected a prompt");
        };

        harness.type_and_send(cx, "second");
        cx.update_window(harness.handle, |_, window, cx| {
            window.dispatch_action(Box::new(crate::keys::NewSession), cx);
        })
        .unwrap();
        assert!(harness.no_commands());

        harness.send(
            BackendEvent::Session(SessionEvent::Finished {
                id: SessionId::new(SESSION),
                result: Ok(agent_client_protocol::v1::schema::PromptResponse::new(
                    agent_client_protocol::v1::schema::StopReason::EndTurn,
                )),
            }),
            cx,
        );
        harness.wait_for_status(cx, AgentStatus::Idle);
        cx.update_window(harness.handle, |_, window, cx| {
            window.render_frame(cx);
            window.press("enter", cx);
        })
        .unwrap();
        harness.wait_for_status(cx, AgentStatus::Executing);
        let Command::Prompt { session, content } = harness.next(cx) else {
            panic!("expected a prompt");
        };
        assert_eq!(session, SessionId::new(SESSION));
        assert_eq!(prompt_text(&content), "second");
    }

    #[gpui_kit::test]
    fn stop_cancels_the_running_turn(cx: &mut TestAppContext) {
        let harness = open(cx);
        harness.open_session(SESSION, cx);
        harness.type_and_send(cx, "hello");
        harness.wait_for_status(cx, AgentStatus::Executing);
        assert!(matches!(harness.next(cx), Command::Prompt { .. }));
        cx.update_window(harness.handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("submit", cx);
        })
        .unwrap();
        assert_eq!(harness.next(cx), Command::Cancel(SESSION.into()));
    }

    #[gpui_kit::test]
    fn a_new_conversation_dismisses_a_pending_creation(cx: &mut TestAppContext) {
        let harness = open(cx);
        harness.type_and_send(cx, "first");
        let Command::New { .. } = harness.next(cx) else {
            panic!("expected a new session request");
        };
        harness.wait_for_status(cx, AgentStatus::Loading);
        cx.update_window(harness.handle, |_, window, cx| {
            window.dispatch_action(Box::new(crate::keys::NewSession), cx);
        })
        .unwrap();
        harness.send(
            BackendEvent::Session(SessionEvent::Created {
                id: SessionId::new("stale-session"),
                options: Vec::new(),
            }),
            cx,
        );
        assert_eq!(harness.state(cx), AgentStatus::Idle);
        assert_eq!(harness.session_id(cx), None);
        assert!(harness.messages(cx).is_empty());
        assert!(harness.no_commands());
    }

    #[gpui_kit::test]
    fn reopening_the_current_session_does_not_close_it(cx: &mut TestAppContext) {
        let harness = open(cx);
        harness.open_session(SESSION, cx);
        let chat = cx.update(|cx| harness.app.read(cx).chat.clone());
        chat.update(cx, |chat, cx| {
            chat.load_conversation(SESSION.to_owned(), cx);
        });
        harness.wait_for_status(cx, AgentStatus::Loading);
        let Command::Load { .. } = harness.next_raw(cx) else {
            panic!("expected a load request");
        };
        harness.send(
            BackendEvent::Session(SessionEvent::Loaded {
                id: SessionId::new(SESSION),
                options: Vec::new(),
            }),
            cx,
        );
        harness.wait_for_status(cx, AgentStatus::Idle);
        assert!(
            harness.agents.commands().try_recv().is_err(),
            "reopening the same session must not close it"
        );
    }

    #[gpui_kit::test]
    fn cancel_answers_a_pending_permission(cx: &mut TestAppContext) {
        let harness = open(cx);
        harness.open_session(SESSION, cx);
        harness.type_and_send(cx, "hello");
        harness.wait_for_status(cx, AgentStatus::Executing);
        assert!(matches!(harness.next(cx), Command::Prompt { .. }));
        let (permission, mut reply) = crate::chat::testing::fixtures::permission(SESSION);
        harness.send(BackendEvent::Permission(Box::new(permission)), cx);
        harness.wait(cx, |cx| {
            cx.update(|cx| harness.app.read(cx).permission.is_some())
        });

        let chat = cx.update(|cx| harness.app.read(cx).chat.clone());
        chat.update(cx, |chat, cx| chat.cancel(cx));
        assert_eq!(harness.next(cx), Command::Cancel(SESSION.into()));
        reply.assert_cancelled();
        harness.wait(cx, |cx| {
            cx.update(|cx| {
                harness.app.read(cx).chat.read(cx).permission().is_none()
                    && harness.app.read(cx).permission.is_none()
            })
        });
    }

    #[gpui_kit::test]
    fn choosing_a_permission_answers_with_its_option_id(cx: &mut TestAppContext) {
        let harness = open(cx);
        harness.open_session(SESSION, cx);
        let (permission, mut reply) = crate::chat::testing::fixtures::permission(SESSION);
        harness.send(BackendEvent::Permission(Box::new(permission)), cx);
        harness.wait(cx, |cx| {
            cx.update(|cx| harness.app.read(cx).permission.is_some())
        });
        cx.update_window(harness.handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("permission-allow", cx);
        })
        .unwrap();
        harness.wait(cx, |cx| {
            cx.update(|cx| harness.app.read(cx).permission.is_none())
        });
        reply.assert_selected("allow");
        assert!(harness.no_commands());
    }

    #[gpui_kit::test]
    fn permission_for_another_session_is_declined(cx: &mut TestAppContext) {
        let harness = open(cx);
        harness.open_session(SESSION, cx);
        let (permission, mut reply) = crate::chat::testing::fixtures::permission("other-session");
        harness.send(BackendEvent::Permission(Box::new(permission)), cx);
        reply.assert_cancelled();
        assert!(harness.no_commands());
        assert!(cx.update(|cx| harness.app.read(cx).permission.is_none()));
    }

    #[gpui_kit::test]
    fn a_failed_load_keeps_the_current_conversation(cx: &mut TestAppContext) {
        let harness = open(cx);
        harness.open_session(SESSION, cx);
        harness.send(history(SESSION, "current answer"), cx);
        harness.wait_messages(cx, 1);

        harness.load("session-b", cx);
        harness.send(history("session-b", "stale history"), cx);
        harness.send(
            BackendEvent::Session(SessionEvent::LoadFailed {
                id: SessionId::new("session-b"),
                message: "load failed".into(),
            }),
            cx,
        );
        harness.wait_for_status(cx, AgentStatus::Idle);
        let messages = harness.messages(cx);
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].text(), "current answer");
        assert_eq!(harness.session_id(cx), Some(SESSION.to_owned()));
    }

    #[gpui_kit::test]
    fn a_successful_load_commits_the_streamed_history(cx: &mut TestAppContext) {
        let harness = open(cx);
        harness.open_session(SESSION, cx);
        harness.send(history(SESSION, "current answer"), cx);

        harness.load("session-b", cx);
        harness.send(history("session-b", "loaded history"), cx);
        harness.send(
            BackendEvent::Session(SessionEvent::Loaded {
                id: SessionId::new("session-b"),
                options: Vec::new(),
            }),
            cx,
        );
        harness.wait_for_status(cx, AgentStatus::Idle);
        harness.wait_messages(cx, 1);
        let messages = harness.messages(cx);
        assert_eq!(messages[0].text(), "loaded history");
        // The screen replaced the previous conversation instead of keeping it.
        harness.wait(cx, |cx| {
            cx.update(|cx| harness.app.read(cx).chat_screen.read(cx).views() == 1)
        });
        assert_eq!(harness.session_id(cx), Some("session-b".to_owned()));
    }

    #[gpui_kit::test]
    fn escape_closes_an_overlay_without_cancelling_the_turn(cx: &mut TestAppContext) {
        let harness = open(cx);
        harness.open_session(SESSION, cx);
        harness.type_and_send(cx, "hello");
        harness.wait_for_status(cx, AgentStatus::Executing);
        assert!(matches!(harness.next(cx), Command::Prompt { .. }));

        cx.update_window(harness.handle, |_, window, cx| {
            window.render_frame(cx);
            window.dispatch_action(Box::new(crate::keys::OpenSessions), cx);
            window.render_frame(cx);
        })
        .unwrap();
        harness.wait(cx, |cx| {
            cx.update(|cx| harness.app.read(cx).picker.is_some())
        });
        assert!(matches!(harness.next(cx), Command::List(_)));

        cx.update_window(harness.handle, |_, window, cx| {
            window.press("escape", cx);
        })
        .unwrap();
        harness.wait(cx, |cx| {
            cx.update(|cx| harness.app.read(cx).picker.is_none())
        });
        assert_eq!(harness.state(cx), AgentStatus::Executing);
        assert!(harness.no_commands());
    }

    #[gpui_kit::test]
    fn the_picker_lists_one_page_and_can_ask_for_more(cx: &mut TestAppContext) {
        let harness = open(cx);
        harness.open_sessions(cx);
        assert!(matches!(harness.next(cx), Command::List(_)));

        harness.send(
            BackendEvent::Session(SessionEvent::Listed(
                ListSessionsResponse::new(vec![SessionInfo::new(
                    SessionId::new("first-page"),
                    std::path::PathBuf::from("/"),
                )])
                .next_cursor(Some("page-2".into())),
            )),
            cx,
        );
        harness.wait(cx, |cx| {
            cx.update(|cx| {
                let app = harness.app.read(cx);
                app.stored.len() == 1 && app.stored_cursor.as_deref() == Some("page-2")
            })
        });
        cx.update_window(harness.handle, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("session-first-page").is_some());
            window.click("session-more", cx);
        })
        .unwrap();

        let Command::List(query) = harness.next(cx) else {
            panic!("expected a filtered page request");
        };
        assert_eq!(query.cursor.as_deref(), Some("page-2"));
        harness.send(
            BackendEvent::Session(SessionEvent::Listed(
                ListSessionsResponse::new(vec![SessionInfo::new(
                    SessionId::new("second-page"),
                    std::path::PathBuf::from("/"),
                )])
                .next_cursor(None),
            )),
            cx,
        );
        harness.wait(cx, |cx| {
            cx.update(|cx| harness.app.read(cx).stored.len() == 2)
        });
        cx.update_window(harness.handle, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("session-first-page").is_some());
            assert!(window.try_find("session-second-page").is_some());
            assert!(
                window.try_find("session-more").is_none(),
                "no cursor, no more pages"
            );
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_failed_page_is_shown_and_can_be_asked_for_again(cx: &mut TestAppContext) {
        let harness = open(cx);
        harness.open_sessions(cx);
        assert!(matches!(harness.next(cx), Command::List(_)));
        harness.send(
            BackendEvent::Session(SessionEvent::Listed(
                ListSessionsResponse::new(vec![SessionInfo::new(
                    SessionId::new("first-page"),
                    std::path::PathBuf::from("/"),
                )])
                .next_cursor(Some("page-2".into())),
            )),
            cx,
        );
        harness.wait(cx, |cx| {
            cx.update(|cx| harness.app.read(cx).stored.len() == 1)
        });

        cx.update_window(harness.handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("session-more", cx);
        })
        .unwrap();
        let Command::List(query) = harness.next(cx) else {
            panic!("expected a second page request");
        };
        assert_eq!(query.cursor.as_deref(), Some("page-2"));
        harness.send(
            BackendEvent::Session(SessionEvent::ListFailed {
                message: "the catalog is unavailable".into(),
            }),
            cx,
        );
        harness.wait(cx, |cx| {
            cx.update(|cx| {
                harness
                    .app
                    .read(cx)
                    .picker
                    .as_ref()
                    .is_some_and(|picker| picker.read(cx).error().is_some())
            })
        });
        assert!(
            !cx.update(|cx| {
                harness
                    .app
                    .read(cx)
                    .picker
                    .as_ref()
                    .is_some_and(|picker| picker.read(cx).is_loading_more())
            }),
            "a failed page stops the loading state"
        );
        let shown = cx.update(|cx| {
            harness
                .app
                .read(cx)
                .picker
                .as_ref()
                .and_then(|picker| picker.read(cx).error().map(str::to_owned))
        });
        assert!(
            shown
                .as_deref()
                .is_some_and(|message| message.contains("the catalog is unavailable")),
            "the failure is shown: {shown:?}"
        );
        cx.update_window(harness.handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("session-more", cx);
        })
        .unwrap();

        let Command::List(query) = harness.next(cx) else {
            panic!("the failed page can be asked for again");
        };
        assert_eq!(query.cursor.as_deref(), Some("page-2"));
        harness.send(
            BackendEvent::Session(SessionEvent::Listed(
                ListSessionsResponse::new(vec![
                    SessionInfo::new(SessionId::new("first-page"), std::path::PathBuf::from("/")),
                    SessionInfo::new(SessionId::new("second-page"), std::path::PathBuf::from("/")),
                ])
                .next_cursor(None),
            )),
            cx,
        );
        harness.wait(cx, |cx| {
            cx.update(|cx| harness.app.read(cx).stored.len() == 2)
        });
        let agent_error = cx.update(|cx| harness.app.read(cx).chat.read(cx).error().is_some());
        assert!(!agent_error, "a listing failure is not the agent's error");
    }

    #[gpui_kit::test]
    fn a_page_answered_after_the_picker_closed_is_dropped(cx: &mut TestAppContext) {
        let harness = open(cx);
        harness.open_sessions(cx);
        assert!(matches!(harness.next(cx), Command::List(_)));
        cx.update_window(harness.handle, |_, window, cx| window.press("escape", cx))
            .unwrap();
        harness.wait(cx, |cx| {
            cx.update(|cx| harness.app.read(cx).picker.is_none())
        });

        harness.open_sessions(cx);
        assert!(matches!(harness.next(cx), Command::List(_)));
        harness.send(
            BackendEvent::Session(SessionEvent::Listed(
                ListSessionsResponse::new(vec![SessionInfo::new(
                    SessionId::new("stale-page"),
                    std::path::PathBuf::from("/"),
                )])
                .next_cursor(None),
            )),
            cx,
        );
        harness.wait(cx, |_| true);
        assert!(
            cx.update(|cx| harness.app.read(cx).stored.is_empty()),
            "the closed picker's answer is dropped"
        );

        harness.send(
            BackendEvent::Session(SessionEvent::Listed(
                ListSessionsResponse::new(vec![SessionInfo::new(
                    SessionId::new("current-page"),
                    std::path::PathBuf::from("/"),
                )])
                .next_cursor(None),
            )),
            cx,
        );
        harness.wait(cx, |cx| {
            cx.update(|cx| harness.app.read(cx).stored.len() == 1)
        });
        let stored = cx.update(|cx| harness.app.read(cx).stored.clone());
        assert_eq!(stored[0].session_id, SessionId::new("current-page"));
    }

    #[gpui_kit::test]
    fn switching_sessions_during_a_turn_is_refused(cx: &mut TestAppContext) {
        let harness = open(cx);
        harness.open_session(SESSION, cx);
        harness.type_and_send(cx, "hello");
        harness.wait_for_status(cx, AgentStatus::Executing);
        assert!(matches!(harness.next(cx), Command::Prompt { .. }));

        harness.open_sessions(cx);
        assert!(matches!(harness.next(cx), Command::List(_)));
        harness.send(
            BackendEvent::Session(SessionEvent::Listed(
                ListSessionsResponse::new(vec![SessionInfo::new(
                    SessionId::new("other-session"),
                    std::path::PathBuf::from("/"),
                )])
                .next_cursor(None),
            )),
            cx,
        );
        harness.wait(cx, |cx| {
            cx.update(|cx| harness.app.read(cx).stored.len() == 1)
        });

        cx.update_window(harness.handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("session-other-session", cx);
        })
        .unwrap();

        assert_eq!(harness.state(cx), AgentStatus::Executing);
        assert!(
            harness.no_commands(),
            "no load was requested while the turn runs"
        );
        assert!(
            cx.update(|cx| harness.app.read(cx).picker.is_some()),
            "the picker stays open so the reason is visible"
        );
        let shown = cx.update(|cx| {
            harness
                .app
                .read(cx)
                .picker
                .as_ref()
                .and_then(|picker| picker.read(cx).error().map(str::to_owned))
        });
        assert!(
            shown
                .as_deref()
                .is_some_and(|message| message.contains("Finish the running turn")),
            "{shown:?}"
        );
        assert_eq!(harness.session_id(cx), Some(SESSION.to_owned()));
    }
}
