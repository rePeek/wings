use agent_client_protocol::schema::v1::{ContentBlock, SessionUpdate, ToolCallStatus};
use std::sync::atomic::{AtomicUsize, Ordering};

/// Row identities stay unique across conversations so switching sessions cannot
/// resurrect an entity that belonged to the previous transcript.
static ROW_IDS: AtomicUsize = AtomicUsize::new(0);

fn row_id() -> String {
    format!("row-{}", ROW_IDS.fetch_add(1, Ordering::Relaxed))
}

/// Wings' display model of the conversation currently on screen.
///
/// The agent owns session history and persistence; this only holds what the
/// window renders, merging streamed chunks into readable rows.
#[derive(Default)]
pub(crate) struct Conversation {
    pub(crate) rows: Vec<Row>,
}

impl Conversation {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn push_user(&mut self, text: String) {
        self.push(RowKind::User, text);
    }

    pub(crate) fn push(&mut self, kind: RowKind, text: String) {
        self.rows.push(Row {
            id: row_id(),
            kind,
            text,
        });
    }

    pub(crate) fn apply(&mut self, update: SessionUpdate) {
        match update {
            SessionUpdate::AgentMessageChunk(chunk) => {
                self.append_content(RowKind::Answer, chunk.content)
            }
            SessionUpdate::AgentThoughtChunk(chunk) => {
                self.append_content(RowKind::Reasoning, chunk.content)
            }
            SessionUpdate::UserMessageChunk(chunk) => {
                self.append_content(RowKind::User, chunk.content)
            }
            SessionUpdate::ToolCall(call) => self.rows.push(Row {
                id: row_id(),
                text: String::new(),
                kind: RowKind::Tool(ToolCard {
                    tool_call_id: call.tool_call_id,
                    name: call.title,
                    arguments: call
                        .raw_input
                        .map(|value| value.to_string())
                        .unwrap_or_default(),
                    result: call.raw_output.map(|value| value.to_string()),
                    failed: call.status == ToolCallStatus::Failed,
                }),
            }),
            SessionUpdate::ToolCallUpdate(call) => {
                if let Some(row) = self
                    .rows
                    .iter_mut()
                    .find(|row| matches!(&row.kind, RowKind::Tool(tool) if tool.tool_call_id == call.tool_call_id))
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

    /// Appends text to the current row of the same kind, so a streamed answer
    /// updates one row instead of creating one row per chunk.
    fn append_content(&mut self, kind: RowKind, content: ContentBlock) {
        let text = match content {
            ContentBlock::Text(text) => text.text,
            other => format!("{other:?}"),
        };
        if let Some(row) = self.rows.last_mut().filter(|row| row.kind == kind) {
            row.text.push_str(&text);
        } else {
            self.push(kind, text);
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Row {
    pub(crate) id: String,
    pub(crate) kind: RowKind,
    pub(crate) text: String,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum RowKind {
    User,
    Answer,
    Reasoning,
    Tool(ToolCard),
    Stopped { replied: bool },
}

/// Render-only summary; ACP ToolCall and ToolCallUpdate stay SDK types.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ToolCard {
    pub(crate) tool_call_id: agent_client_protocol::schema::v1::ToolCallId,
    pub(crate) name: String,
    pub(crate) arguments: String,
    pub(crate) result: Option<String>,
    pub(crate) failed: bool,
}

#[cfg(test)]
mod tests {
    use super::{Conversation, RowKind};
    use agent_client_protocol::schema::v1::{ContentChunk, SessionUpdate};

    fn chunk(text: &str) -> SessionUpdate {
        SessionUpdate::AgentMessageChunk(ContentChunk::new(text.to_owned().into()))
    }

    #[test]
    fn streaming_chunks_merge_into_one_row() {
        let mut conversation = Conversation::new();
        for text in ["hello ", "world", "!"] {
            conversation.apply(chunk(text));
        }
        assert_eq!(conversation.rows.len(), 1);
        assert_eq!(conversation.rows[0].kind, RowKind::Answer);
        assert_eq!(conversation.rows[0].text, "hello world!");

        let id = conversation.rows[0].id.clone();
        conversation.apply(chunk(" more"));
        assert_eq!(conversation.rows[0].id, id);

        conversation.apply(SessionUpdate::AgentThoughtChunk(ContentChunk::new(
            "thinking".into(),
        )));
        assert_eq!(conversation.rows.len(), 2);
        assert_eq!(conversation.rows[1].kind, RowKind::Reasoning);
    }

    #[test]
    fn rows_of_different_conversations_are_never_reused() {
        let mut first = Conversation::new();
        first.push_user("one".into());
        let mut second = Conversation::new();
        second.push_user("two".into());
        assert_ne!(first.rows[0].id, second.rows[0].id);
    }
}

#[cfg(test)]
mod tool_identity_tests {
    use super::*;

    #[test]
    fn tool_ids_are_display_unique_but_updates_use_protocol_ids() {
        use agent_client_protocol::schema::v1::{ToolCall, ToolCallUpdate, ToolCallUpdateFields};
        let call = || SessionUpdate::ToolCall(ToolCall::new("shared", "Read"));
        let mut first = Conversation::new();
        let mut second = Conversation::new();
        first.apply(call());
        second.apply(call());
        assert_ne!(first.rows[0].id, second.rows[0].id);
        let display_id = second.rows[0].id.clone();
        second.apply(SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
            "shared",
            ToolCallUpdateFields::new()
                .status(ToolCallStatus::Failed)
                .title("Read failed"),
        )));
        assert_eq!(second.rows[0].id, display_id);
        assert!(
            matches!(&second.rows[0].kind, RowKind::Tool(tool) if tool.failed && tool.name == "Read failed")
        );
        assert!(matches!(&first.rows[0].kind, RowKind::Tool(tool) if !tool.failed));
    }
}
