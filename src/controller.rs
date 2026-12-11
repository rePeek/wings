use crate::client::{AgentClient, AgentEvent};
use crate::keys::{Dismiss, NewSession, OpenSettings};
use crate::screen::chat::{ChatEvent, ChatScreen};
use crate::screen::main::MainScreen;
use crate::screen::permission::{PermissionDialog, PermissionEvent};
use crate::screen::settings::ModelsState;
use crate::screen::settings::SettingsScreen;
use crate::session::{Session, SessionEffect};
use gpui_kit::{component::WindowExt, *};
/// Routes application events and owns UI lifecycles; Session owns business state.
pub struct Controller {
    session: Session,
    main: Entity<MainScreen>,
    chat: Entity<ChatScreen>,
    models: Entity<ModelsState>,
    settings: Option<Entity<SettingsScreen>>,
    dialog: Option<Entity<PermissionDialog>>,
    dialog_subscription: Option<Subscription>,

    _chat_subscription: Subscription,
    _updates: Task<()>,
    _quit: Subscription,
}

impl Controller {
    pub fn new(client: AgentClient, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let chat = cx.new(|cx| ChatScreen::new(window, cx));
        let chat_subscription =
            cx.subscribe_in(&chat, window, |this, _, event, window, cx| match event {
                ChatEvent::Send(text) => this.send_prompt(text.clone(), window, cx),
                ChatEvent::Cancel => this.cancel(window, cx),
            });

        let quit = cx.on_app_quit(move |this: &mut Self, _| {
            this.session.shutdown();
            let done = client.closed.clone();
            async move {
                let _ = done.recv().await;
            }
        });

        let task = cx.spawn_in(window, async move |owner, cx| {
            while let Ok(event) = client.events.recv().await {
                let updated = owner.update_in(cx, |this, window, cx| {
                    this.receive(event, window, cx);
                });
                if updated.is_err() {
                    return;
                }
            }
            let _ = owner.update_in(cx, |this, window, cx| {
                this.receive(AgentEvent::Disconnected, window, cx);
            });
        });

        let models = cx.new(|_| ModelsState::new(client.commands.clone()));
        let mut app = Self {
            session: Session::new(client.commands),
            models,
            main: cx.new(|_| MainScreen::new(chat.clone())),
            chat,
            settings: None,
            dialog: None,
            dialog_subscription: None,
            _chat_subscription: chat_subscription,
            _updates: task,
            _quit: quit,
        };
        // The composer must be usable before any agent event arrives.
        app.refresh(cx);
        app
    }

