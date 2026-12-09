use super::message::MessageView;
use agent_client_protocol::schema::v1::{ContentBlock, SessionId, SessionUpdate, ToolCallStatus};
use gpui_kit::{
    component::message_scroller::{MessageScroller, MessageScrollerState},
    *,
};
use std::{collections::HashMap, rc::Rc};
pub(crate) struct SessionView {
    rows: Rc<Vec<Entity<MessageView>>>,
    scroll: Entity<MessageScrollerState>,
}
impl SessionView {
    pub(crate) fn new(cx: &mut Context<Self>) -> Self {
        Self {
            rows: Rc::new(Vec::new()),
            scroll: cx.new(|cx| MessageScrollerState::new(0, cx)),
        }
    }
    pub(crate) fn sync(&mut self, rows: &[Row], cx: &mut Context<Self>) {
        let old: HashMap<_, _> = self
            .rows
            .iter()
            .map(|view| (view.read(cx).row.id.clone(), view.clone()))
            .collect();
        let mut changed = Vec::new();
        let next: Vec<_> = rows
            .iter()
            .enumerate()
            .map(|(ix, row)| {
                if let Some(view) = old.get(&row.id) {
                    if view.read(cx).row != *row {
                        view.update(cx, |view, cx| {
                            view.row = row.clone();
                            cx.notify();
                        });
                        changed.push(ix);
                    }
                    view.clone()
                } else {
                    let scroll = self.scroll.downgrade();
                    cx.new(|_| MessageView::new(row.clone(), scroll, ix))
                }
            })
            .collect();
        let prefix = next
            .iter()
            .zip(self.rows.iter())
            .take_while(|(a, b)| a == b)
            .count();
        let old_len = self.rows.len();
        self.rows = Rc::new(next);
        self.scroll.update(cx, |scroll, cx| {
            if prefix != old_len || rows.len() != old_len {
                scroll.splice(prefix..old_len, rows.len() - prefix, cx);
            }
            for ix in changed {
                scroll.remeasure_items(ix..ix + 1, cx);
            }
        });
        cx.notify();
    }
}
impl Render for SessionView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        if self.rows.is_empty() {
            return div()
                .p_4()
                .child("Send a message to start.")
                .into_any_element();
        }
        let rows = self.rows.clone();
        MessageScroller::new("transcript", self.scroll.clone(), move |ix, _, _| {
            rows[ix].clone()
        })
        .size_full()
        .into_any_element()
    }
}

