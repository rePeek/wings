use agent_client_protocol::v1::schema as acp;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

static MESSAGE_IDS: AtomicU64 = AtomicU64::new(0);

fn next_message_id() -> MessageId {
    MessageId(MESSAGE_IDS.fetch_add(1, Ordering::Relaxed))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MessageId(u64);

impl MessageId {
    #[cfg(test)]
    pub fn new(value: u64) -> Self {
        Self(value)
    }
}

impl std::fmt::Display for MessageId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    User,
    Assistant,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    pub id: MessageId,
    pub acp_id: Option<acp::MessageId>,
    pub role: Role,
    pub content: Vec<MessageContent>,
    /// Local user input stays inline; content from this index on is shown as
    /// collapsible attachments.
    pub attachment_start: Option<usize>,
    /// A locally submitted message already has its content; an ACP echo of it
    /// only adopts the protocol id.
    pub local: bool,
}

impl Message {
    #[cfg(test)]
    pub fn text(&self) -> String {
        self.content
            .iter()
            .filter_map(|content| match content {
                MessageContent::Text(text) => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum MessageContent {
    Text(String),
    Thinking(String),
    Tool(Box<acp::ToolCall>),
    Content(Box<acp::ContentBlock>),
    Stopped { replied: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TranscriptChange {
    Appended { index: usize },
    Updated { index: usize },
    Reset,
}

#[derive(Clone, Copy)]
enum Block {
    Text,
    Thinking,
}

#[derive(Clone, Default)]
pub(crate) struct Transcript {
    messages: Arc<Vec<Arc<Message>>>,
}

impl Transcript {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn shared(&self) -> Arc<Vec<Arc<Message>>> {
        self.messages.clone()
    }

    pub(crate) fn push_user(&mut self, content: &[acp::ContentBlock]) -> TranscriptChange {
        let mut blocks: Vec<_> = content.iter().cloned().filter_map(display).collect();
        if blocks.is_empty() {
            blocks.push(MessageContent::Text(String::new()));
        }
        let attachment_start = (content.len() > 1).then_some(blocks.len().min(1));
        let messages = Arc::make_mut(&mut self.messages);
        messages.push(Arc::new(Message {
            id: next_message_id(),
            acp_id: None,
            role: Role::User,
            content: blocks,
            attachment_start,
            local: true,
        }));
        TranscriptChange::Appended {
            index: messages.len() - 1,
        }
    }

    pub(crate) fn push_stopped(&mut self, replied: bool) -> TranscriptChange {
        self.push_message(Role::Assistant, MessageContent::Stopped { replied })
    }

    pub(crate) fn apply(&mut self, update: acp::SessionUpdate) -> Vec<TranscriptChange> {
        match update {
            acp::SessionUpdate::AgentMessageChunk(chunk) => self.append(
                Role::Assistant,
                Block::Text,
                chunk.content,
                chunk.message_id,
            ),
            acp::SessionUpdate::AgentThoughtChunk(chunk) => self.append(
                Role::Assistant,
                Block::Thinking,
                chunk.content,
                chunk.message_id,
            ),
            acp::SessionUpdate::UserMessageChunk(chunk) => {
                self.append_user_chunk(chunk.content, chunk.message_id)
            }
            acp::SessionUpdate::ToolCall(call) => {
                let (index, opened) = self.blocks(Role::Assistant, None);
                self.message_blocks(index)
                    .push(MessageContent::Tool(Box::new(call)));
                vec![if opened {
                    TranscriptChange::Appended { index }
                } else {
                    TranscriptChange::Updated { index }
                }]
            }
            acp::SessionUpdate::ToolCallUpdate(call) => {
                let messages = Arc::make_mut(&mut self.messages);
                for (index, message) in messages.iter_mut().enumerate() {
                    let Some(position) = message.content.iter().position(|content| {
                        matches!(content, MessageContent::Tool(tool) if tool.tool_call_id == call.tool_call_id)
                    }) else {
                        continue;
                    };
                    let message = Arc::make_mut(message);
                    if let MessageContent::Tool(tool) = &mut message.content[position] {
                        tool.update(call.fields);
                    }
                    return vec![TranscriptChange::Updated { index }];
                }
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    fn push_message(&mut self, role: Role, content: MessageContent) -> TranscriptChange {
        let messages = Arc::make_mut(&mut self.messages);
        messages.push(Arc::new(Message {
            id: next_message_id(),
            acp_id: None,
            role,
            content: vec![content],
            attachment_start: None,
            local: false,
        }));
        TranscriptChange::Appended {
            index: messages.len() - 1,
        }
    }

    fn blocks(&mut self, role: Role, acp_id: Option<&acp::MessageId>) -> (usize, bool) {
        let messages = Arc::make_mut(&mut self.messages);
        if let Some(acp_id) = acp_id {
            if let Some(index) = messages.iter().rposition(|message| {
                message.role == role && message.acp_id.as_ref() == Some(acp_id)
            }) {
                return (index, false);
            }
            if role == Role::User
                && let Some(last) = messages.last_mut()
                && last.role == Role::User
                && last.acp_id.is_none()
                && last.local
            {
                let last = Arc::make_mut(last);
                last.acp_id = Some(acp_id.clone());
                return (messages.len() - 1, false);
            }
        } else if let Some(last) = messages.last()
            && last.role == role
            && last.acp_id.is_none()
        {
            return (messages.len() - 1, false);
        }
        let index = messages.len();
        messages.push(Arc::new(Message {
            id: next_message_id(),
            acp_id: acp_id.cloned(),
            role,
            content: Vec::new(),
            attachment_start: None,
            local: false,
        }));
        (index, true)
    }

    fn message_blocks(&mut self, index: usize) -> &mut Vec<MessageContent> {
        let messages = Arc::make_mut(&mut self.messages);
        &mut Arc::make_mut(&mut messages[index]).content
    }

    fn append_user_chunk(
        &mut self,
        content: acp::ContentBlock,
        message_id: Option<acp::MessageId>,
    ) -> Vec<TranscriptChange> {
        let handled = {
            let messages = Arc::make_mut(&mut self.messages);
            if let Some(id) = message_id.as_ref() {
                if let Some(index) = messages.iter().rposition(|message| {
                    message.role == Role::User && message.acp_id.as_ref() == Some(id)
                }) {
                    messages[index].local
                } else if let Some(index) = messages.iter().rposition(|message| {
                    message.role == Role::User && message.local && message.acp_id.is_none()
                }) {
                    Arc::make_mut(&mut messages[index]).acp_id = Some(id.clone());
                    true
                } else {
                    false
                }
            } else {
                messages
                    .last()
                    .is_some_and(|last| last.role == Role::User && last.local)
            }
        };
        if handled {
            return Vec::new();
        }
        self.append(Role::User, Block::Text, content, message_id)
    }

    fn append(
        &mut self,
        role: Role,
        block: Block,
        content: acp::ContentBlock,
        message_id: Option<acp::MessageId>,
    ) -> Vec<TranscriptChange> {
        let text = match content {
            acp::ContentBlock::Text(text) => text.text,
            other => return self.attach(role, other, message_id),
        };
        let (index, opened) = self.blocks(role, message_id.as_ref());
        let blocks = self.message_blocks(index);
        let same = match (block, blocks.last_mut()) {
            (Block::Text, Some(MessageContent::Text(existing))) => Some(existing),
            (Block::Thinking, Some(MessageContent::Thinking(existing))) => Some(existing),
            _ => None,
        };
        match same {
            Some(existing) => existing.push_str(&text),
            None => blocks.push(match block {
                Block::Text => MessageContent::Text(text),
                Block::Thinking => MessageContent::Thinking(text),
            }),
        }
        vec![if opened {
            TranscriptChange::Appended { index }
        } else {
            TranscriptChange::Updated { index }
        }]
    }

    fn attach(
        &mut self,
        role: Role,
        content: acp::ContentBlock,
        message_id: Option<acp::MessageId>,
    ) -> Vec<TranscriptChange> {
        let Some(content) = display(content) else {
            return Vec::new();
        };
        let (index, opened) = self.blocks(role, message_id.as_ref());
        self.message_blocks(index).push(content);
        vec![if opened {
            TranscriptChange::Appended { index }
        } else {
            TranscriptChange::Updated { index }
        }]
    }
}

fn display(content: acp::ContentBlock) -> Option<MessageContent> {
    match content {
        acp::ContentBlock::Text(text) => Some(MessageContent::Text(text.text)),
        other => Some(MessageContent::Content(Box::new(other))),
    }
}

impl std::fmt::Debug for Transcript {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Transcript")
            .field("messages", &self.messages.len())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::{MessageContent, Role, Transcript};
    use agent_client_protocol::v1::schema as acp;

    fn chunk(text: &str) -> acp::SessionUpdate {
        acp::SessionUpdate::AgentMessageChunk(acp::ContentChunk::new(text.to_owned().into()))
    }

    #[test]
    fn streaming_chunks_grow_one_block_not_one_message() {
        let mut conversation = Transcript::new();
        for text in ["hello ", "world", "!"] {
            conversation.apply(chunk(text));
        }
        let messages = conversation.shared();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].role, Role::Assistant);
        assert_eq!(messages[0].text(), "hello world!");

        let id = messages[0].id;
        conversation.apply(chunk(" more"));
        let messages = conversation.shared();
        assert_eq!(messages[0].id, id);
        assert_eq!(messages[0].text(), "hello world! more");

        conversation.apply(acp::SessionUpdate::AgentThoughtChunk(
            acp::ContentChunk::new("thinking".into()),
        ));
        let messages = conversation.shared();
        assert_eq!(messages.len(), 1);
        assert_eq!(
            messages[0].content.last(),
            Some(&MessageContent::Thinking("thinking".into()))
        );
    }

    #[test]
    fn a_user_turn_opens_its_own_message() {
        let mut conversation = Transcript::new();
        conversation.apply(acp::SessionUpdate::UserMessageChunk(
            acp::ContentChunk::new("hi".into()),
        ));
        conversation.apply(chunk("hello"));
        conversation.push_user(&[acp::ContentBlock::from("second".to_owned())]);
        let messages = conversation.shared();
        assert_eq!(messages.len(), 3);
        assert_eq!(
            messages.iter().map(|m| m.role).collect::<Vec<_>>(),
            [Role::User, Role::Assistant, Role::User]
        );
    }

    #[test]
    fn messages_of_different_conversations_are_never_reused() {
        let mut first = Transcript::new();
        first.push_user(&[acp::ContentBlock::from("one".to_owned())]);
        let mut second = Transcript::new();
        second.push_user(&[acp::ContentBlock::from("two".to_owned())]);
        assert_ne!(first.shared()[0].id, second.shared()[0].id);
    }
}

#[cfg(test)]
mod tool_identity_tests {
    use super::*;
    use agent_client_protocol::v1::schema as acp;

    #[test]
    fn tool_updates_find_the_card_by_protocol_id() {
        let call = || acp::SessionUpdate::ToolCall(acp::ToolCall::new("shared", "Read"));
        let mut first = Transcript::new();
        let mut second = Transcript::new();
        first.apply(call());
        second.apply(call());
        assert_ne!(first.shared()[0].id, second.shared()[0].id);

        second.apply(acp::SessionUpdate::ToolCallUpdate(
            acp::ToolCallUpdate::new(
                "shared",
                acp::ToolCallUpdateFields::new()
                    .status(acp::ToolCallStatus::Failed)
                    .title("Read failed"),
            ),
        ));
        let second = second.shared();
        let MessageContent::Tool(tool) = &second[0].content[0] else {
            panic!("expected a tool call");
        };
        assert_eq!(tool.status, acp::ToolCallStatus::Failed);
        assert_eq!(tool.title, "Read failed");
        let MessageContent::Tool(first) = &first.shared()[0].content[0] else {
            panic!("expected a tool call");
        };
        assert_ne!(first.status, acp::ToolCallStatus::Failed);
    }
}

#[cfg(test)]
mod change_tests {
    use super::{Transcript, TranscriptChange};
    use agent_client_protocol::v1::schema as acp;

    fn text(text: &str) -> acp::SessionUpdate {
        acp::SessionUpdate::AgentMessageChunk(acp::ContentChunk::new(text.to_owned().into()))
    }

    #[test]
    fn a_streamed_answer_reports_one_message_until_the_role_changes() {
        let mut conversation = Transcript::new();
        assert_eq!(
            conversation.apply(text("one")),
            [TranscriptChange::Appended { index: 0 }]
        );
        assert_eq!(
            conversation.apply(text(" two")),
            [TranscriptChange::Updated { index: 0 }]
        );
        assert_eq!(conversation.shared()[0].text(), "one two");

        conversation.push_user(&[acp::ContentBlock::from("next".to_owned())]);
        assert_eq!(
            conversation.apply(text("again")),
            [TranscriptChange::Appended { index: 2 }]
        );
    }
}

#[cfg(test)]
mod structured_tests {
    use super::{MessageContent, Transcript};
    use agent_client_protocol::v1::schema as acp;

    #[test]
    fn a_tool_call_keeps_its_status_and_structured_values() {
        let mut conversation = Transcript::new();
        let mut call = acp::ToolCall::new("read-1", "Read file");
        call.kind = acp::ToolKind::Read;
        call.raw_input = Some(serde_json::json!({"path": "src/main.rs"}));
        conversation.apply(acp::SessionUpdate::ToolCall(call));

        conversation.apply(acp::SessionUpdate::ToolCallUpdate(
            acp::ToolCallUpdate::new(
                "read-1",
                acp::ToolCallUpdateFields::new()
                    .status(acp::ToolCallStatus::Failed)
                    .raw_output(serde_json::json!({"error": "no such file"})),
            ),
        ));

        let messages = conversation.shared();
        let MessageContent::Tool(tool) = &messages[0].content[0] else {
            panic!("expected a tool call");
        };
        assert_eq!(tool.status, acp::ToolCallStatus::Failed);
        assert_eq!(tool.kind, acp::ToolKind::Read);
        assert_eq!(tool.raw_input.as_ref().unwrap()["path"], "src/main.rs");
        assert_eq!(tool.raw_output.as_ref().unwrap()["error"], "no such file");
    }

    #[test]
    fn content_the_screen_cannot_draw_is_kept_whole() {
        let mut conversation = Transcript::new();
        let image = acp::ContentBlock::Image(acp::ImageContent::new("iVBORw0KGgo=", "image/png"));
        conversation.apply(acp::SessionUpdate::AgentMessageChunk(
            acp::ContentChunk::new(image),
        ));
        let messages = conversation.shared();
        assert!(matches!(
            &messages[0].content[0],
            MessageContent::Content(_)
        ));
    }
}

#[cfg(test)]
mod message_id_tests {
    use super::{MessageContent, Role, Transcript};
    use agent_client_protocol::v1::schema as acp;

    fn chunk(text: &str, id: Option<&str>) -> acp::ContentChunk {
        let chunk = acp::ContentChunk::new(text.to_owned().into());
        match id {
            Some(id) => chunk.message_id(acp::MessageId::new(id)),
            None => chunk,
        }
    }

    #[test]
    fn acp_message_ids_keep_chunks_together_and_split_messages() {
        let mut transcript = Transcript::new();
        transcript.apply(acp::SessionUpdate::AgentMessageChunk(chunk(
            "one",
            Some("m1"),
        )));
        transcript.apply(acp::SessionUpdate::AgentMessageChunk(chunk(
            " two",
            Some("m1"),
        )));
        transcript.apply(acp::SessionUpdate::AgentMessageChunk(chunk(
            "three",
            Some("m2"),
        )));
        transcript.apply(acp::SessionUpdate::AgentMessageChunk(chunk("no id", None)));

        let messages = transcript.shared();
        assert_eq!(messages.len(), 3);
        assert_eq!(messages[0].acp_id.as_ref().unwrap().0.as_ref(), "m1");
        assert_eq!(messages[0].text(), "one two");
        assert_eq!(messages[1].acp_id.as_ref().unwrap().0.as_ref(), "m2");
        assert_eq!(messages[1].text(), "three");
        assert!(messages[2].acp_id.is_none());
        assert_eq!(messages[2].text(), "no id");
    }

    #[test]
    fn a_submission_adopts_the_agents_message_id() {
        let mut transcript = Transcript::new();
        transcript.push_user(&[acp::ContentBlock::from("hello".to_owned())]);
        transcript.apply(acp::SessionUpdate::UserMessageChunk(chunk(
            "hello",
            Some("u1"),
        )));

        let messages = transcript.shared();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].role, Role::User);
        assert_eq!(messages[0].acp_id.as_ref().unwrap().0.as_ref(), "u1");
        assert!(matches!(messages[0].content[0], MessageContent::Text(_)));
        assert_eq!(messages[0].text(), "hello");
    }

    #[test]
    fn an_echoed_local_user_message_does_not_duplicate_its_text() {
        let mut transcript = Transcript::new();
        transcript.push_user(&[acp::ContentBlock::from("hello".to_owned())]);
        transcript.apply(acp::SessionUpdate::UserMessageChunk(chunk(
            "hello",
            Some("u1"),
        )));
        let messages = transcript.shared();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].text(), "hello");
    }

    #[test]
    fn a_late_echo_adopts_the_local_message_after_a_reply_starts() {
        let mut transcript = Transcript::new();
        transcript.push_user(&[acp::ContentBlock::from("hello".to_owned())]);
        transcript.apply(acp::SessionUpdate::AgentMessageChunk(chunk(
            "hi there", None,
        )));
        transcript.apply(acp::SessionUpdate::UserMessageChunk(chunk(
            "hello",
            Some("u1"),
        )));

        let messages = transcript.shared();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].role, Role::User);
        assert_eq!(messages[0].text(), "hello");
        assert_eq!(messages[0].acp_id.as_ref().unwrap().0.as_ref(), "u1");
        assert_eq!(messages[1].role, Role::Assistant);
        assert_eq!(messages[1].text(), "hi there");
    }
}

#[cfg(test)]
mod first_block_tests {
    use super::{Transcript, TranscriptChange};
    use agent_client_protocol::v1::schema as acp;

    #[test]
    fn a_tool_call_that_opens_a_message_is_an_append() {
        let mut conversation = Transcript::new();
        conversation.push_user(&[acp::ContentBlock::from("please read this".to_owned())]);
        assert_eq!(
            conversation.apply(acp::SessionUpdate::ToolCall(acp::ToolCall::new(
                "read", "Read"
            ))),
            [TranscriptChange::Appended { index: 1 }]
        );
    }
}
