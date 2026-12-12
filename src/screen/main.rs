use super::chat::ChatScreen;
use super::permission::{PermissionDialog, PermissionEvent};
use super::picker::{PickerEvent, SessionPicker};
use super::settings::SettingsScreen;
use crate::chat::{Chat, ChatEffect};
use crate::general::acp::{
    Backend, BackendEvent, BackendEvents, ConnectionEvent, PermissionId, ProviderEvent,
};
use crate::general::config::Config;
use crate::general::keys::{Dismiss, NewSession, OpenSessions, OpenSettings};
use crate::general::permission::Permissions;
use crate::general::provider::Providers;
use crate::general::session::{Sessions, SessionsEvent};
use agent_client_protocol::schema::v1::SessionId;
use gpui_kit::{component::WindowExt, *};

/// Root of the application: assembles the chat, owns overlay lifecycles, routes
/// backend events, and coordinates shutdown.
pub(crate) struct MainScreen {
    backend: Backend,
    sessions: Entity<Sessions>,
    permissions: Entity<Permissions>,
    config: Entity<Config>,
    chat: Entity<Chat>,
    providers: Entity<Providers>,
    chat_screen: Entity<ChatScreen>,
    settings: Option<Entity<SettingsScreen>>,
    permission: Option<Entity<PermissionDialog>>,
    /// The request the open dialog belongs to, so a stale answer is ignored.
    permission_id: Option<PermissionId>,
    permission_subscription: Option<Subscription>,
    picker: Option<Entity<SessionPicker>>,
    picker_subscription: Option<Subscription>,
    stored: Vec<agent_client_protocol::schema::v1::SessionInfo>,
    stored_cursor: Option<String>,
    _updates: Task<()>,
    _quit: Subscription,
}

impl MainScreen {
    pub(crate) fn new(
        backend: Backend,
        events: BackendEvents,
        config: Entity<Config>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let BackendEvents { events, closed } = events;

        let sessions = cx.new(|_| Sessions::new(backend.clone()));
        // Appearance is applied before anything draws, then remembered.
        config.update(cx, |config, cx| config.apply(window, cx));
        let permissions = cx.new(|_| Permissions::new());
        let providers = cx.new(|_| Providers::new(backend.clone()));
        let chat = cx.new(|cx| Chat::new(sessions.clone(), permissions.clone(), cx));
        let chat_screen = cx.new(|cx| ChatScreen::new(chat.clone(), window, cx));

        let quit = cx.on_app_quit(move |this: &mut Self, _| {
            let _ = this.backend.shutdown();
            let done = closed.clone();
            async move {
                let _ = done.recv().await;
            }
        });

        let task = cx.spawn_in(window, async move |owner, cx| {
            while let Ok(event) = events.recv().await {
                let updated = owner.update_in(cx, |this, window, cx| {
                    this.route_event(event, window, cx);
                });
                if updated.is_err() {
                    return;
                }
            }
            let _ = owner.update_in(cx, |this, window, cx| {
                this.route_event(
                    BackendEvent::Connection(ConnectionEvent::Disconnected),
                    window,
                    cx,
                );
            });
        });

        Self {
            backend,
            sessions,
            permissions,
            config,
            chat,
            providers,
            chat_screen,
            settings: None,
            permission: None,
            permission_id: None,
            permission_subscription: None,
            picker: None,
            picker_subscription: None,
            stored: Vec::new(),
            stored_cursor: None,
            _updates: task,
            _quit: quit,
        }
    }

