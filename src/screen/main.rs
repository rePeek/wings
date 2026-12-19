use super::permission::{PermissionDialog, PermissionEvent};
use super::settings::SettingsScreen;
use crate::acp::Acp;
use crate::chat::Chat;
use crate::chat::{PermissionId, PermissionView};
use crate::config::Config;
use crate::keys::{Dismiss, NewSession, OpenSettings};
use agent_client_protocol::v1::schema::PermissionOptionId;
use gpui_kit::{component::WindowExt, *};

/// Root of the application: assembles the chat and owns the overlay lifecycles.
///
/// The agent side is not built or routed here: the client is started once by the
/// application and the screen only reads what it publishes.
pub(crate) struct MainScreen {
    config: Entity<Config>,
    chat: Entity<Chat>,
    settings: Option<Entity<SettingsScreen>>,
    permission: Option<Entity<PermissionDialog>>,
    /// The request the open dialog belongs to, so a stale answer is ignored.
    permission_id: Option<PermissionId>,
    permission_resolving: bool,
    permission_subscription: Option<Subscription>,
    _permissions: Subscription,
    _quit: Subscription,
}

impl MainScreen {
    pub(crate) fn new(
        acp: Acp,
        working_dir: std::path::PathBuf,
        quit: Subscription,
        config: Entity<Config>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // Appearance is applied before anything draws, then remembered.
        config.update(cx, |config, cx| config.apply(window, cx));

        let chat = cx.new(|cx| Chat::new(acp, working_dir, window, cx));

        let permission_listener = cx.observe_in(&chat, window, |screen, _, window, cx| {
            screen.sync_permission(window, cx);
        });

        Self {
            config,
            chat,
            settings: None,
            permission: None,
            permission_id: None,
            permission_resolving: false,
            permission_subscription: None,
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
            .child(self.chat.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::MainScreen;
    use crate::chat::tests::testing::{
        BackendEvent, Command, ConnectionEvent, SessionEvent, TestClient,
    };
    use crate::chat::{ChatStatus, Message};
    use crate::config::Config;
    use agent_client_protocol::v1::schema::{
        AgentCapabilities, ConfigOptionUpdate, SessionCapabilities, SessionConfigId,
        SessionConfigOption, SessionConfigOptionValue, SessionConfigSelectOption, SessionId,
        SessionNotification, SessionResumeCapabilities, SessionUpdate,
    };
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
        open_with_agents(cx, TestClient::start(cx.background_executor.clone()))
    }

    fn open_with_agents(cx: &mut TestAppContext, agents: TestClient) -> Harness {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::keys::bind_keys(cx);
        });
        let client = agents.client().clone();
        let (handle, app) = cx
            .update(|cx| {
                gpui_kit::open_window(WindowOptions::default(), cx, move |window, cx| {
                    let config = cx.new(|_| {
                        Config::with_path(std::env::temp_dir().join("wings-main-test.json"))
                    });
                    let quit = cx.on_app_quit(|_| async {});
                    cx.new(|cx| {
                        MainScreen::new(
                            client,
                            std::path::PathBuf::from("/tmp/wings-project"),
                            quit,
                            config,
                            window,
                            cx,
                        )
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

        fn state(&self, cx: &mut TestAppContext) -> ChatStatus {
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
            cx.update(|cx| self.app.read(cx).chat.read(cx).draft(cx))
        }

        fn config_ids(&self, cx: &mut TestAppContext) -> Vec<String> {
            self.wait(cx, |_| true);
            cx.update(|cx| self.app.read(cx).chat.read(cx).config_ids())
        }

        fn config_value(&self, cx: &mut TestAppContext, id: &str) -> Option<String> {
            self.wait(cx, |_| true);
            cx.update(|cx| self.app.read(cx).chat.read(cx).config_value(id))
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

        fn wait_for_status(&self, cx: &mut TestAppContext, status: ChatStatus) {
            self.wait(cx, |cx| {
                cx.update(|cx| self.app.read(cx).chat.read(cx).state()) == status
            });
        }

        fn open_session(&self, id: &str, cx: &mut TestAppContext) {
            self.open_session_with_options(id, Vec::new(), cx);
        }

        fn open_session_with_options(
            &self,
            id: &str,
            options: Vec<SessionConfigOption>,
            cx: &mut TestAppContext,
        ) {
            self.type_and_send(cx, "open");
            let Command::New { .. } = self.next(cx) else {
                panic!("expected a new session request");
            };
            let session = SessionId::new(id.to_owned());
            self.send(
                BackendEvent::Session(SessionEvent::Created {
                    id: session.clone(),
                    options,
                }),
                cx,
            );
            self.wait_for_status(cx, ChatStatus::Executing);
            let Command::Prompt { .. } = self.next(cx) else {
                panic!("expected a prompt");
            };
            self.send(
                BackendEvent::Session(SessionEvent::Finished {
                    id: session,
                    result: Ok(agent_client_protocol::v1::schema::PromptResponse::new(
                        agent_client_protocol::v1::schema::StopReason::EndTurn,
                    )),
                }),
                cx,
            );
            self.wait_for_status(cx, ChatStatus::Idle);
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

    fn prompt_text(content: &[agent_client_protocol::v1::schema::ContentBlock]) -> String {
        crate::chat::tests::testing::prompt_text(content)
    }

    fn config_option(id: &'static str, value: &'static str) -> SessionConfigOption {
        SessionConfigOption::select(
            id,
            id,
            value,
            vec![SessionConfigSelectOption::new(value, value)],
        )
    }

    #[gpui_kit::test]
    fn the_first_prompt_runs_on_the_agents_default_configuration(cx: &mut TestAppContext) {
        let harness = open(cx);
        harness.type_and_send(cx, "hello");
        let Command::New { .. } = harness.next(cx) else {
            panic!("the first prompt creates the session");
        };
        harness.send(
            BackendEvent::Session(SessionEvent::Created {
                id: SessionId::new("session-1"),
                options: vec![
                    config_option("provider", "other"),
                    config_option("model", "old"),
                    config_option("thinking_effort", "low"),
                ],
            }),
            cx,
        );
        harness.wait_for_status(cx, ChatStatus::Executing);
        let Command::Prompt { session, content } = harness.next(cx) else {
            panic!("the prompt is sent without model configuration steps");
        };
        assert_eq!(session, SessionId::new("session-1"));
        assert_eq!(prompt_text(&content), "hello");
        assert_eq!(
            harness.config_ids(cx),
            vec![
                "provider".to_owned(),
                "model".to_owned(),
                "thinking_effort".to_owned()
            ]
        );
        harness.send(
            BackendEvent::Session(SessionEvent::Finished {
                id: session,
                result: Ok(agent_client_protocol::v1::schema::PromptResponse::new(
                    agent_client_protocol::v1::schema::StopReason::EndTurn,
                )),
            }),
            cx,
        );
        harness.wait_for_status(cx, ChatStatus::Idle);
    }

    #[gpui_kit::test]
    fn wings_starts_without_touching_the_agent(cx: &mut TestAppContext) {
        let harness = open(cx);
        cx.update_window(harness.handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        assert_eq!(harness.state(cx), ChatStatus::Idle);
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
        assert_eq!(harness.state(cx), ChatStatus::Idle);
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
        harness.wait_for_status(cx, ChatStatus::Executing);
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
        harness.wait_for_status(cx, ChatStatus::Idle);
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
        harness.wait_for_status(cx, ChatStatus::Executing);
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
        harness.wait_for_status(cx, ChatStatus::Idle);
    }

    #[gpui_kit::test]
    fn a_message_after_a_dropped_connection_resumes_the_session(cx: &mut TestAppContext) {
        let harness = open(cx);
        harness.open_session(SESSION, cx);

        harness.send(BackendEvent::Connection(ConnectionEvent::Disconnected), cx);
        harness.wait_for_status(cx, ChatStatus::Disconnected);

        harness.type_and_send(cx, "again");
        harness.wait_for_status(cx, ChatStatus::Loading);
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
        harness.wait_for_status(cx, ChatStatus::Executing);
        let Command::Prompt { session, content } = harness.next(cx) else {
            panic!("expected a prompt");
        };
        assert_eq!(session, SessionId::new(SESSION));
        assert_eq!(prompt_text(&content), "again");
    }

    #[gpui_kit::test]
    fn a_message_after_a_drop_while_answering_loads_history(cx: &mut TestAppContext) {
        let harness = open(cx);
        harness.open_session(SESSION, cx);
        harness.type_and_send(cx, "hello");
        harness.wait_for_status(cx, ChatStatus::Executing);
        assert!(matches!(harness.next(cx), Command::Prompt { .. }));
        harness.wait_messages(cx, 2);
        harness.send(BackendEvent::Connection(ConnectionEvent::Disconnected), cx);
        harness.wait_for_status(cx, ChatStatus::Disconnected);
        harness.type_and_send(cx, "again");
        harness.wait_for_status(cx, ChatStatus::Loading);
        let Command::Load { session: id, .. } = harness.next(cx) else {
            panic!("expected load after an interrupted answer")
        };
        assert_eq!(id, SessionId::new(SESSION));
        harness.send(history(SESSION, "saved history"), cx);
        harness.send(
            BackendEvent::Session(SessionEvent::Loaded {
                id: SessionId::new(SESSION),
                options: Some(Vec::new()),
            }),
            cx,
        );
        harness.wait_for_status(cx, ChatStatus::Executing);
        let Command::Prompt { session, content } = harness.next(cx) else {
            panic!("expected the new prompt after loading")
        };
        assert_eq!(session, SessionId::new(SESSION));
        assert_eq!(prompt_text(&content), "again");
        harness.wait_messages(cx, 2);
    }

    #[gpui_kit::test]
    fn resuming_without_load_keeps_the_incomplete_history_notice(cx: &mut TestAppContext) {
        let capabilities = AgentCapabilities::new().session_capabilities(
            SessionCapabilities::new().resume(SessionResumeCapabilities::new()),
        );
        let harness = open_with_agents(
            cx,
            TestClient::with_capabilities(cx.background_executor.clone(), capabilities),
        );
        harness.type_and_send(cx, "hello");
        let Command::New { .. } = harness.next(cx) else {
            panic!("expected a create request")
        };
        harness.send(
            BackendEvent::Session(SessionEvent::Created {
                id: SessionId::new(SESSION),
                options: Vec::new(),
            }),
            cx,
        );
        harness.wait_for_status(cx, ChatStatus::Executing);
        assert!(matches!(harness.next(cx), Command::Prompt { .. }));
        harness.wait_messages(cx, 1);

        harness.send(BackendEvent::Connection(ConnectionEvent::Disconnected), cx);
        harness.wait_for_status(cx, ChatStatus::Disconnected);
        harness.type_and_send(cx, "again");
        harness.wait_for_status(cx, ChatStatus::Loading);
        let Command::Resume { session: id, .. } = harness.next(cx) else {
            panic!("expected resume when load is unavailable")
        };
        assert_eq!(id, SessionId::new(SESSION));
        harness.send(
            BackendEvent::Session(SessionEvent::Resumed {
                id: SessionId::new(SESSION),
                options: Vec::new(),
            }),
            cx,
        );
        harness.wait_for_status(cx, ChatStatus::Executing);
        let Command::Prompt { session, content } = harness.next(cx) else {
            panic!("expected the new prompt after resuming")
        };
        assert_eq!(session, SessionId::new(SESSION));
        assert_eq!(prompt_text(&content), "again");
        let error = cx.update(|cx| {
            harness
                .app
                .read(cx)
                .chat
                .read(cx)
                .error()
                .map(|error| error.message().to_owned())
        });
        assert!(error.unwrap_or_default().contains("incomplete"));
    }

    #[gpui_kit::test]
    fn a_failed_resume_returns_the_draft_and_never_sends_it_elsewhere(cx: &mut TestAppContext) {
        let harness = open(cx);
        harness.open_session(SESSION, cx);
        harness.send(BackendEvent::Connection(ConnectionEvent::Disconnected), cx);
        harness.wait_for_status(cx, ChatStatus::Disconnected);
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
        harness.wait_for_status(cx, ChatStatus::Idle);
        assert_eq!(harness.session_id(cx), None);
        assert_eq!(harness.draft(cx), "keep me");
    }

    #[gpui_kit::test]
    fn running_turn_keeps_the_input_until_it_finishes(cx: &mut TestAppContext) {
        let harness = open(cx);
        harness.open_session(SESSION, cx);
        harness.type_and_send(cx, "first");
        harness.wait_for_status(cx, ChatStatus::Executing);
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
        harness.wait_for_status(cx, ChatStatus::Idle);
        cx.update_window(harness.handle, |_, window, cx| {
            window.render_frame(cx);
            window.press("enter", cx);
        })
        .unwrap();
        harness.wait_for_status(cx, ChatStatus::Executing);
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
        harness.wait_for_status(cx, ChatStatus::Executing);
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
        harness.wait_for_status(cx, ChatStatus::Loading);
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
        assert_eq!(harness.state(cx), ChatStatus::Idle);
        assert_eq!(harness.session_id(cx), None);
        assert!(harness.messages(cx).is_empty());
        let Command::Close(id) = harness.next_raw(cx) else {
            panic!("an abandoned creation closes its session")
        };
        assert_eq!(id, SessionId::new("stale-session"));
        assert!(harness.no_commands());
    }

    #[gpui_kit::test]
    fn reopening_the_current_session_does_not_close_it(cx: &mut TestAppContext) {
        let harness = open(cx);
        harness.open_session(SESSION, cx);
        harness.type_and_send(cx, "hello");
        harness.wait_for_status(cx, ChatStatus::Executing);
        let Command::Prompt { .. } = harness.next(cx) else {
            panic!("expected a prompt");
        };
        harness.send(BackendEvent::Connection(ConnectionEvent::Disconnected), cx);
        harness.wait_for_status(cx, ChatStatus::Disconnected);
        harness.type_and_send(cx, "again");
        harness.wait_for_status(cx, ChatStatus::Loading);
        let Command::Load { session: id, .. } = harness.next_raw(cx) else {
            panic!("expected a load request without closing the session");
        };
        assert_eq!(id, SessionId::new(SESSION));
        harness.send(
            BackendEvent::Session(SessionEvent::Loaded {
                id: SessionId::new(SESSION),
                options: Some(Vec::new()),
            }),
            cx,
        );
        harness.wait_for_status(cx, ChatStatus::Executing);
        let Command::Prompt { .. } = harness.next_raw(cx) else {
            panic!("expected the new prompt after loading");
        };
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
        harness.wait_for_status(cx, ChatStatus::Executing);
        assert!(matches!(harness.next(cx), Command::Prompt { .. }));
        let (permission, mut reply) = crate::chat::tests::testing::fixtures::permission(SESSION);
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
    fn permissions_are_cancelled_while_stopping(cx: &mut TestAppContext) {
        let harness = open(cx);
        harness.open_session(SESSION, cx);
        harness.type_and_send(cx, "hello");
        harness.wait_for_status(cx, ChatStatus::Executing);
        assert!(matches!(harness.next(cx), Command::Prompt { .. }));
        harness.wait_messages(cx, 2);

        let chat = cx.update(|cx| harness.app.read(cx).chat.clone());
        chat.update(cx, |chat, cx| chat.cancel(cx));
        assert_eq!(harness.next(cx), Command::Cancel(SESSION.into()));
        harness.wait_for_status(cx, ChatStatus::Cancelling);

        let (permission, mut reply) = crate::chat::tests::testing::fixtures::permission(SESSION);
        harness.send(BackendEvent::Permission(Box::new(permission)), cx);
        reply.assert_cancelled();
        assert!(cx.update(|cx| {
            harness.app.read(cx).chat.read(cx).permission().is_none()
                && harness.app.read(cx).permission.is_none()
        }));
    }

    #[gpui_kit::test]
    fn choosing_a_permission_answers_with_its_option_id(cx: &mut TestAppContext) {
        let harness = open(cx);
        harness.open_session(SESSION, cx);
        let (permission, mut reply) = crate::chat::tests::testing::fixtures::permission(SESSION);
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
        let (permission, mut reply) =
            crate::chat::tests::testing::fixtures::permission("other-session");
        harness.send(BackendEvent::Permission(Box::new(permission)), cx);
        reply.assert_cancelled();
        assert!(harness.no_commands());
        assert!(cx.update(|cx| harness.app.read(cx).permission.is_none()));
    }

    #[gpui_kit::test]
    fn a_failed_load_keeps_the_current_conversation(cx: &mut TestAppContext) {
        let harness = open_with_agents(
            cx,
            TestClient::with_capabilities(
                cx.background_executor.clone(),
                AgentCapabilities::new().load_session(true),
            ),
        );
        harness.open_session(SESSION, cx);
        harness.send(history(SESSION, "current answer"), cx);
        harness.wait_messages(cx, 2);
        harness.send(BackendEvent::Connection(ConnectionEvent::Disconnected), cx);
        harness.wait_for_status(cx, ChatStatus::Disconnected);
        harness.type_and_send(cx, "again");
        harness.wait_for_status(cx, ChatStatus::Loading);
        let Command::Load { session: id, .. } = harness.next(cx) else {
            panic!("expected a load request");
        };
        assert_eq!(id, SessionId::new(SESSION));
        harness.send(
            BackendEvent::Session(SessionEvent::LoadFailed {
                id: SessionId::new(SESSION),
                message: "load failed".into(),
            }),
            cx,
        );
        harness.wait_for_status(cx, ChatStatus::Disconnected);
        let messages = harness.messages(cx);
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[1].text(), "current answer");
        assert_eq!(harness.session_id(cx), Some(SESSION.to_owned()));
        harness.wait_for_draft(cx, "again");
    }

    #[gpui_kit::test]
    fn a_loaded_session_commits_the_response_config_over_replayed_updates(cx: &mut TestAppContext) {
        let harness = open_with_agents(
            cx,
            TestClient::with_capabilities(
                cx.background_executor.clone(),
                AgentCapabilities::new().load_session(true),
            ),
        );
        harness.open_session_with_options(SESSION, vec![config_option("provider", "other")], cx);
        harness.send(BackendEvent::Connection(ConnectionEvent::Disconnected), cx);
        harness.wait_for_status(cx, ChatStatus::Disconnected);
        harness.type_and_send(cx, "again");
        harness.wait_for_status(cx, ChatStatus::Loading);
        let Command::Load { session, .. } = harness.next(cx) else {
            panic!("expected a load request");
        };
        harness.send(
            BackendEvent::Session(SessionEvent::Update(Box::new(SessionNotification::new(
                session.clone(),
                SessionUpdate::ConfigOptionUpdate(ConfigOptionUpdate::new(vec![config_option(
                    "provider", "stale",
                )])),
            )))),
            cx,
        );
        harness.send(
            BackendEvent::Session(SessionEvent::Loaded {
                id: session,
                options: Some(vec![config_option("provider", "final")]),
            }),
            cx,
        );
        harness.wait_for_status(cx, ChatStatus::Executing);
        assert_eq!(harness.config_ids(cx), vec!["provider".to_owned()]);
        assert_eq!(
            harness.config_value(cx, "provider"),
            Some("final".to_owned())
        );
    }

    #[gpui_kit::test]
    fn a_loaded_session_keeps_replayed_config_when_response_omits_it(cx: &mut TestAppContext) {
        let harness = open_with_agents(
            cx,
            TestClient::with_capabilities(
                cx.background_executor.clone(),
                AgentCapabilities::new().load_session(true),
            ),
        );
        harness.open_session_with_options(SESSION, vec![config_option("provider", "other")], cx);
        harness.send(BackendEvent::Connection(ConnectionEvent::Disconnected), cx);
        harness.wait_for_status(cx, ChatStatus::Disconnected);
        harness.type_and_send(cx, "again");
        harness.wait_for_status(cx, ChatStatus::Loading);
        let Command::Load { session, .. } = harness.next(cx) else {
            panic!("expected a load request");
        };
        harness.send(
            BackendEvent::Session(SessionEvent::Update(Box::new(SessionNotification::new(
                session.clone(),
                SessionUpdate::ConfigOptionUpdate(ConfigOptionUpdate::new(vec![config_option(
                    "provider", "replayed",
                )])),
            )))),
            cx,
        );
        harness.send(
            BackendEvent::Session(SessionEvent::Loaded {
                id: session,
                options: None,
            }),
            cx,
        );
        harness.wait_for_status(cx, ChatStatus::Executing);
        assert_eq!(harness.config_ids(cx), vec!["provider".to_owned()]);
        assert_eq!(
            harness.config_value(cx, "provider"),
            Some("replayed".to_owned())
        );
    }

    #[gpui_kit::test]
    fn a_successful_load_commits_the_streamed_history(cx: &mut TestAppContext) {
        let harness = open_with_agents(
            cx,
            TestClient::with_capabilities(
                cx.background_executor.clone(),
                AgentCapabilities::new().load_session(true),
            ),
        );
        harness.open_session(SESSION, cx);
        harness.send(history(SESSION, "current answer"), cx);
        harness.wait_messages(cx, 2);
        let old_view = cx.update(|cx| harness.app.read(cx).chat.read(cx).view(0));
        harness.send(BackendEvent::Connection(ConnectionEvent::Disconnected), cx);
        harness.wait_for_status(cx, ChatStatus::Disconnected);
        harness.type_and_send(cx, "again");
        harness.wait_for_status(cx, ChatStatus::Loading);
        let Command::Load { session: id, .. } = harness.next(cx) else {
            panic!("expected a load request");
        };
        assert_eq!(id, SessionId::new(SESSION));
        harness.send(history(SESSION, "loaded history"), cx);
        harness.send(
            BackendEvent::Session(SessionEvent::Loaded {
                id: SessionId::new(SESSION),
                options: Some(Vec::new()),
            }),
            cx,
        );
        harness.wait_for_status(cx, ChatStatus::Executing);
        let Command::Prompt { .. } = harness.next(cx) else {
            panic!("expected the pending prompt after loading");
        };
        harness.wait_messages(cx, 2);
        let messages = harness.messages(cx);
        assert_eq!(messages[0].text(), "loaded history");
        assert_eq!(messages[1].text(), "again");
        // The screen replaced the previous conversation instead of keeping it.
        let new_view = cx.update(|cx| harness.app.read(cx).chat.read(cx).view(0));
        assert_ne!(new_view, old_view);
        assert_eq!(harness.session_id(cx), Some(SESSION.to_owned()));
    }

    #[gpui_kit::test]
    fn a_refused_config_choice_keeps_the_session_options(cx: &mut TestAppContext) {
        let harness = open(cx);
        harness.open_session_with_options(
            "session-1",
            vec![config_option("provider", "other")],
            cx,
        );
        let chat = cx.update(|cx| harness.app.read(cx).chat.clone());
        chat.update(cx, |chat, cx| {
            chat.set_config_choice(
                SessionConfigId::new("provider"),
                SessionConfigOptionValue::value_id("openai"),
                cx,
            );
        });
        harness.wait_for_status(cx, ChatStatus::Configuring);
        let Command::SetConfigOption { id, .. } = harness.next(cx) else {
            panic!("expected the provider change");
        };
        assert_eq!(id.to_string(), "provider");
        harness.send(
            BackendEvent::Session(SessionEvent::ConfigFailed {
                id: SessionId::new("session-1"),
                message: "provider refused".into(),
            }),
            cx,
        );
        harness.wait_for_status(cx, ChatStatus::Idle);
        assert_eq!(harness.config_ids(cx), vec!["provider".to_owned()]);
        let error = cx.update(|cx| harness.app.read(cx).chat.read(cx).error());
        assert!(error.is_some_and(|error| error.message().contains("provider refused")));
    }

    #[gpui_kit::test]
    fn a_config_response_wins_over_an_earlier_notification(cx: &mut TestAppContext) {
        let harness = open(cx);
        harness.open_session_with_options(
            "session-1",
            vec![config_option("provider", "other")],
            cx,
        );
        let chat = cx.update(|cx| harness.app.read(cx).chat.clone());
        chat.update(cx, |chat, cx| {
            chat.set_config_choice(
                SessionConfigId::new("provider"),
                SessionConfigOptionValue::value_id("openai"),
                cx,
            );
        });
        harness.wait_for_status(cx, ChatStatus::Configuring);
        let Command::SetConfigOption { id, .. } = harness.next(cx) else {
            panic!("expected the provider change");
        };
        assert_eq!(id.to_string(), "provider");

        let notified = vec![
            config_option("provider", "openai"),
            config_option("notified", "stale"),
        ];
        harness.send(
            BackendEvent::Session(SessionEvent::ConfigOptionsAfterUpdate {
                update: Box::new(SessionNotification::new(
                    SessionId::new("session-1"),
                    SessionUpdate::ConfigOptionUpdate(ConfigOptionUpdate::new(notified)),
                )),
                options: vec![config_option("provider", "openai")],
            }),
            cx,
        );
        harness.wait_for_status(cx, ChatStatus::Idle);
        assert_eq!(harness.config_ids(cx), vec!["provider".to_owned()]);
    }
}
