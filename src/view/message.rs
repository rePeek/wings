use gpui_kit::{
    component::{
        ActiveTheme,
        button::Button,
        collapsible::Collapsible,
        text::{TextView, TextViewState},
    },
    *,
};
use serde_json::Value;
use wings_session::Message;

struct Block {
    label: Option<String>,
    text: SharedString,
    open: bool,
    // Owned beyond virtual-row unmounts; initialized only once this block is visible.
    view: Option<Entity<TextViewState>>,
    subscription: Option<Subscription>,
}
pub(crate) struct MessageView {
    role: String,
    model: Option<String>,
    blocks: Vec<Block>,
    remeasure: Option<(
        WeakEntity<gpui_kit::component::message_scroller::MessageScrollerState>,
        usize,
    )>,
}
impl MessageView {
    pub(crate) fn with_scroller(
        mut self,
        scroll: WeakEntity<gpui_kit::component::message_scroller::MessageScrollerState>,
        row: usize,
    ) -> Self {
        self.remeasure = Some((scroll, row));
        self
    }
    pub(crate) fn new(message: &Message) -> Self {
        let role = message.role().to_owned();
        let tool_result = role == "toolResult";
        let mut blocks = Vec::new();
        let mut push = |value: &Value| {
            let (label, text) = match value {
                Value::String(text) => (None, text.clone()),
                Value::Object(map) => match map.get("type").and_then(Value::as_str) {
                    Some("text") => (
                        None,
                        map.get("text")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned(),
                    ),
                    Some("thinking") => (
                        Some("Thinking".into()),
                        map.get("thinking")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned(),
                    ),
                    Some("toolCall") => (
                        Some(format!(
                            "Tool · {}",
                            map.get("name").and_then(Value::as_str).unwrap_or("Unknown")
                        )),
                        format!(
                            "```json\n{}\n```",
                            serde_json::to_string_pretty(
                                map.get("arguments").unwrap_or(&Value::Null)
                            )
                            .unwrap()
                        ),
                    ),
                    Some("image") => {
                        match (
                            map.get("mimeType").and_then(Value::as_str),
                            map.get("data").and_then(Value::as_str),
                        ) {
                            (
                                Some(
                                    mime
                                    @ ("image/png" | "image/jpeg" | "image/gif" | "image/webp"),
                                ),
                                Some(data),
                            ) => (
                                None,
                                format!("![Attached image](data:{mime};base64,{data})"),
                            ),
                            _ => (Some("Image data".into()), json_text(value)),
                        }
                    }
                    _ => (Some("Unknown content".into()), json_text(value)),
                },
                _ => (Some("Unknown content".into()), json_text(value)),
            };
            blocks.push(Block {
                label: if tool_result {
                    Some("Tool result".into())
                } else {
                    label
                },
                text: text.into(),
                open: false,
                view: None,
                subscription: None,
            });
        };
        match message.data().get("content") {
            Some(Value::Array(items)) => {
                for item in items {
                    push(item);
                }
            }
            Some(value) => push(value),
            None => push(&Value::String(json_text(
                &serde_json::to_value(message).unwrap(),
            ))),
        }
        if blocks.is_empty() {
            blocks.push(Block {
                label: None,
                text: "No content".into(),
                open: false,
                view: None,
                subscription: None,
            });
        }
        Self {
            role,
            model: message
                .data()
                .get("model")
                .and_then(Value::as_str)
                .map(str::to_owned),
            blocks,
            remeasure: None,
        }
    }

