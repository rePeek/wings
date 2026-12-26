use super::view::{CONTENT_WIDTH, surface};
use crate::chat::{Message, MessageContent, Role};
use crate::chat::transcript::MessageId;
use agent_client_protocol::v1::schema::{ContentBlock as Content, ToolCall, ToolCallStatus};
use gpui_kit::{
    component::{
        ActiveTheme,
        button::{Button, ButtonVariants},
        clipboard::Clipboard,
        collapsible::Collapsible,
        message_scroller::MessageScrollerState,
        text::TextView,
    },
    *,
};
use std::collections::HashSet;
use std::ops::Range;
use std::sync::Arc;

#[derive(Clone, Debug, Default)]
pub(super) struct CardIndex {
    starts: Vec<usize>,
    len: usize,
}

impl CardIndex {
    pub(super) fn from_messages(messages: &[Arc<Message>]) -> Self {
        Self::from_roles(messages.iter().map(|message| message.role))
    }

    fn from_roles(roles: impl IntoIterator<Item = Role>) -> Self {
        let mut starts = Vec::new();
        let mut len = 0;
        for role in roles {
            if len == 0 || role == Role::User {
                starts.push(len);
            }
            len += 1;
        }
        Self { starts, len }
    }

    pub(super) fn len(&self) -> usize {
        self.starts.len()
    }

    pub(super) fn message_len(&self) -> usize {
        self.len
    }

    pub(super) fn starts(&self) -> &[usize] {
        &self.starts
    }

    pub(super) fn start(&self, row: usize) -> usize {
        self.starts[row]
    }

    pub(super) fn range(&self, row: usize) -> Range<usize> {
        let start = self.starts[row];
        let end = self.starts.get(row + 1).copied().unwrap_or(self.len);
        start..end
    }

    pub(super) fn card_for(&self, message_index: usize) -> Option<usize> {
        self.starts
            .partition_point(|start| *start <= message_index)
            .checked_sub(1)
    }

    pub(super) fn push(&mut self, start: usize, len: usize) {
        self.starts.push(start);
        self.len = len;
    }

    pub(super) fn set_len(&mut self, len: usize) {
        self.len = len;
    }
}

pub(super) struct Card {
    messages: Vec<Arc<Message>>,
    expanded: HashSet<(MessageId, usize)>,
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
            expanded: HashSet::new(),
            scroll,
            row,
        }
    }

    pub(super) fn set_messages(&mut self, messages: Vec<Arc<Message>>, row: usize) -> bool {
        let changed = self.messages != messages || self.row != row;
        if changed {
            self.messages = messages;
            self.row = row;
        }
        changed
    }

    fn toggle(&mut self, key: (MessageId, usize), cx: &mut Context<Self>) {
        if !self.expanded.insert(key) {
            self.expanded.remove(&key);
        }
        self.scroll
            .update(cx, |scroll, cx| {
                scroll.remeasure_items(self.row..self.row + 1, cx);
            })
            .ok();
        cx.notify();
    }

    fn is_open(&self, key: (MessageId, usize)) -> bool {
        self.expanded.contains(&key)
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
                        Button::new(SharedString::from(format!(
                            "{}-attachments",
                            message.id
                        )))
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
                .gap_2()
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
                .gap_2()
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
        for message in &self.messages {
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
            for message in &self.messages {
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

    fn render_footer(&self) -> Option<AnyElement> {
        let text = self.copy_text();
        if text.is_empty() {
            return None;
        }
        let id = self
            .messages
            .first()
            .map(|message| message.id.to_string())
            .unwrap_or_default();
        Some(
            div()
                .flex()
                .justify_end()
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
            .messages
            .first()
            .map(|message| message.id.to_string())
            .unwrap_or_default();
        let header = self.render_header(cx);
        let body = self.render_body(cx);
        let footer = self.render_footer();
        let divider = header.is_some() && body.is_some();
        div()
            .id(SharedString::from(format!("card-row-{id}")))
            .w_full()
            .px_4()
            .py_1_5()
            .flex()
            .justify_center()
            .child(
                div().w_full().max_w(px(CONTENT_WIDTH)).child(
                    surface(cx)
                        .id(SharedString::from(format!("card-{id}")))
                        .children(header)
                        .children(
                            divider.then(|| div().w_full().h(px(1.)).bg(cx.theme().border)),
                        )
                        .children(body)
                        .children(footer),
                ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::CardIndex;
    use crate::chat::Role;

    #[test]
    fn groups_leading_assistant_messages_into_one_card() {
        let index = CardIndex::from_roles([Role::Assistant, Role::Assistant]);
        assert_eq!(index.starts, vec![0]);
        assert_eq!(index.range(0), 0..2);
        assert_eq!(index.card_for(0), Some(0));
        assert_eq!(index.card_for(1), Some(0));
    }

    #[test]
    fn each_user_message_starts_a_new_card() {
        let index = CardIndex::from_roles([
            Role::User,
            Role::Assistant,
            Role::Assistant,
            Role::User,
            Role::Assistant,
        ]);
        assert_eq!(index.starts, vec![0, 3]);
        assert_eq!(index.range(0), 0..3);
        assert_eq!(index.range(1), 3..5);
        assert_eq!(index.card_for(2), Some(0));
        assert_eq!(index.card_for(3), Some(1));
        assert_eq!(index.card_for(4), Some(1));
    }

    #[test]
    fn empty_transcript_has_no_cards() {
        let index = CardIndex::from_roles([]);
        assert!(index.starts.is_empty());
        assert_eq!(index.len(), 0);
        assert_eq!(index.card_for(0), None);
    }
}
