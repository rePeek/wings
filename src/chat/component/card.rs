use super::{content_width, surface};
use crate::chat::transcript::MessageId;
use crate::chat::{Message, MessageContent, Role};
use agent_client_protocol::v1::schema::{ContentBlock as Content, ToolCall, ToolCallStatus};
use gpui_kit::{
    component::{
        ActiveTheme, IconName, Sizable,
        button::{Button, ButtonVariants},
        clipboard::Clipboard,
        collapsible::Collapsible,
        message_scroller::MessageScrollerState,
        text::TextView,
    },
    prelude::FluentBuilder as _,
    *,
};
use std::collections::HashSet;
use std::sync::Arc;

pub(crate) struct Card {
    messages: Vec<Arc<Message>>,
    collapsed: bool,
    expanded_blocks: HashSet<(MessageId, usize)>,
    scroll: WeakEntity<MessageScrollerState>,
    row: usize,
}

impl Card {
    pub(super) fn new(
        messages: Vec<Arc<Message>>,
        scroll: WeakEntity<MessageScrollerState>,
        row: usize,
    ) -> Self {
        Self {
            messages,
            collapsed: false,
            expanded_blocks: HashSet::new(),
            scroll,
            row,
        }
    }

    pub(super) fn first_message_id(&self) -> Option<MessageId> {
        self.messages.first().map(|message| message.id)
    }

    pub(super) fn set_messages(&mut self, messages: Vec<Arc<Message>>, row: usize) -> bool {
        let changed = self.messages != messages || self.row != row;
        if changed {
            self.messages = messages;
            self.row = row;
        }
        changed
    }

    pub(super) fn set_collapsed(&mut self, collapsed: bool, cx: &mut Context<Self>) {
        if self.collapsed == collapsed {
            return;
        }
        self.collapsed = collapsed;
        let row = self.row;
        self.scroll
            .update(cx, |scroll, cx| {
                scroll.remeasure_items(row..row + 1, cx);
            })
            .ok();
        cx.notify();
    }

    fn toggle(&mut self, key: (MessageId, usize), cx: &mut Context<Self>) {
        if !self.expanded_blocks.insert(key) {
            self.expanded_blocks.remove(&key);
        }
        let row = self.row;
        self.scroll
            .update(cx, |scroll, cx| {
                scroll.remeasure_items(row..row + 1, cx);
            })
            .ok();
        cx.notify();
    }

    fn is_open(&self, key: (MessageId, usize)) -> bool {
        self.expanded_blocks.contains(&key)
    }

    fn preview_markdown(&self) -> SharedString {
        for prose_only in [true, false] {
            let mut parts = Vec::new();
            for message in self.messages.iter().filter(|m| m.role != Role::User) {
                for content in &message.content {
                    if prose_only && is_foldable(content) {
                        continue;
                    }
                    let text = markdown(content);
                    let text = text.trim();
                    if !text.is_empty() {
                        parts.push(text.to_owned());
                    }
                }
            }
            if !parts.is_empty() {
                return SharedString::from(parts.join("\n\n"));
            }
        }
        SharedString::default()
    }

    fn render_preview(&self) -> Option<AnyElement> {
        let preview = self.preview_markdown();
        if preview.is_empty() {
            return None;
        }
        let id = self
            .first_message_id()
            .map(|id| id.to_string())
            .unwrap_or_default();
        Some(
            TextView::markdown(SharedString::from(format!("card-preview-{id}")), preview)
                .selectable(false)
                .w_full()
                .min_w_0()
                .max_lines(3)
                .into_any_element(),
        )
    }