/// GUI-owned display state. Protocol events are never mirrored into another protocol.
pub struct SessionState {
    pub id: SessionId,
    pub rows: Vec<Row>,
    pub busy: bool,
}
impl SessionState {
    pub fn new(id: SessionId) -> Self {
        Self {
            id,
            rows: Vec::new(),
            busy: false,
        }
    }
    pub fn push(&mut self, kind: RowKind, text: String) {
        self.rows.push(Row {
            id: format!("{}-{}", self.id, self.rows.len()),
            kind,
            text,
        });
    }
    pub fn update(&mut self, update: SessionUpdate) {
        match update {
            SessionUpdate::AgentMessageChunk(chunk) => self.append(RowKind::Answer, chunk.content),
            SessionUpdate::AgentThoughtChunk(chunk) => {
                self.append(RowKind::Reasoning, chunk.content)
            }
            SessionUpdate::UserMessageChunk(chunk) => self.append(RowKind::User, chunk.content),
            SessionUpdate::ToolCall(call) => self.rows.push(Row {
                id: format!("tool-{}", call.tool_call_id),
                text: String::new(),
                kind: RowKind::Tool(ToolCard {
                    name: call.title,
                    arguments: call.raw_input.map(|v| v.to_string()).unwrap_or_default(),
                    result: call.raw_output.map(|v| v.to_string()),
                    failed: call.status == ToolCallStatus::Failed,
                }),
            }),
            SessionUpdate::ToolCallUpdate(call) => {
                if let Some(row) = self
                    .rows
                    .iter_mut()
                    .find(|r| r.id == format!("tool-{}", call.tool_call_id))
                    && let RowKind::Tool(tool) = &mut row.kind
                {
                    if let Some(title) = call.fields.title {
                        tool.name = title;
                    }
                    if let Some(input) = call.fields.raw_input {
                        tool.arguments = input.to_string();
                    }
                    if let Some(output) = call.fields.raw_output {
                        tool.result = Some(output.to_string());
                    }
                    if let Some(status) = call.fields.status {
                        tool.failed = status == ToolCallStatus::Failed;
                    }
                }
            }
            _ => {}
        }
    }
    fn append(&mut self, kind: RowKind, content: ContentBlock) {
        let text = match content {
            ContentBlock::Text(t) => t.text,
            other => format!("{other:?}"),
        };
        if let Some(row) = self.rows.last_mut().filter(|r| r.kind == kind) {
            row.text.push_str(&text);
        } else {
            self.push(kind, text);
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub id: String,
    pub kind: RowKind,
    pub text: String,
}
#[derive(Clone, Debug, PartialEq)]
pub enum RowKind {
    User,
    Answer,
    Reasoning,
    Tool(ToolCard),
    Stopped { replied: bool },
}
/// Render-only summary; ACP ToolCall and ToolCallUpdate remain SDK types.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolCard {
    pub name: String,
    pub arguments: String,
    pub result: Option<String>,
    pub failed: bool,
}
impl RowKind {
    pub fn label(&self) -> String {
        match self {
            Self::User => "You".into(),
            Self::Answer => "Assistant".into(),
            Self::Reasoning => "Thinking".into(),
            Self::Tool(tool) if tool.failed => format!("Tool · {} · failed", tool.name),
            Self::Tool(tool) => format!("Tool · {}", tool.name),
            Self::Stopped { replied: true } => "Stopped".into(),
            Self::Stopped { replied: false } => "Stopped before replying".into(),
        }
    }
    pub fn is_foldable(&self) -> bool {
        matches!(self, Self::Reasoning | Self::Tool(_))
    }
    pub fn starts_open(&self) -> bool {
        matches!(self, Self::Tool(tool) if tool.result.is_some() && !tool.is_long())
    }
}
impl ToolCard {
    pub fn is_long(&self) -> bool {
        self.arguments.lines().count()
            + self
                .result
                .as_deref()
                .map_or(0, |text| text.lines().count())
            > 8
    }
}

#[cfg(test)]
mod tests {
    use super::{Row, RowKind, SessionState, SessionView};
    use agent_client_protocol::schema::v1::{ContentChunk, SessionId, SessionUpdate};
    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{AppContext, TestAppContext, WindowOptions};

    #[test]
    fn streaming_keeps_row_identity_and_order() {
        let mut state = SessionState::new(SessionId::new("test"));
        for text in ["hello ", "world", "!"] {
            state.update(SessionUpdate::AgentMessageChunk(ContentChunk::new(
                text.into(),
            )));
        }
        assert_eq!(state.rows.len(), 1);
        assert_eq!(state.rows[0].text, "hello world!");
        let id = state.rows[0].id.clone();
        state.update(SessionUpdate::AgentMessageChunk(ContentChunk::new(
            " more".into(),
        )));
        assert_eq!(state.rows[0].id, id);
        state.update(SessionUpdate::AgentThoughtChunk(ContentChunk::new(
            "thinking".into(),
        )));
        assert_eq!(state.rows.len(), 2);
    }

    #[gpui_kit::test]
    fn transcript_updates_keep_identity_and_switch_removes_old_rows(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |_, cx| {
                cx.new(SessionView::new)
            })
            .unwrap()
        });
        let mut rows: Vec<_> = (0..100)
            .map(|ix| Row {
                id: format!("session-a:{ix}"),
                kind: RowKind::Answer,
                text: format!("Message {ix}"),
            })
            .collect();
        cx.update(|cx| view.update(cx, |view, cx| view.sync(&rows, cx)));
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        let first = cx.update(|cx| view.read(cx).rows[0].clone());
        rows[0].text.push_str(" streamed update");
        cx.update(|cx| view.update(cx, |view, cx| view.sync(&rows, cx)));
        cx.update(|cx| {
            assert_eq!(view.read(cx).rows[0], first);
            assert!(first.read(cx).row.text.ends_with("streamed update"));
            view.read(cx).scroll.clone().update(cx, |scroll, cx| {
                scroll.scroll_to_item(90, cx);
            });
        });
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        cx.update(|cx| assert!(view.read(cx).scroll.read(cx).logical_scroll_top().item_ix > 0));
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.sync(
                    &[Row {
                        id: "session-b:0".into(),
                        kind: RowKind::User,
                        text: "New session".into(),
                    }],
                    cx,
                )
            })
        });
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        cx.update(|cx| {
            assert_eq!(view.read(cx).scroll.read(cx).item_count(), 1);
            assert_ne!(view.read(cx).rows[0], first);
        });
    }
}
