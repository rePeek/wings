use crate::view::session::SessionView;
use gpui_kit::{
    component::{
        ActiveTheme, Disableable, Selectable,
        button::{Button, ButtonVariants},
        input::{Input, InputEvent, InputState, Textarea, TextareaState},
    },
    *,
};
use wings_runtime::{Choice, Endpoint, Presentation, Request, Runtime};

actions!(wings, [SendPrompt, StopReply, NewSession, OpenSession]);
pub(crate) fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("escape", StopReply, Some("WingsApp")),
        KeyBinding::new("ctrl-n", NewSession, Some("WingsApp")),
        KeyBinding::new("ctrl-o", OpenSession, Some("WingsApp")),
    ]);
}
pub struct WingsApp {
    _runtime: Option<Runtime>,
    endpoint: Endpoint,
    presentation: Presentation,
    input: Entity<TextareaState>,
    session_id: Entity<InputState>,
    history: Entity<SessionView>,
    connected: bool,
    selected: Vec<usize>,
    error: Option<String>,
    _input_subscription: Subscription,
    _updates: Task<()>,
    _quit: Subscription,
}
impl WingsApp {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (runtime, updates) = Runtime::start();
        let endpoint = runtime.endpoint(updates);
        Self::build(Some(runtime), endpoint, window, cx)
    }
    pub fn with_endpoint(endpoint: Endpoint, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::build(None, endpoint, window, cx)
    }
    fn build(
        runtime: Option<Runtime>,
        endpoint: Endpoint,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let updates = endpoint.updates().clone();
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
        let quit = cx.on_app_quit(|this: &mut Self, _| {
            this.endpoint.request(Request::Quit);
            let done = this.endpoint.closed().clone();
            async move {
                let _ = done.recv().await;
            }
        });
        let task = cx.spawn(async move |owner, cx| {
            while let Ok(snapshot) = updates.recv().await {
                if owner
                    .update(cx, |this: &mut Self, cx| {
                        if this.presentation.question.as_ref().map(|q| q.id)
                            != snapshot.question.as_ref().map(|q| q.id)
                        {
                            this.selected.clear();
                        }
                        this.history
                            .update(cx, |history, cx| history.sync(&snapshot.rows, cx));
                        this.presentation = snapshot;
                        cx.notify();
                    })
                    .is_err()
                {
                    return;
                }
            }
            let _ = owner.update(cx, |this, cx| {
                this.connected = false;
                cx.notify();
            });
        });
        Self {
            _runtime: runtime,
            endpoint,
            presentation: Presentation::default(),
            input,
            session_id,
            history,
            connected: true,
            selected: Vec::new(),
            error: None,
            _input_subscription: subscription,
            _updates: task,
            _quit: quit,
        }
    }
    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.input.read(cx).value().to_string();
        if !self.connected || !self.presentation.ready {
            return;
        }
        let request = if let Some(question) = &self.presentation.question {
            if question.secret {
                self.error = Some(
                    "Secret entry is not supported yet. Sign in using rig in a terminal.".into(),
                );
                cx.notify();
                return;
            }
            if self.selected.is_empty() && (!question.free_text || text.trim().is_empty()) {
                return;
            }
            Request::Pick(
                question.id,
                Some(Choice {
                    items: self.selected.clone(),
                    text: (question.free_text && !text.trim().is_empty()).then_some(text),
                }),
            )
        } else {
            if text.trim().is_empty() {
                return;
            }
            Request::Send(text)
        };
        if self.endpoint.request(request) {
            self.input
                .update(cx, |input, cx| input.set_value("", window, cx));
            self.selected.clear();
        } else {
            self.connected = false;
        }
        cx.notify();
    }
    fn switch(&mut self, text: String, cx: &mut Context<Self>) {
        if self.endpoint.request(Request::Switch(text)) {
            self.presentation.ready = false;
            self.error = None;
        }
        cx.notify();
    }
    fn open(&mut self, cx: &mut Context<Self>) {
        let id = self.session_id.read(cx).value().trim().to_owned();
        if !id.is_empty() {
            self.switch(id, cx);
        }
    }
    fn new_session(&mut self, cx: &mut Context<Self>) {
        if self.endpoint.request(Request::New) {
            self.presentation.ready = false;
            self.error = None;
        }
        cx.notify();
    }
    fn show(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.endpoint.request(Request::Show(id.to_owned())) {
            self.error = None;
        }
        cx.notify();
    }
    fn render_agents(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let selected = self.presentation.shown.clone();
        div()
            .flex()
            .flex_col()
            .w_64()
            .h_full()
            .flex_shrink_0()
            .border_r_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().sidebar)
            .child(
                div()
                    .px_4()
                    .py_3()
                    .text_sm()
                    .text_color(muted)
                    .child("Agents"),
            )
            .child(
                div()
                    .id("agents-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p_2()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .children(self.presentation.agents.iter().map(|agent| {
                        let id = agent.id.clone();
                        let is_shown = selected.as_deref() == Some(agent.id.as_str());
                        let mut row =
                            Button::new(SharedString::from(format!("agent-{}", agent.id)))
                                .ghost()
                                .selected(is_shown)
                                .w_full()
                                .justify_start()
                                .on_click(cx.listener(move |this, _, _, cx| this.show(&id, cx)));
                        row = match agent.depth {
                            0 => row,
                            1 => row.pl_3(),
                            _ => row.pl_6(),
                        };
                        row.child(
                            div()
                                .flex()
                                .flex_col()
                                .items_start()
                                .gap_0p5()
                                .min_w_0()
                                .child(div().text_sm().child(agent.name.clone()))
                                .child(div().text_xs().text_color(muted).child(format!(
                                    "{} · {}",
                                    agent.status,
                                    agent.model.as_deref().unwrap_or("No model")
                                ))),
                        )
                    })),
            )
    }
}
impl Render for WingsApp {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let question = self.presentation.question.clone();
        div()
            .key_context("WingsApp")
            .flex()
            .flex_row()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .on_action(cx.listener(|this, _: &SendPrompt, window, cx| this.send(window, cx)))
            .on_action(
                cx.listener(|this, _: &NewSession, _, cx| this.new_session(cx)),
            )
            .on_action(cx.listener(|this, _: &OpenSession, _, cx| this.open(cx)))
            .on_action(cx.listener(|this, _: &StopReply, _, cx| {
                let request = this
                    .presentation
                    .question
                    .as_ref()
                    .map_or(Request::Stop, |q| Request::Pick(q.id, None));
                this.endpoint.request(request);
                this.selected.clear();
                cx.notify();
            }))
            .child(self.render_agents(cx))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .child(
                div()
                    .p_3()
                    .flex()
                    .items_center()
                    .gap_2()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(div().child("Wings"))
                    .child(
                        Button::new("new-session")
                            .label("New session")
                            .disabled(!self.connected || !self.presentation.ready)
                            .on_click(|_, window, cx| {
                                window.dispatch_action(Box::new(NewSession), cx)
                            }),
                    )
                    .child(Input::new(&self.session_id).flex_1())
                    .child(
                        Button::new("open-session")
                            .label("Open session")
                            .disabled(!self.connected || !self.presentation.ready)
                            .on_click(|_, window, cx| {
                                window.dispatch_action(Box::new(OpenSession), cx)
                            }),
                    ),
            )
            .child(div().flex_1().min_h_0().child(self.history.clone()))
            .children(question.map(|q| {
                let id = q.id;
                div()
                    .p_3()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .child(q.title)
                    .child(q.body)
                    .children(q.choices.into_iter().enumerate().map(|(ix, label)| {
                        Button::new(("choice", ix))
                            .label(if self.selected.contains(&ix) {
                                format!("✓ {label}")
                            } else {
                                label
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if this
                                    .presentation
                                    .question
                                    .as_ref()
                                    .is_none_or(|q| q.id != id)
                                {
                                    return;
                                }
                                if q.multiple {
                                    if this.selected.contains(&ix) {
                                        this.selected.retain(|at| *at != ix);
                                    } else {
                                        this.selected.push(ix);
                                        this.selected.sort_unstable();
                                    }
                                } else {
                                    this.selected = vec![ix];
                                }
                                cx.notify();
                            }))
                    }))
                    .child(Button::new("cancel-question").label("Cancel").on_click(
                        move |_, window, cx| window.dispatch_action(Box::new(StopReply), cx),
                    ))
            }))
            .child(
                div()
                    .px_4()
                    .text_sm()
                    .text_color(cx.theme().danger)
                    .children(self.error.clone())
                    .children(
                        self.presentation
                            .notices
                            .iter()
                            .rev()
                            .take(3)
                            .rev()
                            .cloned()
                            .map(|text| div().child(text)),
                    ),
            )
            .child(
                div()
                    .px_4()
                    .pb_1()
                    .h_5()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .children(
                        (self.connected
                            && self.presentation.ready
                            && self.presentation.question.is_none()
                            && self.input.read(cx).value().is_empty())
                        .then_some(
                            "Enter send · Shift+Enter newline · Esc stop · Ctrl+N new session · Ctrl+O open session",
                        ),
                    ),
            )
            .child(
                div()
                    .p_3()
                    .flex()
                    .gap_2()
                    .child(Textarea::new(&self.input).flex_1())
                    .child(
                        Button::new("send")
                            .label(if self.presentation.question.is_some() {
                                "Confirm"
                            } else {
                                "Send"
                            })
                            .disabled(!self.connected || !self.presentation.ready)
                            .on_click(|_, window, cx| {
                                window.dispatch_action(Box::new(SendPrompt), cx)
                            }),
                    )
                    .child(
                        Button::new("stop")
                            .label("Stop")
                            .disabled(!self.presentation.busy)
                            .on_click(|_, window, cx| {
                                window.dispatch_action(Box::new(StopReply), cx)
                            }),
                    ),
            )
            .child(
                div()
                    .px_4()
                    .pb_2()
                    .flex()
                    .gap_2()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(
                        self.presentation
                            .model
                            .clone()
                            .unwrap_or_else(|| "No model".into()),
                    )
                    .child("·")
                    .child(if !self.connected {
                        "Disconnected".to_owned()
                    } else if !self.presentation.ready {
                        "Starting…".to_owned()
                    } else if self.presentation.activity.is_empty() {
                        if self.presentation.busy {
                            "working".to_owned()
                        } else {
                            "idle".to_owned()
                        }
                    } else {
                        self.presentation.activity.clone()
                    })
                    .child("·")
                    .child(format!(
                        "Session {}",
                        &self.presentation.session[..self.presentation.session.len().min(8)]
                    )),
            ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::WingsApp;
    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{AppContext, TestAppContext, WindowOptions};
    use std::sync::mpsc::{Receiver, channel};
    use std::time::Duration;
    use wings_runtime::{Choice, Endpoint, Presentation, Question, QuestionId, Request};

    fn open(
        cx: &mut TestAppContext,
    ) -> (
        gpui_kit::AnyWindowHandle,
        Receiver<Request>,
        async_channel::Sender<Presentation>,
    ) {
        cx.update(gpui_kit::init);
        let (commands, requests) = channel();
        let (updates, from_harness) = async_channel::bounded(1);
        let (_closed, closed) = async_channel::bounded(1);
        let endpoint = Endpoint::new(from_harness, closed, move |request| {
            commands.send(request).is_ok()
        });
        let (handle, _app) = cx
            .update(|cx| {
                gpui_kit::open_window(WindowOptions::default(), cx, move |window, cx| {
                    cx.new(|cx| WingsApp::with_endpoint(endpoint, window, cx))
                })
            })
            .unwrap();
        (handle, requests, updates)
    }

    #[gpui_kit::test]
    fn the_composer_sends_what_is_typed(cx: &mut TestAppContext) {
        let (handle, requests, updates) = open(cx);
        updates
            .try_send(Presentation {
                ready: true,
                session: "session".into(),
                ..Default::default()
            })
            .unwrap();
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.input("hello", cx);
            window.press("enter", cx);
        })
        .unwrap();
        assert_eq!(
            requests.recv_timeout(Duration::from_secs(1)).unwrap(),
            Request::Send("hello".into())
        );
    }

    #[gpui_kit::test]
    fn choosing_an_answer_sends_the_choice(cx: &mut TestAppContext) {
        let (handle, requests, updates) = open(cx);
        updates
            .try_send(Presentation {
                ready: true,
                session: "session".into(),
                question: Some(Question {
                    id: QuestionId(7),
                    title: "Pick a model".into(),
                    body: String::new(),
                    choices: vec!["one".into(), "two".into()],
                    free_text: false,
                    multiple: false,
                    secret: false,
                }),
                ..Default::default()
            })
            .unwrap();
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click(("choice", 0usize), cx);
            window.render_frame(cx);
            window.click("send", cx);
        })
        .unwrap();
        assert_eq!(
            requests.recv_timeout(Duration::from_secs(1)).unwrap(),
            Request::Pick(
                QuestionId(7),
                Some(Choice {
                    items: vec![0],
                    text: None,
                })
            )
        );
    }
}