    fn render_header(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let message = self
            .messages
            .first()
            .filter(|message| message.role == Role::User)?
            .clone();
        let content = message.content.clone();
        let split = message
            .attachment_start
            .unwrap_or(content.len())
            .min(content.len());
        let (input, attachments) = content.split_at(split);
        let mut rows = Vec::with_capacity(input.len() + usize::from(!attachments.is_empty()));
        for (ix, block) in input.iter().enumerate() {
            let block_id = SharedString::from(format!("{}-input-{ix}", message.id));
            let element = match block {
                MessageContent::Text(text) => TextView::markdown(block_id, text.clone())
                    .selectable(true)
                    .w_full()
                    .min_w_0()
                    .into_any_element(),
                other => div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(entry_label(other))
                    .into_any_element(),
            };
            rows.push(element);
        }
        if !attachments.is_empty() {
            const ATTACHMENTS: usize = usize::MAX;
            let key = (message.id, ATTACHMENTS);
            let open = self.is_open(key);
            let arrow = if open { "▾" } else { "▸" };
            let count = attachments.len();
            rows.push(
                Collapsible::new()
                    .open(open)
                    .child(
                        Button::new(SharedString::from(format!("{}-attachments", message.id)))
                            .ghost()
                            .text_color(cx.theme().muted_foreground)
                            .label(format!("{arrow} Attachments · {count}"))
                            .aria_expanded(open)
                            .on_click(cx.listener(move |this, _, _, cx| this.toggle(key, cx))),
                    )
                    .content(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .children(attachments.iter().map(|block| {
                                div()
                                    .text_sm()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(match block {
                                        MessageContent::Text(text) => text.clone(),
                                        other => entry_label(other),
                                    })
                            })),
                    )
                    .into_any_element(),
            );
        }
        Some(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .children(rows)
                .into_any_element(),
        )
    }

    fn render_body(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let messages: Vec<_> = self
            .messages
            .iter()
            .filter(|message| message.role != Role::User)
            .cloned()
            .collect();
        if messages.is_empty() {
            return None;
        }
        let mut rows = Vec::new();
        for message in messages {
            rows.extend(self.message_body_rows(&message, cx));
        }
        Some(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .children(rows)
                .into_any_element(),
        )
    }

    fn message_body_rows(
        &mut self,
        message: &Arc<Message>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut rows: Vec<AnyElement> = Vec::with_capacity(message.content.len());
        for (ix, content) in message.content.iter().enumerate() {
            let heading = label(content);
            let failed = matches!(
                content,
                MessageContent::Tool(tool) if tool.status == ToolCallStatus::Failed
            );
            let block_id = SharedString::from(format!("{}-{ix}", message.id));
            let prose = |block_id: &SharedString| {
                TextView::markdown(block_id.clone(), markdown(content))
                    .selectable(true)
                    .w_full()
                    .min_w_0()
            };
            let element = if matches!(content, MessageContent::Stopped { .. }) {
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(heading.unwrap_or_default())
                    .into_any_element()
            } else if is_foldable(content) {
                let key = (message.id, ix);
                let open = self.is_open(key);
                let color = if failed {
                    cx.theme().danger
                } else {
                    cx.theme().muted_foreground
                };
                Collapsible::new()
                    .open(open)
                    .child(
                        Button::new(SharedString::from(format!("{block_id}-fold")))
                            .ghost()
                            .text_color(color)
                            .label(format!(
                                "{} {}",
                                if open { "▾" } else { "▸" },
                                heading.unwrap_or_default()
                            ))
                            .aria_expanded(open)
                            .on_click(cx.listener(move |this, _, _, cx| this.toggle(key, cx))),
                    )
                    .content(div().child(prose(&block_id)))
                    .into_any_element()
            } else {
                prose(&block_id).into_any_element()
            };
            rows.push(element);
        }
        rows
    }

    fn copy_text(&self) -> SharedString {
        let mut prose = Vec::new();
        let replies: Vec<_> = self
            .messages
            .iter()
            .filter(|message| message.role != Role::User)
            .collect();
        for message in &replies {
            for content in &message.content {
                match content {
                    MessageContent::Text(text) => prose.push(text.clone()),
                    MessageContent::Content(block) => {
                        if let Content::Text(text) = block.as_ref() {
                            prose.push(text.text.clone());
                        }
                    }
                    _ => {}
                }
            }
        }
        prose.retain(|part| !part.trim().is_empty());
        if prose.is_empty() {
            for message in &replies {
                for content in &message.content {
                    let text = markdown(content);
                    if !text.trim().is_empty() {
                        prose.push(text);
                    }
                }
            }
        }
        SharedString::from(prose.join("\n\n"))
    }

    fn render_footer(&mut self) -> Option<AnyElement> {
        let text = self.copy_text();
        if text.is_empty() {
            return None;
        }
        let id = self
            .first_message_id()
            .map(|id| id.to_string())
            .unwrap_or_default();
        Some(
            div()
                .flex()
                .justify_end()
                .items_center()
                .child(
                    Clipboard::new(SharedString::from(format!("card-copy-{id}")))
                        .value(text)
                        .tooltip("Copy"),
                )
                .into_any_element(),
        )
    }
}

