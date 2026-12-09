use crate::client::{AgentClient, Command, Event, PendingPermission, RowKind, SessionState};
use crate::screen::chat::{ChatEvent, ChatScreen};
use crate::screen::dialog::{PermissionDialog, PermissionEvent};
use crate::screen::main::{self, MainScreen};
use crate::screen::picker::{PickerEvent, SessionPicker};
use crate::screen::{Dismiss, NewSession, OpenSessions};
use gpui_kit::{
    component::{ActiveTheme, WindowExt},
    *,
};
use std::collections::VecDeque;

pub(crate) fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("escape", Dismiss, Some("WingsApp")),
        KeyBinding::new("ctrl-n", NewSession, Some("WingsApp")),
        KeyBinding::new("ctrl-p", OpenSessions, Some("WingsApp")),
    ]);
}

/// Coordinates the window: owns agent state and screen lifecycles, not ACP details.
pub struct WingsApp {
    commands: async_channel::Sender<Command>,
    session: Option<SessionState>,
    pending_permissions: VecDeque<PendingPermission>,
    permission: Option<Entity<PermissionDialog>>,
    picker: Option<Entity<SessionPicker>>,
    ready: bool,
    connected: bool,
    status: String,
    error: Option<String>,
    chat: Entity<ChatScreen>,
    _subscriptions: Vec<Subscription>,
    _updates: Task<()>,
    _quit: Subscription,
}

