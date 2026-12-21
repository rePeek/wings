use super::message::{self, MessageView};
use crate::chat::{Chat, ChatStatus, Message, TranscriptChange};
use crate::keys::{Dismiss, NewSession};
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
        message_scroller::MessageScroller,
    },
    *,
};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

impl Chat {
    pub(crate) fn hint(&self) -> Option<&'static str> {
        match self.state() {
            ChatStatus::Loading => Some("Loading the session…"),
            ChatStatus::Executing => Some("Generating…"),
            ChatStatus::Cancelling => Some("Stopping…"),
            ChatStatus::Disconnected => Some("Disconnected · press Enter to reconnect"),
            ChatStatus::Configuring | ChatStatus::Idle => None,
        }
    }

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

    /// Keep the undelivered prompt before any draft typed while waiting.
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

    #[cfg(test)]
    pub(crate) fn draft(&self, cx: &App) -> String {
        self.input.read(cx).value().to_string()
    }

    /// How many message views the transcript holds, for tests that check that a
    /// change replaced the conversation instead of appending to it.
    #[cfg(test)]
    pub(crate) fn views(&self) -> usize {
        self.views.len()
    }

    /// Accepts the draft; Chat clears it once it accepts the prompt.
    pub(crate) fn submit_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.state().is_ready() || self.configuring() {
            return;
        }
        let text = self.input.read(cx).value().to_string();
        if text.trim().is_empty() {
            return;
        }
        self.clear_input(window, cx);
        if !self.send(text.clone(), cx) {
            self.restore_draft_text_in(text, window, cx);
        }
    }

    /// Reuses message views by id and keeps only changed messages measured again.
    pub(crate) fn sync_messages(&mut self, messages: &[Arc<Message>], cx: &mut Context<Self>) {
        let old: HashMap<_, _> = self
            .views
            .iter()
            .map(|view| (view.read(cx).message.id, view.clone()))
            .collect();
        let mut changed = Vec::new();
        let next: Vec<_> = messages
            .iter()
            .enumerate()
            .map(|(ix, message)| {
                if let Some(view) = old.get(&message.id) {
                    if view.read(cx).message.as_ref() != message.as_ref() {
                        view.update(cx, |view, cx| {
                            view.message = message.clone();
                            cx.notify();
                        });
                        changed.push(ix);
                    }
                    view.clone()
                } else {
                    let scroll = self.scroll.downgrade();
                    cx.new(|_| MessageView::new(message.clone(), scroll, ix))
                }
            })
            .collect();
        let prefix = next
            .iter()
            .zip(self.views.iter())
            .take_while(|(a, b)| a == b)
            .count();
        let old_len = self.views.len();
        self.views = Rc::new(next);
        self.scroll.update(cx, |scroll, cx| {
            if prefix != old_len || messages.len() != old_len {
                scroll.splice(prefix..old_len, messages.len() - prefix, cx);
            }
            for ix in changed {
                scroll.remeasure_items(ix..ix + 1, cx);
            }
        });
        cx.notify();
    }

    pub(crate) fn reload_messages(&mut self, cx: &mut Context<Self>) {
        let messages = self.transcript.shared();
        self.sync_messages(&messages, cx);
    }

    /// Applies what the agent reported, touching the one message it names.
    pub(crate) fn apply_transcript_change(
        &mut self,
        change: TranscriptChange,
        cx: &mut Context<Self>,
    ) {
        let index = match change {
            TranscriptChange::Reset => return self.reload_messages(cx),
            TranscriptChange::Appended { index } | TranscriptChange::Updated { index } => index,
        };
        let messages = self.transcript.shared();
        let Some(message) = messages.get(index).cloned() else {
            return self.reload_messages(cx);
        };
        if index < self.views.len() {
            let view = self.views[index].clone();
            if view.read(cx).message.as_ref() != message.as_ref() {
                view.update(cx, |view, cx| {
                    view.message = message;
                    cx.notify();
                });
                self.scroll.update(cx, |scroll, cx| {
                    scroll.remeasure_items(index..index + 1, cx)
                });
            }
            return;
        }
        if index > self.views.len() {
            return self.reload_messages(cx);
        }
        let scroll = self.scroll.downgrade();
        let appended = cx.new(|_| MessageView::new(message, scroll, index));
        let mut views = self.views.as_ref().clone();
        views.push(appended);
        self.views = Rc::new(views);
        self.scroll
            .update(cx, |scroll, cx| scroll.splice(index..index, 1, cx));
        cx.notify();
    }

    fn render_transcript(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.views.is_empty() {
            return div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .px_4()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .children(self.hint())
                .into_any_element();
        }
        let messages = self.views.clone();
        MessageScroller::new("transcript", self.scroll.clone(), move |ix, _, _| {
            messages[ix].clone()
        })
        .size_full()
        .into_any_element()
    }

    /// One control per config option the agent reported. Nothing is shown when
    /// the agent offers nothing, so the composer stays a single surface.
    fn render_config_options(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.config_options.is_empty() {
            return div().into_any_element();
        }
        // Changing a setting mid-turn would race the prompt it applies to.
        let enabled = self.state() == ChatStatus::Idle && !self.configuring();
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

    /// Composer: one surface, one action slot that sends or stops.
    fn render_composer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let notice = self
            .error()
            .map(|error| SharedString::from(error.message().to_owned()));
        let busy = self.state().is_busy();
        let stopping = self.state().is_cancelling();
        let status = match (busy, stopping, notice.is_none()) {
            (true, true, true) => Some("Stopping…"),
            (true, false, true) => Some("Generating…"),
            _ => None,
        };
        let action = if busy {
            Button::new("submit")
                .icon(IconName::Square)
                .accessibility_label("Stop generating")
                .tooltip("Stop")
                .disabled(stopping)
                .on_click(cx.listener(|this, _, _, cx| this.cancel(cx)))
        } else {
            Button::new("submit")
                .icon(IconName::ArrowUp)
                .accessibility_label("Send message")
                .tooltip("Send")
                .disabled(!self.state().is_ready() || self.configuring())
                .on_click(cx.listener(|this, _, window, cx| this.submit_input(window, cx)))
        };
        div().w_full().flex().justify_center().child(
            div()
                .w_full()
                .max_w(px(message::READING_WIDTH))
                .px_4()
                .pt_2()
                .pb_4()
                .flex()
                .flex_col()
                .gap_2()
                .children(notice.map(|notice| Alert::error("chat-error", notice)))
                .children(status.map(|status| div().text_sm().text_color(muted).child(status)))
                .child(self.render_config_options(cx))
                .child(
                    div()
                        .flex()
                        .items_end()
                        .gap_2()
                        .child(Textarea::new(&self.input).flex_1())
                        .child(action),
                ),
        )
    }
    #[cfg(test)]
    pub(crate) fn view(&self, index: usize) -> Entity<MessageView> {
        self.views[index].clone()
    }

    #[cfg(test)]
    pub(crate) fn scroll_to_item(&self, index: usize, cx: &mut Context<Self>) {
        self.scroll
            .clone()
            .update(cx, |scroll, cx| scroll.scroll_to_item(index, cx));
    }

    #[cfg(test)]
    pub(crate) fn is_following_tail(&self, cx: &gpui_kit::App) -> bool {
        self.scroll.read(cx).is_following_tail()
    }

    #[cfg(test)]
    pub(crate) fn scroll_top(&self, cx: &gpui_kit::App) -> usize {
        self.scroll.read(cx).logical_scroll_top().item_ix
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

impl Render for Chat {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(draft) = self.pending_draft.take() {
            self.input
                .update(cx, |input, cx| input.set_value(draft, window, cx));
        }
        div()
            .key_context("WingsChat")
            .flex()
            .flex_col()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .on_action(cx.listener(|this, _: &NewSession, _, cx| this.new_conversation(cx)))
            .on_action(cx.listener(|this, _: &Dismiss, _, cx| this.dismiss(cx)))
            .child(div().flex_1().min_h_0().child(self.render_transcript(cx)))
            .child(self.render_composer(cx))
    }
}