    fn prepare_text(&mut self, cx: &mut Context<Self>) {
        for index in 0..self.blocks.len() {
            let block = &mut self.blocks[index];
            if block.view.is_some() || (block.label.is_some() && !block.open) {
                continue;
            }
            let view = cx.new(|cx| TextViewState::markdown(&block.text, cx));
            let mut rendered = view.read(cx).rendered_text();
            block.subscription = Some(cx.observe(&view, move |this, view, cx| {
                let current = view.read(cx).rendered_text();
                if current == rendered {
                    return;
                }
                rendered = current;
                // Parser completion changes height, selection notifications do not.
                if let Some((scroll, row)) = &this.remeasure {
                    let _ =
                        scroll.update(cx, |scroll, cx| scroll.remeasure_items(*row..*row + 1, cx));
                }
                cx.notify();
            }));
            block.view = Some(view);
        }
    }
}
fn json_text(value: &Value) -> String {
    format!(
        "```json\n{}\n```",
        serde_json::to_string_pretty(value).unwrap()
    )
}
impl Render for MessageView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.prepare_text(cx);
        let role = match self.role.as_str() {
            "user" => "You",
            "assistant" => "Assistant",
            "toolResult" => "Tool",
            other => other,
        };
        let mut body = div().flex().flex_col().gap_3().min_w_0().w_full().child(
            div()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(match &self.model {
                    Some(model) => format!("{role} · {model}"),
                    None => role.to_owned(),
                }),
        );
        for (index, block) in self.blocks.iter().enumerate() {
            let text = block
                .view
                .as_ref()
                .map(|view| TextView::new(view).selectable(true).w_full().min_w_0());
            if let Some(label) = &block.label {
                body = body.child(
                    Collapsible::new()
                        .open(block.open)
                        .child(
                            Button::new(("disclosure", index))
                                .label(format!("{} {label}", if block.open { "▾" } else { "▸" }))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.blocks[index].open = !this.blocks[index].open;
                                    if let Some((scroll, row)) = &this.remeasure {
                                        let _ = scroll.update(cx, |scroll, cx| {
                                            scroll.remeasure_items(*row..*row + 1, cx)
                                        });
                                    }
                                    cx.notify();
                                })),
                        )
                        .content(div().children(text)),
                );
            } else {
                body = body.children(text);
            }
        }
        let mut row = div().p_4().w_full().min_w_0();
        if self.role == "user" {
            row = row.bg(cx.theme().muted);
        }
        row.child(body)
    }
}

#[cfg(test)]
impl MessageView {
    pub(super) fn text_state_ids(&self) -> Vec<Option<EntityId>> {
        self.blocks
            .iter()
            .map(|block| block.view.as_ref().map(Entity::entity_id))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::MessageView;
    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{AppContext, TestAppContext, WindowOptions};
    use serde_json::json;
    use wings_session::Message;

    #[test]
    fn content_variants_keep_text_and_unknown_data() {
        let message: Message = serde_json::from_value(json!({"role":"assistant","content":[
            {"type":"text","text":"# Answer"},
            {"type":"thinking","thinking":"Reasoning"},
            {"type":"toolCall","name":"read","arguments":{"path":"file"}},
            {"type":"future","nested":[1,true]}]}))
        .unwrap();
        let view = MessageView::new(&message);
        assert_eq!(view.blocks.len(), 4);
        assert_eq!(view.blocks[0].text.as_ref(), "# Answer");
        assert_eq!(view.blocks[1].label.as_deref(), Some("Thinking"));
        assert!(view.blocks[2].text.contains("file"));
        assert!(view.blocks[3].text.contains("nested"));
        let result: Message =
            serde_json::from_value(json!({"role":"toolResult","content":"plain output"})).unwrap();
        assert_eq!(
            MessageView::new(&result).blocks[0].label.as_deref(),
            Some("Tool result")
        );
    }

    #[gpui_kit::test]
    fn thinking_disclosure_works_with_pointer_and_keyboard(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let message: Message = serde_json::from_value(
            json!({"role":"assistant","content":[{"type":"thinking","thinking":"Details"}]}),
        )
        .unwrap();
        let (handle, view) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |_, cx| {
                cx.new(|_| MessageView::new(&message))
            })
            .unwrap()
        });
        cx.update(|cx| assert_eq!(view.read(cx).text_state_ids(), vec![None]));
        cx.update_window(handle, |_, window, cx| {
            window.click(("disclosure", 0usize), cx)
        })
        .unwrap();
        cx.run_until_parked();
        cx.update(|cx| assert!(view.read(cx).blocks[0].open));
        let text_ids = cx.update(|cx| view.read(cx).text_state_ids());
        assert!(text_ids[0].is_some());
        cx.update_window(handle, |_, window, cx| {
            window.press("tab", cx);
            window.press("space", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update(|cx| assert!(!view.read(cx).blocks[0].open));
        cx.update_window(handle, |_, window, cx| {
            window.press("space", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update(|cx| assert_eq!(view.read(cx).text_state_ids(), text_ids));
    }
}