    fn route_event(&mut self, event: BackendEvent, window: &mut Window, cx: &mut Context<Self>) {
        // Providers own their own sign-in codes and connection state.
        match &event {
            BackendEvent::Provider(ProviderEvent::DeviceCode(code)) => {
                let code = code.clone();
                self.providers.update(cx, |providers, cx| {
                    providers.set_device_code(Some(code), cx)
                });
                return;
            }
            BackendEvent::Connection(ConnectionEvent::Disconnected) => {
                self.providers
                    .update(cx, |providers, cx| providers.on_disconnected(cx));
                // Nothing can be approved over a connection that is gone.
                self.permissions
                    .update(cx, |permissions, cx| permissions.clear(cx));
            }
            BackendEvent::Connection(ConnectionEvent::Failed(message)) => {
                self.providers
                    .update(cx, |providers, cx| providers.on_failed(message.clone(), cx));
                self.permissions
                    .update(cx, |permissions, cx| permissions.clear(cx));
            }
            _ => {}
        }

        // Everyone else learns about a session from the shared collection.
        let notices = self
            .sessions
            .update(cx, |sessions, cx| sessions.receive(event, cx));
        let mut effects = Vec::new();
        for notice in notices {
            if let SessionsEvent::Listed {
                sessions,
                next_cursor,
            } = &notice
            {
                self.store_listing(sessions.clone(), next_cursor.clone(), cx);
                continue;
            }
            if let SessionsEvent::ListFailed(message) = &notice {
                if let Some(picker) = self.picker.clone() {
                    let message = message.clone();
                    picker.update(cx, |picker, cx| picker.set_error(message, cx));
                }
                continue;
            }
            if let SessionsEvent::Permission(permission) = notice {
                self.permissions
                    .update(cx, |permissions, cx| permissions.request(*permission, cx));
                continue;
            }
            effects.extend(self.chat.update(cx, |chat, cx| chat.receive(notice, cx)));
        }
        self.apply_draft(effects, window, cx);
        self.sync_permission(window, cx);
    }

    /// Keeps the picker in step with the newest listing.
    fn store_listing(
        &mut self,
        stored: Vec<agent_client_protocol::schema::v1::SessionInfo>,
        next_cursor: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.stored = stored;
        self.stored_cursor = next_cursor;
        if let Some(picker) = self.picker.clone() {
            let stored = self.stored.clone();
            let cursor = self.stored_cursor.clone();
            picker.update(cx, |picker, cx| picker.set_sessions(stored, cursor, cx));
        }
    }

    fn apply_draft(
        &mut self,
        effects: Vec<ChatEffect>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.chat_screen
            .update(cx, |screen, cx| screen.apply_draft(effects, window, cx));
    }

    /// Keeps the permission dialog in step with the session's active request.
    /// Keeps the dialog showing the request that is actually active: a promoted
    /// request replaces the old dialog instead of reusing it.
    fn sync_permission(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let active = self
            .permissions
            .read(cx)
            .active()
            .map(|permission| permission.id());
        if active == self.permission_id {
            return;
        }
        self.close_permission(window, cx);
        self.show_next_permission(window, cx);
    }

    fn show_next_permission(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.permission.is_some() {
            return;
        }
        let Some(permission) = self.permissions.read(cx).active() else {
            return;
        };
        let description = permission.description();
        let options = permission.options();
        let request_id = permission.id();
        self.close_settings(window, cx);
        let dialog = cx.new(|_| PermissionDialog::new(description.into(), options));
        self.permission_subscription =
            Some(
                cx.subscribe_in(&dialog, window, move |this, _, event, window, cx| {
                    let selection = match event {
                        PermissionEvent::Select(id) => Some(id.clone()),
                        PermissionEvent::Cancel => None,
                    };
                    this.resolve_permission(request_id, selection, window, cx);
                }),
            );
        let weak = cx.entity().downgrade();
        PermissionDialog::open(dialog.clone(), window, cx, move |window, cx| {
            if let Some(owner) = weak.upgrade() {
                owner.update(cx, |this, cx| {
                    this.resolve_permission(request_id, None, window, cx)
                });
            }
        });
        self.permission_id = Some(request_id);
        self.permission = Some(dialog);
    }

    fn close_permission(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.permission_id = None;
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
        selection: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.permission_id != Some(request) {
            return;
        }
        self.permissions.update(cx, |permissions, cx| {
            permissions.resolve(request, selection, cx)
        });
        self.close_permission(window, cx);
        self.show_next_permission(window, cx);
    }

