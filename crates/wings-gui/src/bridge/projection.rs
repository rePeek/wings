use rig_harness::rig_core::message::{
    AssistantContent, Message, ToolCall as RigCall, ToolResult, ToolResultContent, UserContent,
};
use rig_harness::rig_ecs::agent::Conversation;

use super::protocol::{Row, RowKind, ToolCall};
pub(crate) fn status_text(activity: &rig_basics::activity::Activity) -> String {
    use rig_basics::activity::ActivityStatus;
    match &activity.status {
        ActivityStatus::RunningTools if !activity.tools.is_empty() => {
            let names: Vec<_> = activity
                .tools
                .iter()
                .map(|tool| format!("`{}`", tool.name))
                .collect();
            format!("running {}", names.join(", "))
        }
        status => status.to_string(),
    }
}
pub(crate) fn blocks(session: &str, conversation: &Conversation) -> Vec<Row> {
    use rig_harness::rig_core::conversation::TurnEnd;
    let messages = conversation.messages();
    let stops: std::collections::HashSet<_> = conversation
        .turns()
        .filter_map(|(_, record)| match record.end {
            Some(TurnEnd::Stopped { at, .. }) => at,
            _ => None,
        })
        .collect();
    let mut rows = Vec::new();
    for entry in conversation.entries() {
        let index = entry.index;
        let id = |part: &str| format!("{session}:{:?}:{part}", entry.id);
        match entry.message {
            Message::System { .. } => {}
            Message::User { .. } if entry.is_stop_marker() => {}
            Message::User { content } => {
                for (item, part) in content.iter().enumerate() {
                    match part {
                        UserContent::Text(text) => rows.push(Row {
                            id: id(&format!("text:{item}")),
                            kind: match entry.author {
                                Some(author) => RowKind::From(author.label()),
                                None => RowKind::User,
                            },
                            text: text.text.clone(),
                        }),
                        UserContent::ToolResult(_) => {}
                        other => rows.push(Row {
                            id: id(&format!("data:{item}")),
                            kind: RowKind::Data,
                            text: json_block(other),
                        }),
                    }
                }
            }
            Message::Assistant(reply) => {
                for (item, part) in reply.content.iter().enumerate() {
                    let id = id(&format!("item:{item}"));
                    match part {
                        AssistantContent::Text(text) => rows.push(Row {
                            id,
                            kind: RowKind::Answer,
                            text: text.text.clone(),
                        }),
                        AssistantContent::Reasoning(reasoning) if !reasoning.text.is_empty() => {
                            rows.push(Row {
                                id,
                                kind: RowKind::Reasoning,
                                text: reasoning.text.clone(),
                            });
                        }
                        AssistantContent::ToolCall(call) => {
                            let result = messages
                                .get(index + 1)
                                .and_then(|next| result_of(next, &call.id));
                            rows.push(Row {
                                id,
                                kind: RowKind::Tool(tool_call(call, result)),
                                text: String::new(),
                            });
                        }
                        other => rows.push(Row {
                            id,
                            kind: RowKind::Data,
                            text: json_block(other),
                        }),
                    }
                }
            }
        }
        if stops.contains(&entry.id) {
            rows.push(Row {
                id: id("stopped"),
                kind: RowKind::Stopped {
                    replied: matches!(entry.message, Message::Assistant(_)),
                },
                text: String::new(),
            });
        }
    }
    rows
}
fn result_of<'a>(
    message: &'a Message,
    id: &rig_harness::rig_core::message::CallId,
) -> Option<&'a ToolResult> {
    let Message::User { content } = message else {
        return None;
    };
    content.iter().find_map(|part| match part {
        UserContent::ToolResult(result) if &result.call == id => Some(result),
        _ => None,
    })
}
fn tool_call(call: &RigCall, result: Option<&ToolResult>) -> ToolCall {
    ToolCall {
        name: call.function.name.as_str().to_owned(),
        arguments: serde_json::to_string_pretty(&call.function.arguments).unwrap_or_default(),
        result: result.map(result_text),
        failed: result.is_some_and(|result| result.is_error),
    }
}
fn result_text(result: &ToolResult) -> String {
    result
        .content
        .iter()
        .map(|content| match content {
            ToolResultContent::Text(text) => text.text.clone(),
            ToolResultContent::Json { value } => {
                serde_json::to_string_pretty(value).unwrap_or_default()
            }
            ToolResultContent::Image(_) => "[image]".to_owned(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}
fn json_block(value: &impl serde::Serialize) -> String {
    format!(
        "```json\n{}\n```",
        serde_json::to_string_pretty(value).unwrap_or_default()
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    use rig_harness::rig_core::conversation::Conversation as Thread;
    use rig_harness::rig_core::message::{
        AssistantMessage, Reasoning, Text, ToolFunction, ToolName,
    };
    fn conversation() -> Conversation {
        let name = ToolName::new("read").unwrap();
        let call = RigCall::from_wire(
            "c1",
            ToolFunction::new(name.clone(), serde_json::json!({"path": "README.md"})),
        );
        Conversation::from(Thread::from_messages([
            Message::user("hello"),
            Message::Assistant(AssistantMessage::new(vec![
                AssistantContent::Reasoning(Reasoning {
                    text: "look first".into(),
                    ..Default::default()
                }),
                AssistantContent::ToolCall(call.clone()),
                AssistantContent::Text(Text::new("reading it")),
            ])),
            Message::User {
                content: vec![UserContent::ToolResult(ToolResult {
                    call: call.id.clone(),
                    name,
                    content: vec![ToolResultContent::Text(Text::new("file body"))],
                    is_error: false,
                })],
            },
        ]))
    }
    #[test]
    fn projects_parts_as_typed_blocks() {
        let rows = blocks("s", &conversation());
        let kinds: Vec<_> = rows.iter().map(|row| &row.kind).collect();
        assert!(matches!(kinds[0], RowKind::User));
        assert_eq!(rows[0].text, "hello");
        assert!(matches!(kinds[1], RowKind::Reasoning));
        assert_eq!(rows[1].text, "look first");
        assert!(matches!(kinds[2], RowKind::Tool(_)));
        assert!(matches!(kinds[3], RowKind::Answer));
        assert_eq!(rows[3].text, "reading it");
        assert_eq!(rows.len(), 4, "the tool result stays with its call");
        let RowKind::Tool(tool) = &rows[2].kind else {
            unreachable!()
        };
        assert_eq!(tool.name, "read");
        assert!(tool.arguments.contains("README.md"));
        assert_eq!(tool.result.as_deref(), Some("file body"));
        assert!(!tool.failed);
        assert_ne!(rows[1].id, rows[2].id);
        assert!(rows[2].id.starts_with("s:"));
    }
    #[test]
    fn folds_a_short_answered_tool_call_and_keeps_reasoning_folded() {
        let rows = blocks("s", &conversation());
        let RowKind::Tool(tool) = &rows[2].kind else {
            unreachable!()
        };
        assert!(!tool.is_long());
        assert!(rows[2].kind.starts_open());
        assert!(rows[2].kind.is_foldable());
        assert!(rows[1].kind.is_foldable());
        assert!(!rows[1].kind.starts_open());
        assert!(!rows[0].kind.is_foldable());
    }
    #[test]
    fn skips_a_system_prompt_the_user_does_not_read() {
        let conversation = Conversation::from(Thread::from_messages([
            Message::system("system prompt"),
            Message::user("hello"),
        ]));
        let rows = blocks("s", &conversation);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].text, "hello");
    }
    #[test]
    fn marks_where_a_stop_cut_a_turn_off() {
        use rig_harness::rig_core::conversation::TurnEnd;
        let mut thread =
            Thread::from_messages([Message::user("hello"), Message::assistant("cut short")]);
        let at = thread.id(1).unwrap();
        thread.open_turn();
        assert!(thread.end_turn(TurnEnd::Stopped {
            by: None,
            at: Some(at),
            calls: Vec::new(),
        }));
        let rows = blocks("s", &Conversation::from(thread));
        assert_eq!(rows.len(), 3);
        assert!(matches!(
            rows.last().map(|row| &row.kind),
            Some(RowKind::Stopped { replied: true })
        ));
    }
}
