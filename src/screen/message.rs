use crate::chat::{Message, MessageContent, Role as MessageRole};
use agent_client_protocol::v1::schema::{ContentBlock as Content, ToolCall, ToolCallStatus};
use gpui_kit::{
    component::{
        ActiveTheme,
        bubble::{Bubble, BubbleContent},
        button::{Button, ButtonVariants},
        collapsible::Collapsible,
        message_scroller::MessageScrollerState,
        text::TextView,
    },
    *,
};
use std::collections::HashMap;
use std::sync::Arc;

/// Reading width for prose. A design token for now; it becomes a setting later.
pub(crate) const READING_WIDTH: f32 = 820.;

/// One transcript message. Retained so streaming text keeps its identity and
/// place; the blocks inside it fold independently.
pub(crate) struct MessageView {
    pub(crate) message: Arc<Message>,
    open: HashMap<usize, bool>,
    remeasure: Option<(WeakEntity<MessageScrollerState>, usize)>,
}

impl MessageView {
    pub(crate) fn new(
        message: Arc<Message>,
        scroll: WeakEntity<MessageScrollerState>,
        row_ix: usize,
    ) -> Self {
        Self {
            message,
            open: HashMap::new(),
            remeasure: Some((scroll, row_ix)),
        }
    }

    fn toggle(&mut self, block: usize, cx: &mut Context<Self>) {
        let open = self.open.entry(block).or_insert(false);
        *open = !*open;
        if let Some((scroll, row_ix)) = &self.remeasure {
            scroll
                .update(cx, |scroll, cx| {
                    scroll.remeasure_items(*row_ix..*row_ix + 1, cx);
                })
                .ok();
        }
        cx.notify();
    }

    fn is_open(&self, block: usize) -> bool {
        // Reasoning and tool calls stay folded so answers read like a document.
        self.open.get(&block).copied().unwrap_or(false)
    }

    /// Shows input inline and keeps supporting material in a single disclosure.
    fn user_rows(&mut self, id: &SharedString, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let content = self.message.content.clone();
        let split = self
            .message
            .attachment_start
            .unwrap_or(content.len())
            .min(content.len());
        let (input, attachments) = content.split_at(split);
        let mut rows = Vec::with_capacity(input.len() + 1);
        for (ix, block) in input.iter().enumerate() {
            let block_id = SharedString::from(format!("{id}-input-{ix}"));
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
            // Input has no folds, so the attachment disclosure owns this slot.
            const ATTACHMENTS: usize = usize::MAX;
            let open = self.is_open(ATTACHMENTS);
            let arrow = if open { "▾" } else { "▸" };
            let count = attachments.len();
            rows.push(
                Collapsible::new()
                    .open(open)
                    .child(
                        Button::new(SharedString::from(format!("{id}-attachments")))
                            .ghost()
                            .text_color(cx.theme().muted_foreground)
                            .label(format!("{arrow} Attachments · {count}"))
                            .aria_expanded(open)
                            .on_click(cx.listener(|this, _, _, cx| this.toggle(ATTACHMENTS, cx))),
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
        rows
    }

    /// Renders the transcript's own block list — the path an answer takes, and
    /// the path a restored history takes, since history has no origin split.
    fn content_rows(&mut self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut rows: Vec<AnyElement> = Vec::with_capacity(self.message.content.len());
        for (ix, content) in self.message.content.iter().enumerate() {
            let heading = label(content);
            let failed = matches!(
                content,
                MessageContent::Tool(tool) if tool.status == ToolCallStatus::Failed
            );
            let block_id = SharedString::from(format!("{}-{ix}", self.message.id));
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
                let open = self.is_open(ix);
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
                            .on_click(cx.listener(move |this, _, _, cx| this.toggle(ix, cx))),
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
}

/// Fold header wording; user and assistant prose needs no label at all.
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

/// What kind of block this is, for content the transcript keeps whole.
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

/// Content Wings does not render inline still says what it is.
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

/// Structured values are printed as JSON, not as a debug dump.
fn pretty(value: &serde_json::Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())
}

impl Render for MessageView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let id = SharedString::from(format!("{}-message", self.message.id));
        // A local user turn splits input from attachments; everything
        // else — an answer, a restored history — renders the transcript blocks.
        let blocks =
            if self.message.role == MessageRole::User && self.message.attachment_start.is_some() {
                self.user_rows(&id, cx)
            } else {
                self.content_rows(cx)
            };
        let body = div().flex().flex_col().gap_2().children(blocks);
        let message = if self.message.role == MessageRole::User {
            Bubble::new()
                .content(BubbleContent::new().child(body))
                .into_any_element()
        } else {
            body.into_any_element()
        };
        // Keep prose at a readable measure inside the full-width viewport.
        div().id(id).w_full().flex().justify_center().py_3().child(
            div()
                .w_full()
                .max_w(px(READING_WIDTH))
                .px_4()
                .child(message),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::MessageView;
    use crate::chat::{Message, MessageContent, MessageId, Role};
    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{AppContext, TestAppContext, WindowOptions};

    #[gpui_kit::test]
    fn attachments_can_be_expanded_and_collapsed(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (window, _) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |_, cx| {
                cx.new(|_| MessageView {
                    message: std::sync::Arc::new(Message {
                        id: MessageId::new(1),
                        acp_id: None,
                        role: Role::User,
                        content: vec![
                            MessageContent::Text("Summarize this".to_owned()),
                            MessageContent::Text("A document excerpt".to_owned()),
                        ],
                        attachment_start: Some(1),
                        local: true,
                    }),
                    open: Default::default(),
                    remeasure: None,
                })
            })
            .expect("open message window")
        });
        cx.update_window(window, |_, window, cx| {
            let trigger = "1-message-attachments";
            window.render_frame(cx);
            assert_eq!(window.find(trigger).label(), Some("▸ Attachments · 1"));
            window.click(trigger, cx);
            assert_eq!(window.find(trigger).label(), Some("▾ Attachments · 1"));
            window.click(trigger, cx);
            assert_eq!(window.find(trigger).label(), Some("▸ Attachments · 1"));
        })
        .unwrap();
    }
}
