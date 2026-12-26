use super::view::{CONTENT_WIDTH, surface};
use crate::chat::{Chat, ChatStatus};
use agent_client_protocol::v1::schema::{
    SessionConfigKind, SessionConfigOption, SessionConfigOptionValue, SessionConfigSelectOptions,
};
use gpui_kit::{
    component::{
        ActiveTheme, Disableable, IconName,
        alert::Alert,
        button::{Button, ButtonVariants},
        input::Textarea,
        menu::{DropdownMenu, PopupMenuItem},
    },
    *,
};

impl Chat {
    fn set_input(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.input
            .update(cx, |input, cx| input.set_value(text, window, cx));
    }

    fn clear_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_input("", window, cx);
    }

    fn merged_draft(&self, text: String, cx: &App) -> String {
        let current = self.input.read(cx).value().to_string();
        if current.is_empty() {
            text
        } else {
            format!("{text}\n\n{current}")
        }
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

    pub(crate) fn restore_draft_text_in(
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

    pub(crate) fn submit_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.status.is_ready_to_send() {
            return;
        }
        let text = self.input.read(cx).value().to_string();
        if text.trim().is_empty() {
            return;
        }
        self.clear_input(window, cx);
        if !self.send_prompt(text.clone(), cx) {
            self.restore_draft_text_in(text, window, cx);
        }
    }

    fn render_config_options(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.config_options.is_empty() {
            return div().into_any_element();
        }
        let enabled = self.status == ChatStatus::Idle;
        let muted = cx.theme().muted_foreground;
        let chat = cx.entity();
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .children(self.config_options.iter().map(|option| {
                let chat = chat.clone();
                let (current, choices) = config_choices(option);
                let current = choices
                    .iter()
                    .find(|(value, _)| *value == current)
                    .map(|(_, label)| label.clone())
                    .unwrap_or_else(|| config_value_label(&current));
                let config_id = option.id.clone();
                let button_id = SharedString::from(format!("config-{}", option.id));
                Button::new(button_id)
                    .ghost()
                    .icon(IconName::ChevronDown)
                    .label(format!("{} · {current}", option.name))
                    .text_color(muted)
                    .disabled(!enabled)
                    .dropdown_menu(move |mut menu, _, _| {
                        for (value, label) in &choices {
                            let chat = chat.clone();
                            let config_id = config_id.clone();
                            let value = value.clone();
                            menu = menu.item(PopupMenuItem::new(label.clone()).on_click(
                                move |_, _, cx| {
                                    let config_id = config_id.clone();
                                    let value = value.clone();
                                    chat.update(cx, |chat, cx| {
                                        chat.set_config_choice(config_id, value, cx)
                                    });
                                },
                            ));
                        }
                        menu
                    })
            }))
            .into_any_element()
    }

    pub(super) fn render_composer(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let focused = self.input.read(cx).focus_handle(cx).is_focused(window);
        let notice = self
            .error()
            .map(|error| SharedString::from(error.message().to_owned()));
        let status = if self.status.is_turn_active() && notice.is_none() {
            self.status_text()
        } else {
            None
        };
        let action = if self.status.is_turn_active() {
            Button::new("submit")
                .icon(IconName::Square)
                .accessibility_label("Stop generating")
                .tooltip("Stop")
                .disabled(self.status == ChatStatus::Cancelling)
                .on_click(cx.listener(|this, _, _, cx| this.cancel_turn(cx)))
        } else {
            Button::new("submit")
                .icon(IconName::ArrowUp)
                .accessibility_label("Send message")
                .tooltip("Send")
                .disabled(!self.status.is_ready_to_send())
                .on_click(cx.listener(|this, _, window, cx| this.submit_input(window, cx)))
        };
        let composer = surface(cx)
            .border_color(if focused {
                cx.theme().ring
            } else {
                cx.theme().border
            })
            .child(Textarea::new(&self.input).appearance(false).w_full())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(self.render_config_options(cx)),
                    )
                    .child(action),
            );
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
                    .max_w(px(CONTENT_WIDTH))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .children(notice.map(|notice| Alert::error("chat-error", notice)))
                    .children(
                        status.map(|status| div().text_sm().text_color(muted).child(status)),
                    )
                    .child(composer),
            )
            .into_any_element()
    }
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
