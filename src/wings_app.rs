use crate::{
    runtime::{Presentation, Request, Runtime},
    view::session::SessionView,
};
use gpui_kit::{
    component::{
        ActiveTheme, Disableable, Selectable,
        button::{Button, ButtonVariants},
        input::{Input, InputEvent, InputState, Textarea, TextareaState},
    },
    *,
};
use rig_harness::{harness_protocol::SessionId, prelude::Chosen};

actions!(wings, [SendPrompt, StopReply, NewSession, OpenSession]);
pub(crate) fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("escape", StopReply, Some("WingsApp")),
        KeyBinding::new("ctrl-n", NewSession, Some("WingsApp")),
        KeyBinding::new("ctrl-o", OpenSession, Some("WingsApp")),
    ]);
}
pub(crate) struct WingsApp {
    runtime: Runtime,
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
    pub(crate) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (runtime, updates) = Runtime::start();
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
            this.runtime.request(Request::Quit);
            let done = this.runtime.done.clone();
            async move {
                let _ = done.recv().await;
            }
        });
        let task = cx.spawn(async move |owner, cx| {
            while let Ok(snapshot) = updates.recv().await {
                if owner
                    .update(cx, |this: &mut Self, cx| {
                        if this.presentation.question.as_ref().map(|q| q.entity)
                            != snapshot.question.as_ref().map(|q| q.entity)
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
            runtime,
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
                question.entity,
                Some(Chosen {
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
        if self.runtime.request(request) {
            self.input
                .update(cx, |input, cx| input.set_value("", window, cx));
            self.selected.clear();
        } else {
            self.connected = false;
        }
        cx.notify();
    }
    fn switch(&mut self, id: SessionId, cx: &mut Context<Self>) {
        if self.runtime.request(Request::Switch(id)) {
            self.presentation.ready = false;
            self.error = None;
        }
        cx.notify();
    }
    fn open(&mut self, cx: &mut Context<Self>) {
        match self.session_id.read(cx).value().trim().parse::<SessionId>() {
            Ok(id) => {
                let dir = rig_harness::harness_protocol::Home::from_env().session(&id);
                if dir.path().is_dir() {
                    self.switch(id, cx);
                } else {
                    self.error = Some("Session not found in RIG_HOME.".into());
                    cx.notify();
                }
            }
            Err(error) => {
                self.error = Some(error);
                cx.notify();
            }
        }
    }
    fn show(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.runtime.request(Request::Show(id.to_owned())) {
            self.error = None;
        }
        cx.notify();
    }
    /// The session's agents, as the terminal view lists them: the main
    /// agent first, each with what it is doing and the model it talks to.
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
                cx.listener(|this, _: &NewSession, _, cx| this.switch(SessionId::generate(), cx)),
            )
            .on_action(cx.listener(|this, _: &OpenSession, _, cx| this.open(cx)))
            .on_action(cx.listener(|this, _: &StopReply, _, cx| {
                let request = this
                    .presentation
                    .question
                    .as_ref()
                    .map_or(Request::Stop, |q| Request::Pick(q.entity, None));
                this.runtime.request(request);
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
                let entity = q.entity;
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
                                    .is_none_or(|q| q.entity != entity)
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
