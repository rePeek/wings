use super::{content_width, surface};
use agent_client_protocol::v1::schema::{
    SessionConfigKind, SessionConfigOption, SessionConfigOptionCategory, SessionConfigOptionValue,
    SessionConfigSelectOptions,
};
use gpui_kit::{
    component::{
        ActiveTheme, Disableable, IconName, Sizable,
        alert::Alert,
        button::{Button, ButtonVariants},
        input::{InputEvent, Textarea, TextareaState},
        menu::{DropdownMenu, PopupMenuItem},
    },
    *,
};

#[derive(Clone)]
pub(crate) enum ComposerEvent {
    Submit(String),
    Stop,
    ConfigSelected {
        id: agent_client_protocol::v1::schema::SessionConfigId,
        value: SessionConfigOptionValue,
    },
}

pub(crate) struct ComposerProps {
    pub(crate) config_options: Vec<SessionConfigOption>,
    pub(crate) config_enabled: bool,
    pub(crate) turn_active: bool,
    pub(crate) can_send: bool,
    pub(crate) cancelling: bool,
    pub(crate) status_text: Option<SharedString>,
    pub(crate) error: Option<SharedString>,
}

impl EventEmitter<ComposerEvent> for Composer {}

impl Default for ComposerProps {
    fn default() -> Self {
        Self {
            config_options: Vec::new(),
            config_enabled: false,
            turn_active: false,
            can_send: true,
            cancelling: false,
            status_text: None,
            error: None,
        }
    }
}

pub(crate) struct Composer {
    input: Entity<TextareaState>,
    props: ComposerProps,
    window: AnyWindowHandle,
    pending_draft: Option<String>,
    _input: Subscription,
}

impl Composer {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder("Ask anything…")
                .submit_on_enter(true)
                .auto_grow(1, 8)
        });
        input.read(cx).focus_handle(cx).focus(window, cx);
        let subscription =
            cx.subscribe_in(&input, window, |this, _, event, window, cx| match event {
                InputEvent::PressEnter { shift: false, .. } => this.submit(window, cx),
                InputEvent::Focus | InputEvent::Blur => cx.notify(),
                _ => {}
            });
        Self {
            input,
            props: ComposerProps::default(),
            window: window.window_handle(),
            pending_draft: None,
            _input: subscription,
        }
    }

    pub(crate) fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.input.read(cx).focus_handle(cx)
    }

    pub(crate) fn draft_text(&self, cx: &App) -> String {
        self.input.read(cx).value().to_string()
    }

    pub(crate) fn clear_draft(&mut self, cx: &mut Context<Self>) {
        let input = self.input.clone();
        let window = self.window;
        if window
            .update(cx, |_, window, cx| {
                input.update(cx, |input, cx| input.set_value("", window, cx));
            })
            .is_err()
        {
            self.pending_draft = Some(String::new());
        }
        cx.notify();
    }

    pub(crate) fn set_props(&mut self, props: ComposerProps, cx: &mut Context<Self>) {
        self.props = props;
        cx.notify();
    }

    pub(crate) fn clear_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_input("", window, cx);
    }

    pub(crate) fn restore_draft_text(&mut self, text: String, cx: &mut Context<Self>) {
        let restored = self.merged_draft(text, cx);
        let input = self.input.clone();
        let window = self.window;
        if window
            .update(cx, |_, window, cx| {
                input.update(cx, |input, cx| input.set_value(&restored, window, cx));
            })
            .is_err()
        {
            self.pending_draft = Some(restored);
        }
        cx.notify();
    }

    pub(crate) fn restore_draft_in(
        &mut self,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let restored = self.merged_draft(text, cx);
        self.input
            .update(cx, |input, cx| input.set_value(&restored, window, cx));
        cx.notify();
    }

    fn set_input(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.input
            .update(cx, |input, cx| input.set_value(text, window, cx));
    }

    fn merged_draft(&self, text: String, cx: &App) -> String {
        let current = self.input.read(cx).value().to_string();
        if current.is_empty() {
            text
        } else {
            format!("{text}\n\n{current}")
        }
    }

    fn submit(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let text = self.input.read(cx).value().to_string();
        cx.emit(ComposerEvent::Submit(text));
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> AnyElement {
        let controls: Vec<AnyElement> = self
            .props
            .config_options
            .iter()
            .filter(|option| is_toolbar_option(option))
            .map(|option| self.render_config_option(option, cx))
            .collect();
        let config_menu = self.render_config_menu(cx);
        let action = self.render_action(cx);

        div()
            .w_full()
            .h_7()
            .min_w_0()
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .flex_1()
                    .min_w_0()
                    .children(controls)
                    .children(config_menu),
            )
            .child(action)
            .into_any_element()
    }

    fn render_config_option(
        &self,
        option: &SessionConfigOption,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let enabled = self.props.config_enabled;
        let muted = cx.theme().muted_foreground;
        let composer = cx.entity();
        let (current, choices) = config_choices(option);
        let current_label = choices
            .iter()
            .find(|(value, _)| *value == current)
            .map(|(_, label)| label.clone())
            .unwrap_or_else(|| config_value_label(&current));
        let config_id = option.id.clone();
        let button_id = SharedString::from(format!("config-{}", option.id));
        let tooltip = option.name.clone();

        Button::new(button_id)
            .ghost()
            .small()
            .dropdown_caret(true)
            .label(current_label)
            .tooltip(tooltip)
            .text_color(muted)
            .min_w_0()
            .flex_shrink_1()
            .disabled(!enabled)
            .dropdown_menu(move |mut menu, _, _| {
                for (value, label) in &choices {
                    let checked = *value == current;
                    let composer = composer.clone();
                    let config_id = config_id.clone();
                    let value = value.clone();
                    menu = menu.item(PopupMenuItem::new(label.clone()).checked(checked).on_click(
                        move |_, _, cx| {
                            let config_id = config_id.clone();
                            let value = value.clone();
                            composer.update(cx, |_, cx| {
                                cx.emit(ComposerEvent::ConfigSelected {
                                    id: config_id,
                                    value,
                                });
                            });
                        },
                    ));
                }
                menu
            })
            .into_any_element()
    }

    fn render_config_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let options: Vec<SessionConfigOption> = self
            .props
            .config_options
            .iter()
            .filter(|option| !is_toolbar_option(option))
            .cloned()
            .collect();
        if options.is_empty() {
            return None;
        }

        let enabled = self.props.config_enabled;
        let composer = cx.entity();
        let button = Button::new("config-menu")
            .ghost()
            .small()
            .icon(IconName::Settings)
            .accessibility_label("Configuration")
            .tooltip("Configuration")
            .flex_shrink_0()
            .disabled(!enabled)
            .dropdown_menu(move |mut menu, window, cx| {
                for option in &options {
                    let config_id = option.id.clone();
                    let (current, choices) = config_choices(option);
                    let composer = composer.clone();
                    menu =
                        menu.submenu(option.name.clone(), window, cx, move |mut submenu, _, _| {
                            for (value, label) in &choices {
                                let checked = *value == current;
                                let composer = composer.clone();
                                let config_id = config_id.clone();
                                let value = value.clone();
                                submenu = submenu.item(
                                    PopupMenuItem::new(label.clone()).checked(checked).on_click(
                                        move |_, _, cx| {
                                            let config_id = config_id.clone();
                                            let value = value.clone();
                                            composer.update(cx, |_, cx| {
                                                cx.emit(ComposerEvent::ConfigSelected {
                                                    id: config_id,
                                                    value,
                                                });
                                            });
                                        },
                                    ),
                                );
                            }
                            submenu
                        });
                }
                menu
            })
            .into_any_element();

        Some(button)
    }

    fn render_action(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.props.turn_active {
            Button::new("submit")
                .ghost()
                .small()
                .size_7()
                .icon(IconName::Square)
                .accessibility_label("Stop generating")
                .tooltip("Stop")
                .disabled(self.props.cancelling)
                .on_click(cx.listener(|_, _, _, cx| cx.emit(ComposerEvent::Stop)))
                .into_any_element()
        } else {
            Button::new("submit")
                .ghost()
                .small()
                .size_7()
                .icon(IconName::ArrowUp)
                .accessibility_label("Send message")
                .tooltip("Send")
                .disabled(!self.props.can_send)
                .on_click(cx.listener(|this, _, _, cx| {
                    let text = this.input.read(cx).value().to_string();
                    cx.emit(ComposerEvent::Submit(text));
                }))
                .into_any_element()
        }
    }
}