fn label(content: &MessageContent) -> Option<String> {
    match content {
        MessageContent::Text(_) => None,
        MessageContent::Thinking(_) => Some("Thinking".into()),
        MessageContent::Tool(tool) if tool.status == ToolCallStatus::Failed => {
            Some(format!("Tool · {} · failed", tool.title))
        }
        MessageContent::Tool(tool) => Some(format!("Tool · {}", tool.title)),
        MessageContent::Content(block) => Some(block_label(block)),
        MessageContent::Stopped { replied: true } => Some("Stopped".into()),
        MessageContent::Stopped { replied: false } => Some("Stopped before replying".into()),
    }
}

fn entry_label(content: &MessageContent) -> String {
    match content {
        MessageContent::Text(text) => text.clone(),
        other => label(other).unwrap_or_else(|| markdown(other)),
    }
}

fn block_label(block: &Content) -> String {
    match block {
        Content::Text(_) => "Text".into(),
        Content::Image(image) => format!("Image · {}", image.mime_type),
        Content::Audio(audio) => format!("Audio · {}", audio.mime_type),
        Content::ResourceLink(link) => match link.name.is_empty() {
            true => format!("Resource · {}", link.uri),
            false => format!("Resource · {}", link.name),
        },
        Content::Resource(_) => "Resource · embedded".into(),
        _ => "Content".into(),
    }
}

fn is_foldable(content: &MessageContent) -> bool {
    matches!(
        content,
        MessageContent::Thinking(_) | MessageContent::Tool(_)
    )
}

fn markdown(content: &MessageContent) -> String {
    match content {
        MessageContent::Text(text) | MessageContent::Thinking(text) => text.clone(),
        MessageContent::Tool(tool) => tool_markdown(tool),
        MessageContent::Content(block) => content_markdown(block),
        MessageContent::Stopped { .. } => String::new(),
    }
}

fn content_markdown(block: &Content) -> String {
    match block {
        Content::Text(text) => text.text.clone(),
        other => format!("_{}_", block_label(other)),
    }
}

fn tool_markdown(tool: &ToolCall) -> String {
    let mut parts = Vec::new();
    if let Some(input) = &tool.raw_input {
        parts.push(format!("```json\n{}\n```", pretty(input)));
    }
    if let Some(output) = &tool.raw_output {
        parts.push(format!("```json\n{}\n```", pretty(output)));
    }
    parts.join("\n\n")
}

fn pretty(value: &serde_json::Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())
}

impl Render for Card {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let id = self
            .first_message_id()
            .map(|id| id.to_string())
            .unwrap_or_default();
        let collapsed = self.collapsed;
        let prompt = self.render_header(cx);
        let body = if collapsed {
            self.render_preview()
        } else {
            self.render_body(cx)
        };
        let footer = (!collapsed).then(|| self.render_footer()).flatten();
        let divider = prompt.is_some() && body.is_some();
        let toggle = Button::new(SharedString::from(format!("card-toggle-{id}")))
            .ghost()
            .xsmall()
            .icon(if collapsed {
                IconName::ChevronDown
            } else {
                IconName::ChevronUp
            })
            .tooltip(if collapsed { "Expand" } else { "Collapse" })
            .accessibility_label(if collapsed { "Expand" } else { "Collapse" })
            .on_click(cx.listener(|this, _, _, cx| {
                let collapsed = !this.collapsed;
                this.set_collapsed(collapsed, cx);
            }));
        let header = div()
            .flex()
            .w_full()
            .items_start()
            .gap_2()
            .when_some(prompt, |this, prompt| {
                this.child(div().flex_1().min_w_0().child(prompt))
            })
            .child(div().flex_shrink_0().ml_auto().child(toggle));
        div()
            .id(SharedString::from(format!("card-row-{id}")))
            .w_full()
            .flex()
            .justify_center()
            .child(
                div().w_full().max_w(content_width(cx)).child(
                    surface(cx)
                        .id(SharedString::from(format!("card-{id}")))
                        .child(header)
                        .children(divider.then(|| div().w_full().h(px(1.)).bg(cx.theme().border)))
                        .children(body)
                        .children(footer),
                ),
            )
            .into_any_element()
    }
}
