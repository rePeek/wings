use crate::client::{AgentClient, AgentCommand, AgentEvent, PendingPermission};
use crate::conversation::{Conversation, RowKind};
use crate::screen::chat::{ChatEvent, ChatScreen};
use crate::screen::dialog::{PermissionDialog, PermissionEvent};
use crate::screen::main;
use crate::screen::picker::{PickerEvent, SessionPicker};
use crate::screen::settings::SettingsScreen;
use crate::screen::{Dismiss, NewSession, OpenSessions, OpenSettings, PickerNext, PickerPrev};
use agent_client_protocol::schema::v1::SessionId;
use gpui_kit::{component::WindowExt, *};
use std::collections::VecDeque;

pub(crate) fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("escape", Dismiss, Some("WingsApp")),
        KeyBinding::new("ctrl-n", NewSession, Some("WingsApp")),
        KeyBinding::new("ctrl-p", OpenSessions, Some("WingsApp")),
        KeyBinding::new(
            if cfg!(target_os = "macos") { "cmd-," } else { "ctrl-," },
            OpenSettings,
            Some("WingsApp"),
        ),
        KeyBinding::new("down", PickerNext, Some("SessionPicker")),
        KeyBinding::new("up", PickerPrev, Some("SessionPicker")),
    ]);
}

/// Connection and turn state. One active session, one running turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AppState {
    Disconnected,
    Idle,
    CreatingSession,
    ListingSessions,
    LoadingSession,
    Prompting,
}

impl AppState {
    pub(crate) fn is_busy(self) -> bool {
        matches!(self, Self::Prompting)
    }

    /// The composer accepts a prompt only when no operation is already running.
    fn is_ready(self) -> bool {
        matches!(self, Self::Idle | Self::Disconnected)
    }

    fn hint_while_working(self) -> Option<&'static str> {
        match self {
            Self::CreatingSession => Some("Starting the agent…"),
            Self::LoadingSession => Some("Loading the session…"),
            Self::ListingSessions => Some("Listing sessions…"),
            Self::Prompting => Some("Generating…"),
            Self::Idle | Self::Disconnected => None,
        }
    }
}

/// Notifications for a session being loaded arrive before `session/load`
/// completes, so they are collected here until the load succeeds.
struct LoadingSession {
    id: SessionId,
    conversation: Conversation,
}

/// Coordinates the window: owns agent state and screen lifecycles, not ACP details.
pub struct WingsApp {
    commands: async_channel::Sender<AgentCommand>,

    state: AppState,
    session: Option<SessionId>,
    conversation: Conversation,
    loading: Option<LoadingSession>,
    /// Text accepted before a session existed; sent once the session arrives.
    pending_prompt: Option<String>,
    error: Option<String>,

    chat: Entity<ChatScreen>,
    settings: Option<Entity<SettingsScreen>>,
    picker: Option<Entity<SessionPicker>>,
    picker_subscription: Option<Subscription>,
    dialog: Option<Entity<PermissionDialog>>,
    dialog_subscription: Option<Subscription>,
    pending_permissions: VecDeque<PendingPermission>,
    active_permission: Option<PendingPermission>,

    _chat_subscription: Subscription,
    _updates: Task<()>,
    _quit: Subscription,
}

impl WingsApp {
    pub fn new(client: AgentClient, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let chat = cx.new(|cx| ChatScreen::new(window, cx));
        let chat_subscription = cx.subscribe_in(&chat, window, |this, _, event, window, cx| {
            match event {
                ChatEvent::Send(text) => this.send_prompt(text.clone(), window, cx),
                ChatEvent::Cancel => this.cancel(cx),
            }
            this.refresh(cx);
        });

        let quit = cx.on_app_quit(move |this: &mut Self, _| {
            this.active_permission = None;
            this.pending_permissions.clear();
            // Let a running turn stop cleanly before the connection closes.
            if this.state.is_busy()
                && let Some(session) = this.session.clone()
            {
                let _ = this
                    .commands
                    .send_blocking(AgentCommand::Cancel(session.0.to_string()));
            }
            let _ = this.commands.send_blocking(AgentCommand::Disconnect);
            let done = client.closed.clone();
            async move {
                let _ = done.recv().await;
            }
        });

        let task = cx.spawn_in(window, async move |owner, cx| {
            while let Ok(event) = client.events.recv().await {
                let updated = owner.update_in(cx, |this, window, cx| {
                    this.receive(event, window, cx);
                    this.refresh(cx);
                    cx.notify();
                });
                if updated.is_err() {
                    return;
                }
            }
            let _ = owner.update_in(cx, |this, window, cx| {
                this.receive(AgentEvent::Disconnected, window, cx);
                this.refresh(cx);
                cx.notify();
            });
        });

        let mut app = Self {
            commands: client.commands,
            state: AppState::Idle,
            session: None,
            conversation: Conversation::new(),
            loading: None,
            pending_prompt: None,
            error: None,
            chat,
            settings: None,
            picker: None,
            picker_subscription: None,
            dialog: None,
            dialog_subscription: None,
            pending_permissions: VecDeque::new(),
            active_permission: None,
            _chat_subscription: chat_subscription,
            _updates: task,
            _quit: quit,
        };
        // The composer must be usable before any agent event arrives.
        app.refresh(cx);
        app
    }