impl WingsApp {
    pub fn new(client: AgentClient, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let chat = cx.new(|cx| ChatScreen::new(window, cx));
        let chat_subscription = cx.subscribe_in(&chat, window, |this, _, event, _window, cx| {
            match event {
                ChatEvent::Send(text) => this.send_prompt(text.clone(), cx),
                ChatEvent::Cancel => this.cancel(cx),
            }
            this.refresh(cx);
        });

        let quit = cx.on_app_quit(move |this: &mut Self, _| {
            this.permission = None;
            this.pending_permissions.clear();
            let _ = this.commands.send_blocking(Command::Disconnect);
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
                this.receive(Event::Disconnected, window, cx);
                this.refresh(cx);
                cx.notify();
            });
        });

        Self {
            commands: client.commands,
            session: None,
            pending_permissions: VecDeque::new(),
            permission: None,
            picker: None,
            ready: false,
            connected: true,
            status: "Connecting…".into(),
            error: None,
            chat,
            _subscriptions: vec![chat_subscription],
            _updates: task,
            _quit: quit,
        }
    }

    fn receive(&mut self, event: Event, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            Event::Loading(id) => {
                self.session = Some(SessionState::new(id));
                self.ready = false;
                self.status = "Loading…".into();
            }
            Event::Loaded(id) => {
                if self.session.as_ref().is_none_or(|session| session.id != id) {
                    self.session = Some(SessionState::new(id));
                }
                self.ready = true;
                self.error = None;
                self.status = "Idle".into();
            }
            Event::Update(notification) => {
                if let Some(session) = self.session.as_mut() {
                    session.update_notification(notification);
                }
            }
            Event::Sessions(sessions) => {
                let picker = match &self.picker {
                    Some(picker) => Some(picker.clone()),
                    None => self.open_picker(window, cx),
                };
                if let Some(picker) = picker {
                    picker.update(cx, |picker, cx| picker.set_sessions(sessions, cx));
                }
                if self.picker.is_some() {
                    self.status = "Choose a session".into();
                }
            }
            Event::Permission(permission) => {
                self.pending_permissions.push_back(permission);
                self.show_next_permission(window, cx);
            }
            Event::Finished(id, result) => {
                if let Some(session) = self.session.as_mut().filter(|session| session.id == id) {
                    if let Some(error) = session.finish(result) {
                        self.error = Some(error);
                    }
                    self.status = "Idle".into();
                }
            }
            Event::Error(error) => {
                self.error = Some(error);
                if let Some(picker) = &self.picker {
                    picker.update(cx, |picker, cx| picker.set_failed(cx));
                }
                if !self.busy() {
                    self.ready = true;
                    self.status = "Idle".into();
                }
            }
            Event::Disconnected => {
                self.connected = false;
                self.ready = false;
                self.permission = None;
                self.pending_permissions.clear();
                self.status = if self.busy() {
                    "Disconnected · turn status unknown".into()
                } else {
                    "Disconnected".into()
                };
            }
        }
    }

    fn busy(&self) -> bool {
        self.session.as_ref().is_some_and(|session| session.busy)
    }

    fn command(&mut self, command: Command) -> bool {
        if self.commands.send_blocking(command).is_ok() {
            return true;
        }
        self.connected = false;
        self.ready = false;
        self.status = "Disconnected".into();
        false
    }

    /// Mirrors authoritative application state into the conversation screen.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        let rows = self
            .session
            .as_ref()
            .map(|session| session.rows.clone())
            .unwrap_or_default();
        let busy = self.busy();
        let enabled = self.connected && self.ready;
        self.chat.update(cx, |chat, cx| {
            chat.sync(&rows, cx);
            chat.set_state(busy, enabled, cx);
        });
    }

    fn send_prompt(&mut self, text: String, cx: &mut Context<Self>) {
        if !self.connected || !self.ready || self.busy() {
            return;
        }
        let Some(session) = self.session.as_ref() else {
            return;
        };
        let id = session.id.clone();
        if !self.command(Command::Prompt {
            session: id,
            text: text.clone(),
        }) {
            return;
        }
        if let Some(session) = self.session.as_mut() {
            session.busy = true;
            session.push(RowKind::User, text);
        }
        self.status = "Working".into();
        cx.notify();
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        if !self.connected || !self.busy() {
            return;
        }
        if let Some(session) = self.session.as_ref() {
            let id = session.id.clone();
            self.command(Command::Cancel(id));
        }
        self.pending_permissions.clear();
        self.permission = None;
        cx.notify();
    }

    fn new_session(&mut self, cx: &mut Context<Self>) {
        if !self.connected || !self.ready || self.busy() {
            return;
        }
        if self.command(Command::New) {
            self.ready = false;
            self.error = None;
            self.status = "Creating session…".into();
        }
        cx.notify();
    }

    fn load_session(&mut self, id: String, cx: &mut Context<Self>) {
        if !self.connected || self.busy() || id.is_empty() {
            return;
        }
        if self.command(Command::Load(id)) {
            self.ready = false;
            self.error = None;
            self.status = "Loading…".into();
        }
        cx.notify();
    }

    fn open_sessions(&mut self, cx: &mut Context<Self>) {
        if !self.connected || !self.ready || self.busy() || self.picker.is_some() {
            return;
        }
        if self.command(Command::List) {
            self.status = "Listing sessions…".into();
        }
        cx.notify();
    }

    fn open_picker(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<SessionPicker>> {
        if self.picker.is_some() {
            return self.picker.clone();
        }
        let picker = cx.new(|cx| SessionPicker::new(window, cx));
        let subscription = cx.subscribe_in(&picker, window, |this, _, event, window, cx| {
            match event {
                PickerEvent::Open(id) => this.load_session(id.clone(), cx),
                PickerEvent::New => this.new_session(cx),
            }
            this.picker = None;
            window.close_dialog(cx);
            cx.notify();
        });
        self._subscriptions.push(subscription);

        let content = picker.clone();
        let weak = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _, _| {
            let content = content.clone();
            let weak = weak.clone();
            dialog
                .title("Sessions")
                .content(move |body, _, _| body.child(content.clone()))
                .on_cancel(move |_, _, cx| {
                    if let Some(app) = weak.upgrade() {
                        app.update(cx, |app, cx| {
                            app.picker = None;
                            cx.notify();
                        });
                    }
                    true
                })
        });
        self.picker = Some(picker.clone());
        Some(picker)
    }

    fn show_next_permission(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.permission.is_some() {
            return;
        }
        while let Some(permission) = self.pending_permissions.pop_front() {
            let current = self
                .session
                .as_ref()
                .is_some_and(|session| session.id == permission.session());
            if !current {
                permission.select(None);
                continue;
            }
            let dialog = cx.new(|_| PermissionDialog::new(permission));
            let subscription = cx.subscribe_in(
                &dialog,
                window,
                |this, _, _: &PermissionEvent, window, cx| {
                    this.permission = None;
                    window.close_dialog(cx);
                    this.show_next_permission(window, cx);
                    cx.notify();
                },
            );
            self._subscriptions.push(subscription);

            let content = dialog.clone();
            let weak = cx.entity().downgrade();
            window.open_dialog(cx, move |d, _, _| {
                let content = content.clone();
                let weak = weak.clone();
                d.title("Agent permission")
                    .content(move |body, _, _| body.child(content.clone()))
                    .on_cancel(move |_, _, cx| {
                        if let Some(app) = weak.upgrade() {
                            app.update(cx, |app, cx| app.resolve_permission(None, cx));
                        }
                        true
                    })
            });
            self.permission = Some(dialog);
            return;
        }
    }

    fn resolve_permission(&mut self, id: Option<&str>, cx: &mut Context<Self>) {
        if let Some(dialog) = self.permission.as_ref() {
            dialog.update(cx, |dialog, cx| dialog.resolve(id, cx));
        }
    }

    fn dismiss(&mut self, cx: &mut Context<Self>) {
        // An open overlay owns Escape; dismissing it must not cancel the running turn.
        if self.permission.is_some() || self.picker.is_some() {
            return;
        }
        self.cancel(cx);
    }
}