impl Render for Composer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(draft) = self.pending_draft.take() {
            self.input
                .update(cx, |input, cx| input.set_value(&draft, window, cx));
        }

        let muted = cx.theme().muted_foreground;
        let focused = self.input.read(cx).focus_handle(cx).is_focused(window);
        let toolbar = self.render_toolbar(cx);
        let composer = surface(cx)
            .p_3()
            .border_color(if focused {
                cx.theme().ring
            } else {
                cx.theme().border
            })
            .child(Textarea::new(&self.input).appearance(false).w_full())
            .child(toolbar);

        div()
            .w_full()
            .px_4()
            .pt_2()
            .pb_4()
            .flex()
            .justify_center()
            .child(
                div()
                    .w_full()
                    .max_w(content_width(cx))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .children(
                        self.props
                            .error
                            .clone()
                            .map(|notice| Alert::error("chat-error", notice)),
                    )
                    .children(
                        self.props
                            .status_text
                            .clone()
                            .map(|status| div().text_sm().text_color(muted).child(status)),
                    )
                    .child(composer),
            )
            .into_any_element()
    }
}

fn is_toolbar_option(option: &SessionConfigOption) -> bool {
    matches!(
        option.category.as_ref(),
        Some(SessionConfigOptionCategory::Model | SessionConfigOptionCategory::ThoughtLevel)
    )
}

fn config_choices(
    option: &SessionConfigOption,
) -> (
    SessionConfigOptionValue,
    Vec<(SessionConfigOptionValue, String)>,
) {
    match &option.kind {
        SessionConfigKind::Select(select) => {
            let values = match &select.options {
                SessionConfigSelectOptions::Ungrouped(options) => options.clone(),
                SessionConfigSelectOptions::Grouped(groups) => groups
                    .iter()
                    .flat_map(|group| group.options.iter().cloned())
                    .collect(),
                _ => Vec::new(),
            };
            (
                SessionConfigOptionValue::value_id(select.current_value.clone()),
                values
                    .into_iter()
                    .map(|value| {
                        (
                            SessionConfigOptionValue::value_id(value.value.clone()),
                            value.name,
                        )
                    })
                    .collect(),
            )
        }
        SessionConfigKind::Boolean(boolean) => (
            SessionConfigOptionValue::boolean(boolean.current_value),
            vec![
                (SessionConfigOptionValue::boolean(true), "On".to_owned()),
                (SessionConfigOptionValue::boolean(false), "Off".to_owned()),
            ],
        ),
        _ => (SessionConfigOptionValue::value_id(""), Vec::new()),
    }
}

fn config_value_label(value: &SessionConfigOptionValue) -> String {
    match value {
        SessionConfigOptionValue::Boolean { value } => value.to_string(),
        SessionConfigOptionValue::ValueId { value } => value.to_string(),
        _ => String::new(),
    }
}
