use agent_client_protocol::schema::v1::{ContentBlock, SessionId, SessionUpdate, ToolCallStatus};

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
    use super::*;
    use agent_client_protocol::schema::v1::ContentChunk;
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
}