impl Render for WingsApp {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let screen = MainScreen {
            status: self.status.clone().into(),
            error: self.error.clone().map(Into::into),
            navigation_enabled: self.connected && self.ready && !self.busy(),
        };
        div()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .on_action(cx.listener(|this, _: &Dismiss, _window, cx| this.dismiss(cx)))
            .on_action(cx.listener(|this, _: &NewSession, _window, cx| this.new_session(cx)))
            .on_action(cx.listener(|this, _: &OpenSessions, _window, cx| this.open_sessions(cx)))
            .child(main::render(screen, self.chat.clone(), cx))
    }
}

#[cfg(test)]
mod tests {
    use super::WingsApp;
    use crate::client::{AgentClient, Command, Event, fixtures};
    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{AnyWindowHandle, AppContext, TestAppContext, WindowOptions};
    use std::time::Duration;

    fn open(
        cx: &mut TestAppContext,
    ) -> (
        AnyWindowHandle,
        async_channel::Receiver<Command>,
        async_channel::Sender<Event>,
    ) {
        cx.update(gpui_kit::init);
        let (commands, requests) = async_channel::unbounded();
        let (updates, events) = async_channel::unbounded();
        let (_closed, closed) = async_channel::unbounded();
        let client = AgentClient {
            commands,
            events,
            closed,
        };
        let (handle, _) = cx
            .update(|cx| {
                gpui_kit::open_window(WindowOptions::default(), cx, move |window, cx| {
                    cx.new(|cx| WingsApp::new(client, window, cx))
                })
            })
            .unwrap();
        updates
            .send_blocking(Event::Loaded("session".into()))
            .unwrap();
        cx.run_until_parked();
        (handle, requests, updates)
    }

    fn next(requests: &async_channel::Receiver<Command>) -> Command {
        let deadline = std::time::Instant::now() + Duration::from_secs(1);
        loop {
            if let Ok(command) = requests.try_recv() {
                return command;
            }
            assert!(std::time::Instant::now() < deadline, "no command within 1s");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[gpui_kit::test]
    fn the_composer_sends_what_is_typed(cx: &mut TestAppContext) {
        let (handle, requests, _updates) = open(cx);
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.input("hello", cx);
            window.press("enter", cx);
        })
        .unwrap();
        assert_eq!(
            next(&requests),
            Command::Prompt {
                session: "session".into(),
                text: "hello".into()
            }
        );
    }