    /// Lists the sessions Goose has stored and shows them. The dialog opens right
    /// away so the request is visible even before the answer arrives.
    fn open_sessions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.picker.is_some() || self.permission.is_some() {
            return;
        }
        self.close_settings(window, cx);
        let picker = cx.new(|cx| {
            SessionPicker::new(self.stored.clone(), self.stored_cursor.clone(), window, cx)
        });
        self.picker_subscription =
            Some(
                cx.subscribe_in(&picker, window, |this, _, event, window, cx| match event {
                    PickerEvent::Open(id) => this.open_stored(id.clone(), window, cx),
                    PickerEvent::New => {
                        this.close_picker(window, cx);
                        this.new_session(window, cx);
                    }
                    PickerEvent::More => this.more_sessions(cx),
                }),
            );
        let weak = cx.entity().downgrade();
        SessionPicker::open(picker.clone(), window, cx, move |window, cx| {
            if let Some(owner) = weak.upgrade() {
                owner.update(cx, |this, cx| this.close_picker(window, cx));
            }
        });
        self.picker = Some(picker);
        if let Err(error) = self.sessions.update(cx, |sessions, _| sessions.list()) {
            self.chat.update(cx, |chat, cx| chat.show_error(error, cx));
        }
        cx.notify();
    }

    /// Appends the next page the agent offered.
    fn more_sessions(&mut self, cx: &mut Context<Self>) {
        if let Err(error) = self.sessions.update(cx, |sessions, _| sessions.list()) {
            self.chat.update(cx, |chat, cx| chat.show_error(error, cx));
        }
    }

    fn open_stored(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.close_picker(window, cx);
        self.chat.update(cx, |chat, cx| {
            chat.load_conversation(SessionId::new(id), cx)
        });
    }

    fn close_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
        if !self.chat.read(cx).state(cx).is_ready()
            || self.settings.is_some()
            || self.permission.is_some()
        {
            return;
        }

        let providers = self.providers.clone();
        let settings = cx.new(|cx| SettingsScreen::new(providers, self.config.clone(), cx));
        let weak = cx.entity().downgrade();
        SettingsScreen::open(settings.clone(), window, cx, move |_, cx| {
            if let Some(owner) = weak.upgrade() {
                owner.update(cx, |this, cx| {
                    this.settings = None;
                    cx.notify();
                });
            }
        });
        self.providers
            .update(cx, |providers, cx| providers.refresh(cx));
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
            self.resolve_permission(request, None, window, cx);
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
    use crate::general::acp::{
        Backend, BackendEvent, BackendEvents, Command, ConnectionEvent, RequestId, SessionEvent,
        fixtures,
    };
    use crate::general::config::Config;
    use crate::general::session::{Message, SessionState as AppState};
    use agent_client_protocol::schema::v1::{
        ContentChunk, SessionId, SessionInfo, SessionNotification, SessionUpdate,
    };
    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{AnyWindowHandle, AppContext, Entity, TestAppContext, WindowOptions};

    const SESSION: &str = "session";

    struct Harness {
        handle: AnyWindowHandle,
        app: Entity<MainScreen>,
        commands: async_channel::Receiver<Command>,
        events: async_channel::Sender<BackendEvent>,
    }

    fn open_with(cx: &mut TestAppContext, load: bool) -> Harness {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::general::keys::bind_keys(cx);
        });
        let (commands_tx, commands) = async_channel::unbounded();
        let (events, events_rx) = async_channel::unbounded();
        let (_closed, closed) = async_channel::unbounded();
        let backend = Backend::from_sender(commands_tx);
        let backend_events = BackendEvents {
            events: events_rx,
            closed,
        };
        let (handle, app) = cx
            .update(|cx| {
                gpui_kit::open_window(WindowOptions::default(), cx, move |window, cx| {
                    let config = cx.new(|_| {
                        Config::with_path(std::env::temp_dir().join("wings-main-test.json"))
                    });
                    cx.new(|cx| MainScreen::new(backend, backend_events, config, window, cx))
                })
            })
            .unwrap();
        let harness = Harness {
            handle,
            app,
            commands,
            events,
        };
        if load {
            harness.open_session(SESSION, cx);
        }
        harness
    }

    fn open(cx: &mut TestAppContext) -> Harness {
        open_with(cx, true)
    }

    impl Harness {
        fn send(&self, event: BackendEvent, cx: &mut TestAppContext) {
            self.events.send_blocking(event).unwrap();
            cx.run_until_parked();
        }

        /// Opens a session the way the picker does: ask, then answer the request.
        fn open_session(&self, id: &str, cx: &mut TestAppContext) {
            let request = self.load(id, cx);
            self.opened(request, id, cx);
        }

        /// Starts a load and returns the request that will name its answer.
        fn load(&self, id: &str, cx: &mut TestAppContext) -> RequestId {
            let sessions = cx.update(|cx| self.app.read(cx).sessions.clone());
            sessions.update(cx, |sessions, _| {
                sessions
                    .load(SessionId::new(id.to_owned()))
                    .expect("the backend channel is open")
            });
            cx.run_until_parked();
            let request = cx.update(|cx| sessions.read(cx).pending_request());
            // The command itself is not what this caller is about.
            let _ = self.commands.try_recv();
            request
        }

        fn opened(&self, request: RequestId, id: &str, cx: &mut TestAppContext) {
            self.send(
                BackendEvent::Session(SessionEvent::Loaded {
                    request,
                    id: SessionId::new(id.to_owned()),
                    options: Vec::new(),
                }),
                cx,
            );
        }

        fn disconnected(&self, cx: &mut TestAppContext) {
            self.send(BackendEvent::Connection(ConnectionEvent::Disconnected), cx);
        }

        fn next(&self) -> Command {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
            loop {
                if let Ok(command) = self.commands.try_recv() {
                    return command;
                }
                assert!(std::time::Instant::now() < deadline, "no command within 1s");
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }

        /// The create request the window sent, so the test can answer it.
        fn create_request(&self) -> RequestId {
            match self.next() {
                Command::New { request } => request,
                other => panic!("expected a create request, got {other:?}"),
            }
        }

        fn state(&self, cx: &mut TestAppContext) -> AppState {
            cx.update(|cx| {
                self.app
                    .read(cx)
                    .chat
                    .read_with(cx, |chat, cx| chat.state(cx))
            })
        }

        fn messages(&self, cx: &mut TestAppContext) -> Vec<Message> {
            cx.update(|cx| {
                self.app
                    .read(cx)
                    .chat
                    .read_with(cx, |chat, cx| chat.messages(cx).as_ref().clone())
            })
        }

        fn session_id(&self, cx: &mut TestAppContext) -> Option<SessionId> {
            cx.update(|cx| {
                self.app
                    .read(cx)
                    .chat
                    .read_with(cx, |chat, cx| chat.id(cx).cloned())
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
    }

    fn history(session: &str, text: &str) -> BackendEvent {
        BackendEvent::Session(SessionEvent::Update(Box::new(SessionNotification::new(
            SessionId::new(session.to_owned()),
            SessionUpdate::AgentMessageChunk(ContentChunk::new(text.to_owned().into())),
        ))))
    }

    #[gpui_kit::test]
    fn settings_opens_and_closes_without_agent_commands(cx: &mut TestAppContext) {
        let harness = open(cx);
        cx.update_window(harness.handle, |_, window, cx| {
            window.render_frame(cx);
            window.dispatch_action(Box::new(crate::general::keys::OpenSettings), cx);
            window.render_frame(cx);
        })
        .unwrap();
        assert!(cx.update(|cx| harness.app.read(cx).settings.is_some()));
        cx.update_window(harness.handle, |_, window, cx| {
            window.click("0-0", cx);
            window.render_frame(cx);
            window.click("0-1", cx);
            window.render_frame(cx);
            window.within("settings-theme").click(1usize, cx);
            window.render_frame(cx);
        })
        .unwrap();
        assert!(cx.update(|cx| gpui_kit::component::Theme::global(cx).is_dark()));
        cx.update_window(harness.handle, |_, window, cx| {
            window.press("escape", cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert!(cx.update(|cx| harness.app.read(cx).settings.is_none()));
        // Opening Models asks Goose for its providers; it never sends a prompt.
        assert!(matches!(harness.next(), Command::Providers(_)));
        assert!(harness.commands.try_recv().is_err());
    }

    #[gpui_kit::test]
    fn the_composer_sends_what_is_typed(cx: &mut TestAppContext) {
        let harness = open(cx);
        harness.type_and_send(cx, "hello");
        let Command::Prompt {
            turn,
            session,
            text,
        } = harness.next()
        else {
            panic!("expected a prompt");
        };
        assert_eq!(session, SESSION);
        assert_eq!(text, "hello");
        let _ = turn;
        assert_eq!(harness.state(cx), AppState::Prompting);
        assert_eq!(harness.draft(cx), "");
    }

    #[gpui_kit::test]
    fn escape_keeps_the_next_permission_visible(cx: &mut TestAppContext) {
        let harness = open(cx);
        let (first, mut first_reply) = fixtures::permission(SESSION);
        let (second, mut second_reply) = fixtures::permission(SESSION);
        harness.send(first, cx);
        harness.send(second, cx);
        cx.update_window(harness.handle, |_, window, cx| {
            window.render_frame(cx);
            window.press("escape", cx);
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();
        first_reply.assert_cancelled();
        second_reply.assert_pending();
        cx.update_window(harness.handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("permission-allow", cx);
        })
        .unwrap();
        cx.run_until_parked();
        second_reply.assert_selected("allow");
    }

    #[gpui_kit::test]
    fn restoring_a_failed_prompt_preserves_new_input(cx: &mut TestAppContext) {
        let harness = open_with(cx, false);
        harness.disconnected(cx);
        harness.type_and_send(cx, "original");
        let request = harness.create_request();
        cx.update_window(harness.handle, |_, window, cx| {
            window.render_frame(cx);
            window.input("next draft", cx);
        })
        .unwrap();
        harness.send(
            BackendEvent::Session(SessionEvent::CreateFailed {
                request,
                message: "failed".into(),
            }),
            cx,
        );
        assert_eq!(harness.draft(cx), "original\n\nnext draft");
    }

    #[gpui_kit::test]
    fn running_turn_keeps_the_input_until_it_finishes(cx: &mut TestAppContext) {
        let harness = open(cx);
        harness.type_and_send(cx, "first");
        let Command::Prompt { turn, .. } = harness.next() else {
            panic!("expected a prompt");
        };

        harness.type_and_send(cx, "second");
        cx.update_window(harness.handle, |_, window, cx| {
            window.dispatch_action(Box::new(crate::general::keys::NewSession), cx);
        })
        .unwrap();
        assert!(harness.commands.try_recv().is_err());

        harness.send(fixtures::finished(SESSION, turn), cx);
        assert_eq!(harness.state(cx), AppState::Idle);
        cx.update_window(harness.handle, |_, window, cx| {
            window.render_frame(cx);
            window.press("enter", cx);
        })
        .unwrap();
        let Command::Prompt { session, text, .. } = harness.next() else {
            panic!("expected a prompt");
        };
        assert_eq!(session, SESSION);
        assert_eq!(text, "second");
    }

    #[gpui_kit::test]
    fn stop_cancels_the_running_turn(cx: &mut TestAppContext) {
        let harness = open(cx);
        harness.type_and_send(cx, "hello");
        assert!(matches!(harness.next(), Command::Prompt { .. }));
        cx.update_window(harness.handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("submit", cx);
        })
        .unwrap();
        assert_eq!(harness.next(), Command::Cancel(SESSION.into()));
    }

    #[gpui_kit::test]
    fn choosing_a_permission_answers_with_its_option_id(cx: &mut TestAppContext) {
        let harness = open(cx);
        let (event, mut reply) = fixtures::permission(SESSION);
        harness.send(event, cx);
        cx.update_window(harness.handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("permission-allow", cx);
        })
        .unwrap();
        cx.run_until_parked();
        reply.assert_selected("allow");
        assert!(harness.commands.try_recv().is_err());
        assert!(cx.update(|cx| harness.app.read(cx).permission.is_none()));
    }

    #[gpui_kit::test]
    fn cancelling_a_permission_does_not_cancel_the_turn(cx: &mut TestAppContext) {
        let harness = open(cx);
        harness.type_and_send(cx, "hello");
        assert!(matches!(harness.next(), Command::Prompt { .. }));

        let (event, mut reply) = fixtures::permission(SESSION);
        harness.send(event, cx);
        cx.update_window(harness.handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("permission-cancel", cx);
        })
        .unwrap();
        cx.run_until_parked();
        reply.assert_cancelled();
        assert!(harness.commands.try_recv().is_err());
        assert_eq!(harness.state(cx), AppState::Prompting);
    }

    #[gpui_kit::test]
    fn permission_for_another_session_is_declined(cx: &mut TestAppContext) {
        let harness = open(cx);
        let (event, mut reply) = fixtures::permission("other-session");
        harness.send(event, cx);
        reply.assert_cancelled();
        assert!(harness.commands.try_recv().is_err());
        assert!(cx.update(|cx| harness.app.read(cx).permission.is_none()));
    }

    #[gpui_kit::test]
    fn pending_permissions_are_answered_one_at_a_time(cx: &mut TestAppContext) {
        let harness = open(cx);
        let (first, mut first_reply) = fixtures::permission(SESSION);
        let (second, mut second_reply) = fixtures::permission(SESSION);
        harness.send(first, cx);
        harness.send(second, cx);
        second_reply.assert_pending();

        cx.update_window(harness.handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("permission-allow", cx);
        })
        .unwrap();
        cx.run_until_parked();
        first_reply.assert_selected("allow");
        assert!(cx.update(|cx| harness.app.read(cx).permission.is_some()));

        cx.update_window(harness.handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("permission-reject", cx);
        })
        .unwrap();
        cx.run_until_parked();
        second_reply.assert_selected("reject");
        assert!(cx.update(|cx| harness.app.read(cx).permission.is_none()));
    }

    #[gpui_kit::test]
    fn a_failed_load_keeps_the_current_conversation(cx: &mut TestAppContext) {
        let harness = open(cx);
        harness.send(history(SESSION, "current answer"), cx);
        assert_eq!(harness.messages(cx).len(), 1);

        let request = harness.load("session-b", cx);
        harness.send(history("session-b", "stale history"), cx);
        harness.send(
            BackendEvent::Session(SessionEvent::LoadFailed {
                request,
                id: SessionId::new("session-b"),
                message: "load failed".into(),
            }),
            cx,
        );

        assert_eq!(harness.state(cx), AppState::Idle);
        let messages = harness.messages(cx);
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].text(), "current answer");
        assert_eq!(harness.session_id(cx), Some(SessionId::new(SESSION)));
    }

    #[gpui_kit::test]
    fn a_successful_load_commits_the_streamed_history(cx: &mut TestAppContext) {
        let harness = open(cx);
        harness.send(history(SESSION, "current answer"), cx);

        let request = harness.load("session-b", cx);
        harness.send(history("session-b", "loaded history"), cx);
        assert_eq!(harness.state(cx), AppState::LoadingSession);
        harness.opened(request, "session-b", cx);

        assert_eq!(harness.state(cx), AppState::Idle);
        let messages = harness.messages(cx);
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].text(), "loaded history");
        assert_eq!(harness.session_id(cx), Some(SessionId::new("session-b")));
    }

    #[gpui_kit::test]
    fn a_load_still_needs_an_agent_command(cx: &mut TestAppContext) {
        let harness = open(cx);
        let sessions = cx.update(|cx| harness.app.read(cx).sessions.clone());
        sessions.update(cx, |sessions, _| {
            sessions.load(SessionId::new("session-b")).unwrap()
        });
        assert!(matches!(
            harness.next(),
            Command::Load { id, .. } if id == "session-b"
        ));
    }

    #[gpui_kit::test]
    fn wings_starts_without_touching_the_agent(cx: &mut TestAppContext) {
        let harness = open_with(cx, false);
        cx.update_window(harness.handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        assert_eq!(harness.state(cx), AppState::Idle);
        assert!(harness.commands.try_recv().is_err());
        assert!(harness.session_id(cx).is_none());
    }

    #[gpui_kit::test]
    fn the_first_message_starts_the_agent_and_then_prompts(cx: &mut TestAppContext) {
        let harness = open_with(cx, false);
        harness.type_and_send(cx, "hello");

        // No session yet, so the draft becomes a session request.
        let request = harness.create_request();
        assert_eq!(harness.state(cx), AppState::CreatingSession);

        harness.send(
            BackendEvent::Session(SessionEvent::Created {
                request,
                id: SessionId::new("session"),
                options: Vec::new(),
            }),
            cx,
        );

        // The buffered draft is sent as soon as the session exists.
        let Command::Prompt {
            turn,
            session,
            text,
        } = harness.next()
        else {
            panic!("expected a prompt");
        };
        assert_eq!(session, SESSION);
        assert_eq!(text, "hello");
        assert_eq!(harness.state(cx), AppState::Prompting);
        harness.send(fixtures::finished(SESSION, turn), cx);
        assert_eq!(harness.state(cx), AppState::Idle);
    }

    #[gpui_kit::test]
    fn a_failed_session_start_returns_the_draft(cx: &mut TestAppContext) {
        let harness = open_with(cx, false);
        harness.type_and_send(cx, "keep me");
        let request = harness.create_request();

        harness.send(
            BackendEvent::Session(SessionEvent::CreateFailed {
                request,
                message: "no provider".into(),
            }),
            cx,
        );
        harness.disconnected(cx);

        assert_eq!(harness.state(cx), AppState::Disconnected);
        assert_eq!(harness.draft(cx), "keep me");
    }

    #[gpui_kit::test]
    fn a_message_after_a_dropped_connection_resumes_the_session(cx: &mut TestAppContext) {
        let harness = open(cx);
        harness.disconnected(cx);

        harness.type_and_send(cx, "again");
        // The session the user was in is loaded again instead of a new one.
        assert!(matches!(
            harness.next(),
            Command::Load { id, .. } if id == SESSION
        ));
        let request = cx.update(|cx| harness.app.read(cx).sessions.clone());
        let request = cx.update(|cx| request.read(cx).pending_request());
        harness.opened(request, SESSION, cx);
        let Command::Prompt { session, text, .. } = harness.next() else {
            panic!("expected a prompt");
        };
        assert_eq!(session, SESSION);
        assert_eq!(text, "again");
    }

    fn listed(request: RequestId) -> BackendEvent {
        BackendEvent::Session(SessionEvent::Listed {
            request,
            next_cursor: None,
            sessions: vec![
                SessionInfo::new(SessionId::new("first"), std::path::PathBuf::from("/wings"))
                    .title("First chat"),
                SessionInfo::new(SessionId::new("second"), std::path::PathBuf::from("/wings"))
                    .title("Second chat"),
            ],
        })
    }

    #[gpui_kit::test]
    fn the_picker_lists_stored_sessions_and_loads_one(cx: &mut TestAppContext) {
        let harness = open(cx);
        cx.update_window(harness.handle, |_, window, cx| {
            window.render_frame(cx);
            window.dispatch_action(Box::new(crate::general::keys::OpenSessions), cx);
            window.render_frame(cx);
        })
        .unwrap();
        // Opening the dialog asks the agent for what it has stored.
        let Command::List { request } = harness.next() else {
            panic!("expected a listing request");
        };
        harness.send(listed(request), cx);

        cx.update_window(harness.handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("session-second", cx);
        })
        .unwrap();
        let Command::Load { request, id } = harness.next() else {
            panic!("expected a load request");
        };
        assert_eq!(id, "second");
        assert!(cx.update(|cx| harness.app.read(cx).picker.is_none()));

        harness.send(history("second", "stored answer"), cx);
        harness.opened(request, "second", cx);
        assert_eq!(harness.state(cx), AppState::Idle);
        assert_eq!(harness.messages(cx)[0].text(), "stored answer");
    }

    #[gpui_kit::test]
    fn escape_closes_the_picker_without_cancelling_the_turn(cx: &mut TestAppContext) {
        let harness = open(cx);
        harness.type_and_send(cx, "hello");
        assert!(matches!(harness.next(), Command::Prompt { .. }));

        cx.update_window(harness.handle, |_, window, cx| {
            window.render_frame(cx);
            window.dispatch_action(Box::new(crate::general::keys::OpenSessions), cx);
            window.render_frame(cx);
        })
        .unwrap();
        harness.next();
        cx.update_window(harness.handle, |_, window, cx| {
            window.press("escape", cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert!(cx.update(|cx| harness.app.read(cx).picker.is_none()));
        assert_eq!(harness.state(cx), AppState::Prompting);
        assert!(harness.commands.try_recv().is_err());
    }

    #[gpui_kit::test]
    fn a_streamed_chunk_keeps_the_views_it_does_not_touch(cx: &mut TestAppContext) {
        let harness = open(cx);
        harness.type_and_send(cx, "first");
        let Command::Prompt { turn, .. } = harness.next() else {
            panic!("expected a prompt");
        };
        harness.send(history(SESSION, "answer one"), cx);
        harness.send(fixtures::finished(SESSION, turn), cx);
        harness.type_and_send(cx, "second");
        let _ = harness.next();
        harness.send(history(SESSION, "answer "), cx);

        let untouched = cx.update(|cx| {
            let screen = harness.app.read(cx).chat_screen.read(cx);
            assert_eq!(screen.views().len(), 4);
            screen.views()[..3].to_vec()
        });

        harness.send(history(SESSION, "two"), cx);
        cx.update(|cx| {
            let screen = harness.app.read(cx).chat_screen.read(cx);
            assert_eq!(screen.views().len(), 4);
            for (index, view) in untouched.iter().enumerate() {
                assert_eq!(&screen.views()[index], view, "view {index} was rebuilt");
            }
            assert_eq!(screen.views()[3].read(cx).message.text(), "answer two");
        });
    }

    #[gpui_kit::test]
    fn the_picker_navigates_with_the_keyboard_and_filters(cx: &mut TestAppContext) {
        let harness = open(cx);
        cx.update_window(harness.handle, |_, window, cx| {
            window.render_frame(cx);
            window.dispatch_action(Box::new(crate::general::keys::OpenSessions), cx);
            window.render_frame(cx);
        })
        .unwrap();
        let Command::List { request } = harness.next() else {
            panic!("expected a listing request");
        };
        harness.send(listed(request), cx);
        cx.update_window(harness.handle, |_, window, cx| window.render_frame(cx))
            .unwrap();

        // Down selects the second session; Enter opens it.
        cx.update_window(harness.handle, |_, window, cx| {
            window.press("down", cx);
            window.press("enter", cx);
        })
        .unwrap();
        assert!(matches!(
            harness.next(),
            Command::Load { id, .. } if id == "second"
        ));

        // Search narrows the list: "first" leaves one row, Enter opens it.
        cx.update_window(harness.handle, |_, window, cx| {
            window.dispatch_action(Box::new(crate::general::keys::OpenSessions), cx);
            window.render_frame(cx);
        })
        .unwrap();
        let Command::List { request } = harness.next() else {
            panic!("expected a listing request");
        };
        harness.send(listed(request), cx);
        cx.update_window(harness.handle, |_, window, cx| {
            window.render_frame(cx);
            window.input("first", cx);
            window.render_frame(cx);
            window.press("enter", cx);
        })
        .unwrap();
        assert!(matches!(
            harness.next(),
            Command::Load { id, .. } if id == "first"
        ));
    }

    #[gpui_kit::test]
    fn a_promoted_request_replaces_the_dialog(cx: &mut TestAppContext) {
        let harness = open(cx);
        // A request for the shown session is on screen.
        let (first, mut first_reply) = fixtures::permission(SESSION);
        harness.send(first, cx);
        let shown = cx.update(|cx| harness.app.read(cx).permission_id);
        assert!(shown.is_some());
        first_reply.assert_pending();

        // Answering the dialog clears the id it was opened for.
        cx.update_window(harness.handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("permission-cancel", cx);
        })
        .unwrap();
        cx.run_until_parked();
        first_reply.assert_cancelled();
        assert!(cx.update(|cx| harness.app.read(cx).permission_id.is_none()));
    }

    #[gpui_kit::test]
    fn a_dialog_for_a_replaced_request_is_not_answered(cx: &mut TestAppContext) {
        use crate::general::acp::PermissionId;

        let harness = open(cx);
        let (first, mut first_reply) = fixtures::permission(SESSION);
        harness.send(first, cx);
        let shown = cx
            .update(|cx| harness.app.read(cx).permission_id)
            .expect("a dialog is open");

        // A late callback names the request it was opened for. Give it an id that
        // is not the one on screen any more: nothing may be answered.
        let stale = PermissionId::new(9999);
        assert_ne!(stale, shown);
        cx.update_window(harness.handle, |_, window, cx| {
            harness.app.update(cx, |app, cx| {
                app.resolve_permission(stale, Some("allow".into()), window, cx)
            });
        })
        .unwrap();
        first_reply.assert_pending();
    }

    #[gpui_kit::test]
    fn a_failed_resume_returns_the_draft_and_never_sends_it_elsewhere(cx: &mut TestAppContext) {
        let harness = open(cx);
        harness.disconnected(cx);
        harness.type_and_send(cx, "keep me");

        // The resume request fails: the draft comes back.
        let Command::Load { request, id } = harness.next() else {
            panic!("expected a load request");
        };
        assert_eq!(id, SESSION);
        harness.send(
            BackendEvent::Session(SessionEvent::LoadFailed {
                request,
                id: SessionId::new(SESSION),
                message: "reload failed".into(),
            }),
            cx,
        );
        assert_eq!(harness.draft(cx), "keep me");

        // Starting a new session must not resend the stale prompt.
        cx.update_window(harness.handle, |_, window, cx| {
            window.render_frame(cx);
            window.dispatch_action(Box::new(crate::general::keys::NewSession), cx);
        })
        .unwrap();
        let request = harness.create_request();
        harness.send(
            BackendEvent::Session(SessionEvent::Created {
                request,
                id: SessionId::new("fresh"),
                options: Vec::new(),
            }),
            cx,
        );
        assert!(
            harness.commands.try_recv().is_err(),
            "the stale draft must not be sent into a new session"
        );
    }
}
