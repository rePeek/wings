use crate::client::{AgentClient, Command, Event, PendingPermission};
use crate::view::session::{RowKind, SessionState, SessionView};
use gpui_kit::{
    component::{
        ActiveTheme, Disableable, Selectable,
        button::Button,
        input::{Input, InputEvent, InputState, Textarea, TextareaState},
    },
    *,
};

actions!(wings, [SendPrompt, StopReply, NewSession, OpenSession]);
pub(crate) fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("escape", StopReply, Some("WingsApp")),
        KeyBinding::new("ctrl-n", NewSession, Some("WingsApp")),
        KeyBinding::new("ctrl-o", OpenSession, Some("WingsApp")),
    ]);
}
pub struct WingsApp {
    commands: async_channel::Sender<Command>,
    session: Option<SessionState>,
    permission: Option<PendingPermission>,
    selected: Option<String>,
    ready: bool,
    connected: bool,
    status: String,
    error: Option<String>,
    input: Entity<TextareaState>,
    session_id: Entity<InputState>,
    history: Entity<SessionView>,
    _input_subscription: Subscription,
    _updates: Task<()>,
    _quit: Subscription,
}
impl WingsApp {
    pub fn new(client: AgentClient, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder("Message the agent")
                .submit_on_enter(true)
                .auto_grow(1, 8)
        });
        let session_id = cx.new(|cx| InputState::new(window, cx).placeholder("Session ID"));
        let history = cx.new(SessionView::new);
        input.read(cx).focus_handle(cx).focus(window, cx);
        let subscription = cx.subscribe_in(&input, window, |this, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { shift: false, .. }) {
                this.send(window, cx);
            }
        });
        let quit = cx.on_app_quit(move |this: &mut Self, _| {
            this.permission = None;
            let _ = this.commands.send_blocking(Command::Disconnect);
            let done = client.closed.clone();
            async move {
                let _ = done.recv().await;
            }
        });
        let task = cx.spawn(async move |owner, cx| {
            while let Ok(event) = client.events.recv().await {
                if owner
                    .update(cx, |this: &mut Self, cx| {
                        this.receive(event);
                        this.sync_history(cx);
                        cx.notify();
                    })
                    .is_err()
                {
                    return;
                }
            }
            let _ = owner.update(cx, |this, cx| {
                this.receive(Event::Disconnected);
                cx.notify();
            });
        });
        Self {
            commands: client.commands,
            session: None,
            permission: None,
            selected: None,
            ready: false,
            connected: true,
            status: "Connecting…".into(),
            error: None,
            input,
            session_id,
            history,
            _input_subscription: subscription,
            _updates: task,
            _quit: quit,
        }
    }
    fn receive(&mut self, event: Event) {
        match event {
            Event::Loading(id) => {
                self.session = Some(SessionState::new(id));
                self.ready = false;
                self.status = "Loading…".into();
            }
            Event::Loaded(id) => {
                if self.session.as_ref().is_none_or(|s| s.id != id) {
                    self.session = Some(SessionState::new(id));
                }
                self.ready = true;
                self.status = "Idle".into();
            }
            Event::Update(notification) => {
                if let Some(s) = self.session.as_mut() {
                    s.update_notification(notification);
                }
            }
            Event::Permission(permission) => {
                if self
                    .session
                    .as_ref()
                    .is_some_and(|s| s.id == permission.session())
                {
                    self.permission = Some(permission);
                    self.selected = None;
                }
            }
            Event::Finished(id, result) => {
                if let Some(s) = self.session.as_mut().filter(|s| s.id == id) {
                    if let Some(error) = s.finish(result) {
                        self.error = Some(error);
                    }
                    self.permission = None;
                    self.selected = None;
                    self.status = "Idle".into();
                }
            }
            Event::Error(error) => {
                self.error = Some(error);
                self.ready = true;
            }
            Event::Disconnected => {
                self.connected = false;
                self.ready = false;
                self.permission = None;
                self.status = if self.busy() {
                    "Disconnected · turn status unknown"
                } else {
                    "Disconnected"
                }
                .into();
            }
        }
    }
    fn busy(&self) -> bool {
        self.session.as_ref().is_some_and(|s| s.busy)
    }
    fn command(&mut self, command: Command) -> bool {
        if self.commands.send_blocking(command).is_ok() {
            true
        } else {
            self.receive(Event::Disconnected);
            false
        }
    }
    fn sync_history(&self, cx: &mut Context<Self>) {
        let rows = self.session.as_ref().map_or(&[][..], |s| s.rows.as_slice());
        self.history
            .update(cx, |history, cx| history.sync(rows, cx));
    }
    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.connected || !self.ready {
            return;
        }
        if self.permission.is_some() {
            let Some(option) = self.selected.take() else {
                return;
            };
            if let Some(permission) = self.permission.take() {
                permission.select(&option);
            }
        } else {
            let text = self.input.read(cx).value().to_string();
            if self.busy() || text.trim().is_empty() {
                return;
            }
            let Some(session) = &self.session else {
                return;
            };
            let command = Command::Prompt {
                session: session.id.clone(),
                text: text.clone(),
            };
            if self.command(command) {
                let session = self.session.as_mut().unwrap();
                session.busy = true;
                session.push(RowKind::User, text);
                self.status = "Working".into();
                self.input
                    .update(cx, |input, cx| input.set_value("", window, cx));
                self.sync_history(cx);
            }
        }
        cx.notify();
    }
    fn stop(&mut self, cx: &mut Context<Self>) {
        if self.permission.take().is_none()
            && self.busy()
            && self.connected
            && let Some(session) = &self.session
        {
            self.command(Command::Cancel(session.id.clone()));
        }
        self.selected = None;
        cx.notify();
    }
    fn new_session(&mut self, cx: &mut Context<Self>) {
        if self.connected && self.ready && !self.busy() && self.command(Command::New) {
            self.ready = false;
            self.error = None;
            self.status = "Creating session…".into();
        }
        cx.notify();
    }
    fn open(&mut self, cx: &mut Context<Self>) {
        let id = self.session_id.read(cx).value().trim().to_owned();
        if !id.is_empty()
            && self.connected
            && self.ready
            && !self.busy()
            && self.command(Command::Load(id))
        {
            self.ready = false;
            self.error = None;
        }
        cx.notify();
    }
}
impl Render for WingsApp {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let unavailable = !self.connected || !self.ready;
        let navigation_disabled = unavailable || self.busy();
        let choices = self
            .permission
            .as_ref()
            .map(|p| p.choices())
            .unwrap_or_default();
        div()
            .key_context("WingsApp")
            .flex()
            .flex_col()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .on_action(cx.listener(|this, _: &SendPrompt, window, cx| this.send(window, cx)))
            .on_action(cx.listener(|this, _: &StopReply, _, cx| this.stop(cx)))
            .on_action(cx.listener(|this, _: &NewSession, _, cx| this.new_session(cx)))
            .on_action(cx.listener(|this, _: &OpenSession, _, cx| this.open(cx)))
            .child(
                div()
                    .p_3()
                    .flex()
                    .items_center()
                    .gap_2()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child("Wings")
                    .child(
                        Button::new("new-session")
                            .label("New session")
                            .disabled(navigation_disabled)
                            .on_click(|_, window, cx| {
                                window.dispatch_action(Box::new(NewSession), cx)
                            }),
                    )
                    .child(Input::new(&self.session_id).flex_1())
                    .child(
                        Button::new("open-session")
                            .label("Open session")
                            .disabled(navigation_disabled)
                            .on_click(|_, window, cx| {
                                window.dispatch_action(Box::new(OpenSession), cx)
                            }),
                    ),
            )
            .child(div().flex_1().min_h_0().child(self.history.clone()))
            .children(self.permission.as_ref().map(|p| {
                div()
                    .p_3()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .child("Agent permission")
                    .child(p.title().to_owned())
                    .children(choices.into_iter().map(|(id, name)| {
                        Button::new(SharedString::from(format!("permission-{id}")))
                            .label(name)
                            .selected(self.selected.as_ref() == Some(&id))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.selected = Some(id.clone());
                                cx.notify();
                            }))
                    }))
                    .child(
                        Button::new("cancel-permission").label("Cancel").on_click(
                            |_, window, cx| window.dispatch_action(Box::new(StopReply), cx),
                        ),
                    )
            }))
            .child(
                div()
                    .px_4()
                    .text_sm()
                    .text_color(cx.theme().danger)
                    .children(self.error.clone()),
            )
            .child(
                div()
                    .p_3()
                    .flex()
                    .gap_2()
                    .child(Textarea::new(&self.input).flex_1())
                    .child(
                        Button::new("send")
                            .label(if self.permission.is_some() {
                                "Confirm"
                            } else {
                                "Send"
                            })
                            .disabled(
                                unavailable
                                    || if self.permission.is_some() {
                                        self.selected.is_none()
                                    } else {
                                        self.busy()
                                    },
                            )
                            .on_click(|_, window, cx| {
                                window.dispatch_action(Box::new(SendPrompt), cx)
                            }),
                    )
                    .child(
                        Button::new("stop")
                            .label("Stop")
                            .disabled(unavailable || !self.busy())
                            .on_click(|_, window, cx| {
                                window.dispatch_action(Box::new(StopReply), cx)
                            }),
                    ),
            )
            .child(
                div()
                    .px_4()
                    .pb_2()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(self.status.clone()),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::WingsApp;
    use crate::client::fixtures;
    use crate::client::{AgentClient, Command, Event};
    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{AnyWindowHandle, AppContext, TestAppContext, WindowOptions};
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
            requests.try_recv().unwrap(),
            Command::Prompt {
                session: "session".into(),
                text: "hello".into()
            }
        );
    }
    #[gpui_kit::test]
    fn running_turn_preserves_unsent_input(cx: &mut TestAppContext) {
        let (handle, requests, updates) = open(cx);
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.input("first", cx);
            window.press("enter", cx);
        })
        .unwrap();
        assert!(matches!(
            requests.try_recv().unwrap(),
            Command::Prompt { .. }
        ));
        cx.update_window(handle, |_, window, cx| {
            window.input("second", cx);
            window.press("enter", cx);
            window.dispatch_action(Box::new(super::NewSession), cx);
        })
        .unwrap();
        assert!(requests.try_recv().is_err());
        updates
            .send_blocking(fixtures::finished("session"))
            .unwrap();
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| window.press("enter", cx))
            .unwrap();
        assert_eq!(
            requests.try_recv().unwrap(),
            Command::Prompt {
                session: "session".into(),
                text: "second".into()
            }
        );
    }
    #[gpui_kit::test]
    fn choosing_permission_returns_sdk_response(cx: &mut TestAppContext) {
        let (handle, _requests, updates) = open(cx);
        let (event, mut response) = fixtures::permission("session");
        updates.send_blocking(event).unwrap();
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("permission-allow", cx);
            window.click("send", cx);
        })
        .unwrap();
        response.assert_selected("allow");
    }
    #[gpui_kit::test]
    fn cancelling_permission_drops_reply(cx: &mut TestAppContext) {
        let (handle, requests, updates) = open(cx);
        let (event, mut response) = fixtures::permission("session");
        updates.send_blocking(event).unwrap();
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("cancel-permission", cx);
        })
        .unwrap();
        response.assert_cancelled();
        assert!(requests.try_recv().is_err());
    }
}