    fn apply_effects(
        &mut self,
        effects: Vec<SessionEffect>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for effect in effects {
            match effect {
                SessionEffect::ClearDraft => self
                    .chat
                    .update(cx, |chat, cx| chat.clear_input(window, cx)),
                SessionEffect::RestoreDraft(text) => self
                    .chat
                    .update(cx, |chat, cx| chat.restore_draft(text, window, cx)),
                SessionEffect::ShowPermission => self.show_next_permission(window, cx),
                SessionEffect::ClosePermission => {
                    if self.dialog.take().is_some() {
                        self.dialog_subscription = None;
                        window.close_dialog(cx);
                    }
                }
            }
        }
        self.refresh(cx);
        cx.notify();
    }
    fn receive(&mut self, event: AgentEvent, window: &mut Window, cx: &mut Context<Self>) {
        if let AgentEvent::DeviceCode(code) = event {
            self.models
                .update(cx, |models, cx| models.set_device_code(Some(code), cx));
            return;
        }
        let effects = self.session.receive(event);
        self.apply_effects(effects, window, cx);
    }
    fn send_prompt(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings.is_some() {
            return;
        }
        self.sync_provider(cx);
        let effects = self.session.send(text);
        self.apply_effects(effects, window, cx);
    }
    /// Tells the session which provider Goose should use for its next session.
    fn sync_provider(&mut self, cx: &mut Context<Self>) {
        let provider = self.models.read(cx).selected_provider();
        self.session.set_provider(provider);
    }
    fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let effects = self.session.cancel();
        self.apply_effects(effects, window, cx);
    }
    fn new_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings.is_some() {
            return;
        }
        self.sync_provider(cx);
        let effects = self.session.new_session();
        self.apply_effects(effects, window, cx);
    }
    /// Mirrors authoritative application state into the conversation screen.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.chat.update(cx, |chat, cx| {
            chat.sync(&self.session.conversation().rows, cx);
            chat.set_state(
                crate::screen::chat::ChatState {
                    state: self.session.state(),
                    has_session: self.session.id().is_some(),
                    error: self.session.error().map(Into::into),
                },
                cx,
            );
        });
    }

    fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Keep one application overlay active; permission requests take priority.
        if !self.session.state().is_ready() || self.settings.is_some() || self.dialog.is_some() {
            return;
        }

        let models = self.models.clone();
        let settings = cx.new(|cx| SettingsScreen::new(models, cx));
        let weak = cx.entity().downgrade();
        SettingsScreen::open(settings.clone(), window, cx, move |_, cx| {
            if let Some(owner) = weak.upgrade() {
                owner.update(cx, |this, cx| {
                    this.settings = None;
                    cx.notify();
                });
            }
        });
        self.models.update(cx, |models, cx| models.refresh(cx));
        self.settings = Some(settings);
        cx.notify();
    }

    fn close_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings.take().is_some() {
            window.close_dialog(cx);
            cx.notify();
        }
    }

    fn show_next_permission(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog.is_some() {
            return;
        }
        if let Some(permission) = self.session.permission() {
            let description = permission.description().to_owned();
            let options = permission.options();
            self.close_settings(window, cx);
            let dialog = cx.new(|_| PermissionDialog::new(description.into(), options));
            self.dialog_subscription =
                Some(
                    cx.subscribe_in(&dialog, window, |this, _, event, window, cx| {
                        let selection = match event {
                            PermissionEvent::Select(id) => Some(id.clone()),
                            PermissionEvent::Cancel => None,
                        };
                        this.resolve_permission(selection, window, cx);
                    }),
                );
            let weak = cx.entity().downgrade();
            PermissionDialog::open(dialog.clone(), window, cx, move |window, cx| {
                if let Some(owner) = weak.upgrade() {
                    owner.update(cx, |this, cx| this.resolve_permission(None, window, cx));
                }
            });
            self.dialog = Some(dialog);
        }
    }

    fn resolve_permission(
        &mut self,
        selection: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let effects = self.session.resolve_permission(selection);
        self.apply_effects(effects, window, cx);
    }

    fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The topmost overlay owns Escape; dismissing it never cancels the turn.
        if self.dialog.is_some() {
            self.resolve_permission(None, window, cx);
            return;
        }
        if self.settings.is_some() {
            self.close_settings(window, cx);
            return;
        }
        self.cancel(window, cx);
    }
}