    fn receive(&mut self, event: AgentEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            AgentEvent::Loading(id) => {
                self.loading = Some(LoadingSession {
                    id: SessionId::new(id),
                    conversation: Conversation::new(),
                });
                self.state = AppState::LoadingSession;
            }
            AgentEvent::Loaded(id) => {
                let id = SessionId::new(id);
                // A loaded session keeps the history streamed during the load;
                // a new session starts from an empty transcript.
                let conversation = match self.loading.take() {
                    Some(loading) if loading.id == id => loading.conversation,
                    _ => Conversation::new(),
                };
                self.session = Some(id.clone());
                self.conversation = conversation;
                self.error = None;
                self.state = AppState::Idle;
                // The text typed before the session existed is sent now.
                if let Some(text) = self.pending_prompt.take() {
                    self.prompt(id, text, window, cx);
                }
            }
            AgentEvent::Update(notification) => {
                if let Some(loading) = self.loading.as_mut()
                    && loading.id == notification.session_id
                {
                    loading.conversation.apply(notification.update);
                    return;
                }
                if self.session.as_ref() == Some(&notification.session_id) {
                    self.conversation.apply(notification.update);
                }
            }
            AgentEvent::Sessions(sessions) => {
                self.state = AppState::Idle;
                let picker = match self.picker.clone() {
                    Some(picker) => picker,
                    None => self.open_picker(window, cx),
                };
                picker.update(cx, |picker, cx| picker.set_sessions(sessions, cx));
            }
            AgentEvent::Permission(permission) => {
                self.pending_permissions.push_back(permission);
                self.show_next_permission(window, cx);
            }
            AgentEvent::Finished(id, result) => {
                if self.session.as_ref() == Some(&SessionId::new(id)) {
                    self.state = AppState::Idle;
                    match result {
                        Err(error) => self.error = Some(error.to_string()),
                        Ok(response)
                            if response.stop_reason
                                == agent_client_protocol::schema::v1::StopReason::Cancelled =>
                        {
                            let replied = self
                                .conversation
                                .rows
                                .last()
                                .is_some_and(|row| row.kind != RowKind::User);
                            self.conversation
                                .push(RowKind::Stopped { replied }, String::new());
                        }
                        Ok(_) => {}
                    }
                }
            }
            AgentEvent::Error(error) => {
                // A failed load keeps the previous conversation; a failed turn stays visible.
                if self.state == AppState::LoadingSession {
                    self.loading = None;
                }
                if self.state == AppState::ListingSessions
                    && let Some(picker) = &self.picker
                {
                    picker.update(cx, |picker, cx| picker.set_failed(cx));
                }
                self.error = Some(error);
                // A draft accepted for a session that never arrived returns to the composer.
                self.restore_draft(window, cx);
                self.state = AppState::Idle;
            }
            AgentEvent::Disconnected => {
                self.state = AppState::Disconnected;
                // The transcript stays readable; the next message starts a new session.
                self.session = None;
                self.pending_prompt = None;
                self.loading = None;
                self.active_permission = None;
                self.pending_permissions.clear();
                self.close_picker(window, cx);
                if self.dialog.take().is_some() {
                    self.dialog_subscription = None;
                    window.close_dialog(cx);
                }
            }
        }
    }

    fn command(&mut self, command: AgentCommand) -> bool {
        if self.commands.send_blocking(command).is_ok() {
            return true;
        }
        self.state = AppState::Disconnected;
        false
    }

    /// Mirrors authoritative application state into the conversation screen.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        let busy = self.state.is_busy();
        // A disconnected window still accepts a draft: sending reconnects.
        let enabled = self.state.is_ready();
        let notice = self.error.clone().map(Into::into);
        let hint = match self.state.hint_while_working() {
            Some(hint) => Some(hint),
            None if self.state == AppState::Disconnected => {
                Some("Disconnected · press Enter to reconnect")
            }
            None if self.session.is_none() => Some("Ask anything to start a session"),
            None => None,
        }
        .filter(|_| self.conversation.rows.is_empty());
        self.chat.update(cx, |chat, cx| {
            chat.sync(&self.conversation.rows, cx);
            chat.set_state(
                crate::screen::chat::ChatState {
                    busy,
                    enabled,
                    notice,
                    hint: hint.map(Into::into),
                },
                cx,
            );
        });
    }

    /// Accepts a draft. Nothing is spawned until the first message arrives, so this
    /// starts the agent (and a session) on demand.
    fn send_prompt(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        if !self.state.is_ready() || self.settings.is_some() || text.trim().is_empty() {
            return;
        }
        self.error = None;
        self.chat
            .update(cx, |chat, cx| chat.clear_input(window, cx));
        match self.session.clone() {
            Some(session) => self.prompt(session, text, window, cx),
            None => {
                if self.command(AgentCommand::New) {
                    self.pending_prompt = Some(text);
                    self.state = AppState::CreatingSession;
                } else {
                    self.restore_draft(window, cx);
                }
            }
        }
        cx.notify();
    }

    fn prompt(
        &mut self,
        session: SessionId,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let command = AgentCommand::Prompt {
            session: session.0.to_string(),
            text: text.clone(),
        };
        if !self.command(command) {
            self.restore_draft(window, cx);
            return;
        }
        self.conversation.push_user(text);
        self.state = AppState::Prompting;
        cx.notify();
    }

    /// An accepted draft that could not be delivered goes back to the composer.
    fn restore_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = self.pending_prompt.take() {
            self.chat
                .update(cx, |chat, cx| chat.set_input(&text, window, cx));
        }
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        if !self.state.is_busy() {
            return;
        }
        if let Some(session) = self.session.clone() {
            self.command(AgentCommand::Cancel(session.0.to_string()));
        }
        self.active_permission = None;
        self.pending_permissions.clear();
        cx.notify();
    }

    fn new_session(&mut self, cx: &mut Context<Self>) {
        if !self.state.is_ready() || self.settings.is_some() {
            return;
        }
        if self.command(AgentCommand::New) {
            self.error = None;
            self.state = AppState::CreatingSession;
        }
        cx.notify();
    }

    fn open_sessions(&mut self, cx: &mut Context<Self>) {
        if !self.state.is_ready() || self.picker.is_some() || self.settings.is_some() {
            return;
        }
        if self.command(AgentCommand::List) {
            self.state = AppState::ListingSessions;
        }
        cx.notify();
    }

    fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Keep one application overlay active; permission requests take priority.
        if !self.state.is_ready()
            || self.settings.is_some()
            || self.picker.is_some()
            || self.dialog.is_some()
        {
            return;
        }

        let settings = cx.new(|_| SettingsScreen::new());
        let body = settings.clone();
        let weak = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _, _| {
            let body = body.clone();
            let weak = weak.clone();
            dialog
                .title("Settings")
                .width(px(640.))
                .centered()
                .content(move |content, _, _| content.child(body.clone()))
                .on_cancel(move |_, _, cx| {
                    // The dialog host performs the actual close.
                    if let Some(app) = weak.upgrade() {
                        app.update(cx, |app, cx| {
                            app.settings = None;
                            cx.notify();
                        });
                    }
                    true
                })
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

    fn open_picker(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<SessionPicker> {
        let picker = cx.new(|cx| SessionPicker::new(window, cx));
        self.picker_subscription =
            Some(
                cx.subscribe_in(&picker, window, |this, _, event, window, cx| {
                    let (command, next) = match event {
                        PickerEvent::Open(id) => {
                            (AgentCommand::Load(id.clone()), AppState::LoadingSession)
                        }
                        PickerEvent::New => (AgentCommand::New, AppState::CreatingSession),
                    };
                    this.close_picker(window, cx);
                    if this.state.is_ready() && this.command(command) {
                        this.state = next;
                    }
                    this.refresh(cx);
                    cx.notify();
                }),
            );
        let body = picker.clone();
        let weak = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _, _| {
            let body = body.clone();
            let weak = weak.clone();
            dialog
                .title("Sessions")
                .content(move |content, _, _| content.child(body.clone()))
                .on_cancel(move |_, window, cx| {
                    if let Some(app) = weak.upgrade() {
                        app.update(cx, |app, cx| app.close_picker(window, cx));
                    }
                    true
                })
        });
        self.picker = Some(picker.clone());
        picker
    }

    fn close_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.picker.take().is_some() {
            self.picker_subscription = None;
            window.close_dialog(cx);
        }
    }

    fn show_next_permission(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog.is_some() {
            return;
        }
        while let Some(permission) = self.pending_permissions.pop_front() {
            if self.session.as_ref().map(SessionId::to_string).as_deref()
                != Some(permission.session())
            {
                permission.select(None);
                continue;
            }
            self.close_settings(window, cx);
            let dialog = cx.new(|_| {
                PermissionDialog::new(permission.description().into(), permission.options())
            });
            self.dialog_subscription =
                Some(
                    cx.subscribe_in(&dialog, window, |this, _, event, window, cx| {
                        let selection = match event {
                            PermissionEvent::Select(id) => Some(Some(id.clone())),
                            PermissionEvent::Cancel => Some(None),
                        };
                        if let Some(selection) = selection {
                            this.resolve_permission(selection, window, cx);
                        }
                    }),
                );
            let body = dialog.clone();
            let weak = cx.entity().downgrade();
            window.open_dialog(cx, move |d, _, _| {
                let body = body.clone();
                let weak = weak.clone();
                d.title("Agent permission")
                    .content(move |content, _, _| content.child(body.clone()))
                    .on_cancel(move |_, window, cx| {
                        if let Some(app) = weak.upgrade() {
                            app.update(cx, |app, cx| app.resolve_permission(None, window, cx));
                        }
                        true
                    })
            });
            self.dialog = Some(dialog);
            self.active_permission = Some(permission);
            return;
        }
    }

    fn resolve_permission(
        &mut self,
        selection: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(permission) = self.active_permission.take() {
            permission.select(selection.as_deref());
        }
        self.dialog = None;
        self.dialog_subscription = None;
        window.close_dialog(cx);
        self.show_next_permission(window, cx);
        cx.notify();
    }

    fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The topmost overlay owns Escape; dismissing it never cancels the turn.
        if self.dialog.is_some() {
            self.resolve_permission(None, window, cx);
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
        self.cancel(cx);
    }
}