    #[gpui_kit::test]
    fn running_turn_keeps_the_input_until_it_finishes(cx: &mut TestAppContext) {
        let (handle, requests, updates) = open(cx);
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.input("first", cx);
            window.press("enter", cx);
        })
        .unwrap();
        assert!(matches!(next(&requests), Command::Prompt { .. }));

        cx.update_window(handle, |_, window, cx| {
            window.input("second", cx);
            window.press("enter", cx);
            window.dispatch_action(Box::new(crate::screen::NewSession), cx);
        })
        .unwrap();
        assert!(requests.try_recv().is_err());

        updates
            .send_blocking(fixtures::finished("session"))
            .unwrap();
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.press("enter", cx);
        })
        .unwrap();
        assert_eq!(
            next(&requests),
            Command::Prompt {
                session: "session".into(),
                text: "second".into()
            }
        );
    }

    #[gpui_kit::test]
    fn stop_cancels_the_running_turn(cx: &mut TestAppContext) {
        let (handle, requests, _updates) = open(cx);
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.input("hello", cx);
            window.press("enter", cx);
        })
        .unwrap();
        assert!(matches!(next(&requests), Command::Prompt { .. }));
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("stop", cx);
        })
        .unwrap();
        assert_eq!(next(&requests), Command::Cancel("session".into()));
    }

    #[gpui_kit::test]
    fn choosing_a_permission_answers_with_its_option_id(cx: &mut TestAppContext) {
        let (handle, requests, updates) = open(cx);
        let (event, mut reply) = fixtures::permission("session");
        updates.send_blocking(event).unwrap();
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("permission-allow", cx);
        })
        .unwrap();
        cx.run_until_parked();
        reply.assert_selected("allow");
        assert!(requests.try_recv().is_err());
    }

    #[gpui_kit::test]
    fn cancelling_a_permission_does_not_cancel_the_turn(cx: &mut TestAppContext) {
        let (handle, requests, updates) = open(cx);
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.input("hello", cx);
            window.press("enter", cx);
        })
        .unwrap();
        assert!(matches!(next(&requests), Command::Prompt { .. }));

        let (event, mut reply) = fixtures::permission("session");
        updates.send_blocking(event).unwrap();
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("permission-cancel", cx);
        })
        .unwrap();
        cx.run_until_parked();
        reply.assert_cancelled();
        assert!(requests.try_recv().is_err());
    }

    #[gpui_kit::test]
    fn permission_for_another_session_is_declined(cx: &mut TestAppContext) {
        let (_handle, requests, updates) = open(cx);
        let (event, mut reply) = fixtures::permission("other-session");
        updates.send_blocking(event).unwrap();
        cx.run_until_parked();
        reply.assert_cancelled();
        assert!(requests.try_recv().is_err());
    }

    #[gpui_kit::test]
    fn the_picker_loads_a_listed_session(cx: &mut TestAppContext) {
        let (handle, requests, updates) = open(cx);
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.dispatch_action(Box::new(crate::screen::OpenSessions), cx);
        })
        .unwrap();
        assert_eq!(next(&requests), Command::List);

        updates.send_blocking(fixtures::sessions()).unwrap();
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("session-session-b", cx);
        })
        .unwrap();
        assert_eq!(next(&requests), Command::Load("session-b".into()));
    }
}

#[cfg(test)]
mod dismissal_tests {
    use super::WingsApp;
    use crate::client::{AgentClient, Command, Event, fixtures};
    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{AppContext, TestAppContext, WindowOptions};

    #[gpui_kit::test]
    fn escape_closes_the_session_picker_without_cancelling_the_turn(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (commands, requests) = async_channel::unbounded();
        let (updates, events) = async_channel::unbounded();
        let (_closed, closed) = async_channel::unbounded();
        let client = AgentClient {
            commands,
            events,
            closed,
        };
        let (handle, app) = cx
            .update(|cx| {
                gpui_kit::open_window(WindowOptions::default(), cx, move |window, cx| {
                    cx.new(|cx| WingsApp::new(client, window, cx))
                })
            })
            .unwrap();
        updates
            .send_blocking(Event::Loaded("session".into()))
            .unwrap();
        cx.run_until_parked();

        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.input("hello", cx);
            window.press("enter", cx);
        })
        .unwrap();
        assert!(matches!(
            requests.try_recv().unwrap(),
            Command::Prompt { .. }
        ));

        updates.send_blocking(fixtures::sessions()).unwrap();
        cx.run_until_parked();
        assert!(cx.update(|cx| app.read(cx).picker.is_some()));

        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.press("escape", cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert!(cx.update(|cx| app.read(cx).picker.is_none()));
        assert!(requests.try_recv().is_err(), "dismissing must not cancel");
    }
}