impl Render for Controller {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .on_action(cx.listener(|this, _: &Dismiss, window, cx| this.dismiss(window, cx)))
            .on_action(cx.listener(|this, _: &NewSession, window, cx| this.new_session(window, cx)))
            .on_action(
                cx.listener(|this, _: &OpenSettings, window, cx| this.open_settings(window, cx)),
            )
            .child(self.main.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::Controller;
    use crate::client::{AgentClient, AgentCommand, AgentEvent, fixtures};
    use crate::session::SessionState as AppState;
    use agent_client_protocol::schema::v1::{
        ContentChunk, SessionId, SessionNotification, SessionUpdate,
    };
    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{AnyWindowHandle, AppContext, Entity, TestAppContext, WindowOptions};

    struct Harness {
        handle: AnyWindowHandle,
        app: Entity<Controller>,
        commands: async_channel::Receiver<AgentCommand>,
        events: async_channel::Sender<AgentEvent>,
    }

    fn open(cx: &mut TestAppContext) -> Harness {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::keys::bind_keys(cx);
        });
        let (commands_tx, commands) = async_channel::unbounded();
        let (events, events_rx) = async_channel::unbounded();
        let (_closed, closed) = async_channel::unbounded();
        let client = AgentClient {
            commands: commands_tx,
            events: events_rx,
            closed,
        };
        let (handle, app) = cx
            .update(|cx| {
                gpui_kit::open_window(WindowOptions::default(), cx, move |window, cx| {
                    cx.new(|cx| Controller::new(client, window, cx))
                })
            })
            .unwrap();
        let harness = Harness {
            handle,
            app,
            commands,
            events,
        };
        harness.send(AgentEvent::Loaded("session".into()), cx);
        harness
    }

    impl Harness {
        fn send(&self, event: AgentEvent, cx: &mut TestAppContext) {
            self.events.send_blocking(event).unwrap();
            cx.run_until_parked();
        }

        fn next(&self) -> AgentCommand {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
            loop {
                if let Ok(command) = self.commands.try_recv() {
                    return command;
                }
                assert!(std::time::Instant::now() < deadline, "no command within 1s");
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }

        fn state(&self, cx: &mut TestAppContext) -> AppState {
            cx.update(|cx| self.app.read(cx).session.state())
        }

        fn rows(&self, cx: &mut TestAppContext) -> Vec<crate::conversation::Row> {
            cx.update(|cx| self.app.read(cx).session.conversation().rows.clone())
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

    fn history(session: &str, text: &str) -> AgentEvent {
        AgentEvent::Update(SessionNotification::new(
            SessionId::new(session.to_owned()),
            SessionUpdate::AgentMessageChunk(ContentChunk::new(text.to_owned().into())),
        ))
    }

    #[gpui_kit::test]
    fn settings_opens_and_closes_without_agent_commands(cx: &mut TestAppContext) {
        let harness = open(cx);
        cx.update_window(harness.handle, |_, window, cx| {
            window.render_frame(cx);
            window.dispatch_action(Box::new(crate::keys::OpenSettings), cx);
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
        assert!(matches!(harness.next(), AgentCommand::Providers(_)));
        assert!(harness.commands.try_recv().is_err());
    }

    #[gpui_kit::test]
    fn the_composer_sends_what_is_typed(cx: &mut TestAppContext) {
        let harness = open(cx);
        harness.type_and_send(cx, "hello");
        assert_eq!(
            harness.next(),
            AgentCommand::Prompt {
                session: "session".into(),
                text: "hello".into()
            }
        );
        assert_eq!(harness.state(cx), AppState::Prompting);
        assert!(cx.update(|cx| harness.app.read(cx).chat.read(cx).draft(cx).is_empty()));
    }

    #[gpui_kit::test]
    fn escape_keeps_the_next_permission_visible(cx: &mut TestAppContext) {
        let harness = open(cx);
        let (first, mut first_reply) = fixtures::permission("session");
        let (second, mut second_reply) = fixtures::permission("session");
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
        let harness = open(cx);
        harness.send(AgentEvent::Disconnected, cx);
        harness.type_and_send(cx, "original");
        assert_eq!(harness.next(), AgentCommand::New { provider: None });
        cx.update_window(harness.handle, |_, window, cx| {
            window.render_frame(cx);
            window.input("next draft", cx);
        })
        .unwrap();
        harness.send(
            AgentEvent::Error {
                operation: crate::client::AgentOperation::NewSession,
                message: "failed".into(),
            },
            cx,
        );
        assert_eq!(
            cx.update(|cx| harness.app.read(cx).chat.read(cx).draft(cx)),
            "original\n\nnext draft"
        );
    }

    #[gpui_kit::test]
    fn running_turn_keeps_the_input_until_it_finishes(cx: &mut TestAppContext) {
        let harness = open(cx);
        harness.type_and_send(cx, "first");
        assert!(matches!(harness.next(), AgentCommand::Prompt { .. }));

        harness.type_and_send(cx, "second");
        cx.update_window(harness.handle, |_, window, cx| {
            window.dispatch_action(Box::new(crate::keys::NewSession), cx);
        })
        .unwrap();
        assert!(harness.commands.try_recv().is_err());

        harness.send(fixtures::finished("session"), cx);
        assert_eq!(harness.state(cx), AppState::Idle);
        cx.update_window(harness.handle, |_, window, cx| {
            window.render_frame(cx);
            window.press("enter", cx);
        })
        .unwrap();
        assert_eq!(
            harness.next(),
            AgentCommand::Prompt {
                session: "session".into(),
                text: "second".into()
            }
        );
    }

    #[gpui_kit::test]
    fn stop_cancels_the_running_turn(cx: &mut TestAppContext) {
        let harness = open(cx);
        harness.type_and_send(cx, "hello");
        assert!(matches!(harness.next(), AgentCommand::Prompt { .. }));
        cx.update_window(harness.handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("submit", cx);
        })
        .unwrap();
        assert_eq!(harness.next(), AgentCommand::Cancel("session".into()));
    }

    #[gpui_kit::test]
    fn choosing_a_permission_answers_with_its_option_id(cx: &mut TestAppContext) {
        let harness = open(cx);
        let (event, mut reply) = fixtures::permission("session");
        harness.send(event, cx);
        cx.update_window(harness.handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("permission-allow", cx);
        })
        .unwrap();
        cx.run_until_parked();
        reply.assert_selected("allow");
        assert!(harness.commands.try_recv().is_err());
        assert!(cx.update(|cx| harness.app.read(cx).dialog.is_none()));
    }

    #[gpui_kit::test]
    fn cancelling_a_permission_does_not_cancel_the_turn(cx: &mut TestAppContext) {
        let harness = open(cx);
        harness.type_and_send(cx, "hello");
        assert!(matches!(harness.next(), AgentCommand::Prompt { .. }));

        let (event, mut reply) = fixtures::permission("session");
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
        assert!(cx.update(|cx| harness.app.read(cx).dialog.is_none()));
    }

    #[gpui_kit::test]
    fn pending_permissions_are_answered_one_at_a_time(cx: &mut TestAppContext) {
        let harness = open(cx);
        let (first, mut first_reply) = fixtures::permission("session");
        let (second, mut second_reply) = fixtures::permission("session");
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
        assert!(cx.update(|cx| harness.app.read(cx).dialog.is_some()));

        cx.update_window(harness.handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("permission-reject", cx);
        })
        .unwrap();
        cx.run_until_parked();
        second_reply.assert_selected("reject");
        assert!(cx.update(|cx| harness.app.read(cx).dialog.is_none()));
    }

    #[gpui_kit::test]
    fn a_failed_load_keeps_the_current_conversation(cx: &mut TestAppContext) {
        let harness = open(cx);
        harness.send(history("session", "current answer"), cx);
        assert_eq!(harness.rows(cx).len(), 1);

        harness.send(AgentEvent::Loading("session-b".into()), cx);
        harness.send(history("session-b", "stale history"), cx);
        harness.send(
            AgentEvent::Error {
                operation: crate::client::AgentOperation::LoadSession,
                message: "load failed".into(),
            },
            cx,
        );

        assert_eq!(harness.state(cx), AppState::Idle);
        let rows = harness.rows(cx);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].text, "current answer");
        assert_eq!(
            cx.update(|cx| harness.app.read(cx).session.id().cloned()),
            Some(SessionId::new("session"))
        );
    }

    #[gpui_kit::test]
    fn a_successful_load_commits_the_streamed_history(cx: &mut TestAppContext) {
        let harness = open(cx);
        harness.send(history("session", "current answer"), cx);

        harness.send(AgentEvent::Loading("session-b".into()), cx);
        harness.send(history("session-b", "loaded history"), cx);
        assert_eq!(harness.state(cx), AppState::LoadingSession);
        harness.send(AgentEvent::Loaded("session-b".into()), cx);

        assert_eq!(harness.state(cx), AppState::Idle);
        let rows = harness.rows(cx);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].text, "loaded history");
        assert_eq!(
            cx.update(|cx| harness.app.read(cx).session.id().cloned()),
            Some(SessionId::new("session-b"))
        );
    }
}