impl Render for WingsApp {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .on_action(cx.listener(|this, _: &Dismiss, window, cx| this.dismiss(window, cx)))
            .on_action(cx.listener(|this, _: &NewSession, _window, cx| this.new_session(cx)))
            .on_action(cx.listener(|this, _: &OpenSessions, _window, cx| this.open_sessions(cx)))
            .on_action(cx.listener(|this, _: &OpenSettings, window, cx| {
                this.open_settings(window, cx)
            }))
            .child(main::render(self.chat.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::{AppState, WingsApp};
    use crate::client::{AgentClient, AgentCommand, AgentEvent, fixtures};
    use agent_client_protocol::schema::v1::{
        ContentChunk, SessionId, SessionNotification, SessionUpdate,
    };
    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{AnyWindowHandle, AppContext, Entity, TestAppContext, WindowOptions};

    struct Harness {
        handle: AnyWindowHandle,
        app: Entity<WingsApp>,
        commands: async_channel::Receiver<AgentCommand>,
        events: async_channel::Sender<AgentEvent>,
    }

    fn open(cx: &mut TestAppContext) -> Harness {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::app::bind_keys(cx);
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
                    cx.new(|cx| WingsApp::new(client, window, cx))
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
            cx.update(|cx| self.app.read(cx).state)
        }

        fn rows(&self, cx: &mut TestAppContext) -> Vec<crate::conversation::Row> {
            cx.update(|cx| self.app.read(cx).conversation.rows.clone())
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
            window.dispatch_action(Box::new(crate::screen::OpenSettings), cx);
            window.render_frame(cx);
        })
        .unwrap();
        assert!(cx.update(|cx| harness.app.read(cx).settings.is_some()));
        cx.update_window(harness.handle, |_, window, cx| {
            window.click("settings-appearance", cx);
            window.render_frame(cx);
            window.click("settings-dark", cx);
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
    fn running_turn_keeps_the_input_until_it_finishes(cx: &mut TestAppContext) {
        let harness = open(cx);
        harness.type_and_send(cx, "first");
        assert!(matches!(harness.next(), AgentCommand::Prompt { .. }));

        harness.type_and_send(cx, "second");
        cx.update_window(harness.handle, |_, window, cx| {
            window.dispatch_action(Box::new(crate::screen::NewSession), cx);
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
    fn the_picker_lists_and_loads_a_session(cx: &mut TestAppContext) {
        let harness = open(cx);
        cx.update_window(harness.handle, |_, window, cx| {
            window.render_frame(cx);
            window.dispatch_action(Box::new(crate::screen::OpenSessions), cx);
        })
        .unwrap();
        assert_eq!(harness.next(), AgentCommand::List);
        assert_eq!(harness.state(cx), AppState::ListingSessions);

        harness.send(fixtures::sessions(), cx);
        assert_eq!(harness.state(cx), AppState::Idle);
        cx.update_window(harness.handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("session-session-b", cx);
        })
        .unwrap();
        assert_eq!(harness.next(), AgentCommand::Load("session-b".into()));
        assert_eq!(harness.state(cx), AppState::LoadingSession);
        assert!(cx.update(|cx| harness.app.read(cx).picker.is_none()));
    }

    #[gpui_kit::test]
    fn the_picker_opens_the_highlighted_session_with_the_keyboard(cx: &mut TestAppContext) {
        let harness = open(cx);
        harness.send(fixtures::sessions(), cx);

        cx.update_window(harness.handle, |_, window, cx| {
            window.render_frame(cx);
            window.press("down", cx);
            window.press("enter", cx);
        })
        .unwrap();
        assert_eq!(harness.next(), AgentCommand::Load("session-b".into()));
        assert_eq!(harness.state(cx), AppState::LoadingSession);
    }

    #[gpui_kit::test]
    fn a_failed_load_keeps_the_current_conversation(cx: &mut TestAppContext) {
        let harness = open(cx);
        harness.send(history("session", "current answer"), cx);
        assert_eq!(harness.rows(cx).len(), 1);

        harness.send(AgentEvent::Loading("session-b".into()), cx);
        harness.send(history("session-b", "stale history"), cx);
        harness.send(AgentEvent::Error("load failed".into()), cx);

        assert_eq!(harness.state(cx), AppState::Idle);
        let rows = harness.rows(cx);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].text, "current answer");
        assert_eq!(
            cx.update(|cx| harness.app.read(cx).session.clone()),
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
            cx.update(|cx| harness.app.read(cx).session.clone()),
            Some(SessionId::new("session-b"))
        );
    }

    #[gpui_kit::test]
    fn escape_closes_the_session_picker_without_cancelling_the_turn(cx: &mut TestAppContext) {
        let harness = open(cx);
        harness.type_and_send(cx, "hello");
        assert!(matches!(harness.next(), AgentCommand::Prompt { .. }));

        harness.send(fixtures::sessions(), cx);
        assert!(cx.update(|cx| harness.app.read(cx).picker.is_some()));

        cx.update_window(harness.handle, |_, window, cx| {
            window.render_frame(cx);
            window.press("escape", cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert!(cx.update(|cx| harness.app.read(cx).picker.is_none()));
        assert!(
            harness.commands.try_recv().is_err(),
            "dismissing must not cancel"
        );
    }
}

#[cfg(test)]
mod lazy_tests {
    use super::{AppState, WingsApp};
    use crate::client::{AgentClient, AgentCommand, AgentEvent};
    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{AppContext, Entity, TestAppContext, WindowOptions};
    use std::time::Duration;

    struct Harness {
        handle: gpui_kit::AnyWindowHandle,
        app: Entity<WingsApp>,
        commands: async_channel::Receiver<AgentCommand>,
        events: async_channel::Sender<AgentEvent>,
    }

    fn open(cx: &mut TestAppContext) -> Harness {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::app::bind_keys(cx);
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
                    cx.new(|cx| WingsApp::new(client, window, cx))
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
            cx.update(|cx| self.app.read(cx).state)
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
        assert!(cx.update(|cx| harness.app.read(cx).session.is_none()));
    }

    #[gpui_kit::test]
    fn the_first_message_starts_the_agent_and_then_prompts(cx: &mut TestAppContext) {
        let harness = open(cx);
        harness.type_and_send(cx, "hello");

        // No session yet, so the draft becomes a session request.
        assert_eq!(harness.next(), AgentCommand::New);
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
        assert_eq!(harness.next(), AgentCommand::New);

        harness
            .events
            .send_blocking(AgentEvent::Error("no provider".into()))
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
        assert_eq!(harness.next(), AgentCommand::New);
    }
}
