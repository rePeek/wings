use super::{Presentation, Row, RowKind, ToolCall};
use agent_client_protocol::schema::v1::{ContentBlock, SessionUpdate};

pub fn update(state: &mut Presentation, update: SessionUpdate) {
    match update {
        SessionUpdate::AgentMessageChunk(chunk) => append(state, RowKind::Answer, chunk.content),
        SessionUpdate::AgentThoughtChunk(chunk) => append(state, RowKind::Reasoning, chunk.content),
        SessionUpdate::UserMessageChunk(chunk) => append(state, RowKind::User, chunk.content),
        SessionUpdate::ToolCall(call) => {
            state.rows.push(Row {
                id: format!("tool-{}", call.tool_call_id),
                text: String::new(),
                kind: RowKind::Tool(ToolCall {
                    name: call.title,
                    arguments: call.raw_input.map(|v| v.to_string()).unwrap_or_default(),
                    result: call.raw_output.map(|v| v.to_string()),
                    failed: false,
                }),
            });
        }
        SessionUpdate::ToolCallUpdate(call) => {
            if let Some(row) = state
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
                    tool.failed =
                        status == agent_client_protocol::schema::v1::ToolCallStatus::Failed;
                }
            }
        }
        _ => {}
    }
}
fn append(state: &mut Presentation, kind: RowKind, content: ContentBlock) {
    let text = match content {
        ContentBlock::Text(t) => t.text,
        other => format!("{other:?}"),
    };
    if let Some(row) = state.rows.last_mut().filter(|r| r.kind == kind) {
        row.text.push_str(&text);
    } else {
        state.rows.push(Row {
            id: format!("{}-{}", state.session, state.rows.len()),
            kind,
            text,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_client_protocol::schema::v1::ContentChunk;

    #[test]
    fn streaming_keeps_row_identity_and_order() {
        let mut state = Presentation::default();
        for text in ["hello ", "world", "!"] {
            update(
                &mut state,
                SessionUpdate::AgentMessageChunk(ContentChunk::new(text.into())),
            );
        }
        assert_eq!(state.rows.len(), 1);
        assert_eq!(state.rows[0].text, "hello world!");
        let id = state.rows[0].id.clone();
        update(
            &mut state,
            SessionUpdate::AgentMessageChunk(ContentChunk::new(" more".into())),
        );
        assert_eq!(state.rows[0].id, id);
        update(
            &mut state,
            SessionUpdate::AgentThoughtChunk(ContentChunk::new("thinking".into())),
        );
        assert_eq!(state.rows.len(), 2);
    }
}