#[cfg(test)]
mod lazy_tests {
    use super::Controller;
    use crate::client::{AgentClient, AgentCommand, AgentEvent};
    use crate::session::SessionState as AppState;
    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{AppContext, Entity, TestAppContext, WindowOptions};
    use std::time::Duration;

    struct Harness {
        handle: gpui_kit::AnyWindowHandle,
        app: Entity<Controller>,
        commands: async_channel::Receiver<AgentCommand>,
        events: async_channel::Sender<AgentEvent>,
    }

    fn open(cx: &mut TestAppContext) -> Harness {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::keys::bind_keys(cx);
        });
        let (commands_tx, commands) = async_channel::unbounded();
        let (events, events_rx) = async_channel::unbounded();
        let (_closed, closed) = async_channel::unbounded();
        let client = AgentClient {
            commands: commands_tx,
            events: events_rx,
            closed,
        };
        let (handle, app) = cx
            .update(|cx| {
                gpui_kit::open_window(WindowOptions::default(), cx, move |window, cx| {
                    cx.new(|cx| Controller::new(client, window, cx))
                })
            })
            .unwrap();
        Harness {
            handle,
            app,
            commands,
            events,
        }
    }

    impl Harness {
        fn next(&self) -> AgentCommand {
            let deadline = std::time::Instant::now() + Duration::from_secs(1);
            loop {
                if let Ok(command) = self.commands.try_recv() {
                    return command;
                }
                assert!(std::time::Instant::now() < deadline, "no command within 1s");
                std::thread::sleep(Duration::from_millis(5));
            }
        }

        fn state(&self, cx: &mut TestAppContext) -> AppState {
            cx.update(|cx| self.app.read(cx).session.state())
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

    #[gpui_kit::test]
    fn wings_starts_without_touching_the_agent(cx: &mut TestAppContext) {
        let harness = open(cx);
        cx.update_window(harness.handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        assert_eq!(harness.state(cx), AppState::Idle);
        assert!(harness.commands.try_recv().is_err());
        assert!(cx.update(|cx| harness.app.read(cx).session.id().is_none()));
    }

    #[gpui_kit::test]
    fn the_first_message_starts_the_agent_and_then_prompts(cx: &mut TestAppContext) {
        let harness = open(cx);
        harness.type_and_send(cx, "hello");

        // No session yet, so the draft becomes a session request.
        assert_eq!(harness.next(), AgentCommand::New { provider: None });
        assert_eq!(harness.state(cx), AppState::CreatingSession);

        harness
            .events
            .send_blocking(AgentEvent::Loaded("session".into()))
            .unwrap();
        cx.run_until_parked();

        // The buffered draft is sent as soon as the session exists.
        assert_eq!(
            harness.next(),
            AgentCommand::Prompt {
                session: "session".into(),
                text: "hello".into()
            }
        );
        assert_eq!(harness.state(cx), AppState::Prompting);
    }

    #[gpui_kit::test]
    fn a_failed_session_start_returns_the_draft(cx: &mut TestAppContext) {
        let harness = open(cx);
        harness.type_and_send(cx, "keep me");
        assert_eq!(harness.next(), AgentCommand::New { provider: None });

        harness
            .events
            .send_blocking(AgentEvent::Error {
                operation: crate::client::AgentOperation::NewSession,
                message: "no provider".into(),
            })
            .unwrap();
        cx.run_until_parked();
        harness
            .events
            .send_blocking(AgentEvent::Disconnected)
            .unwrap();
        cx.run_until_parked();

        assert_eq!(harness.state(cx), AppState::Disconnected);
        assert_eq!(
            cx.update(|cx| harness.app.read(cx).chat.read(cx).draft(cx)),
            "keep me"
        );
    }

    #[gpui_kit::test]
    fn a_message_after_a_dropped_connection_opens_a_new_session(cx: &mut TestAppContext) {
        let harness = open(cx);
        harness
            .events
            .send_blocking(AgentEvent::Disconnected)
            .unwrap();
        cx.run_until_parked();

        harness.type_and_send(cx, "again");
        assert_eq!(harness.next(), AgentCommand::New { provider: None });
    }
}
