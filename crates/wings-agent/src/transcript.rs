use crate::content::Content;
use crate::submission::Submission;
use agent_client_protocol::schema::v1 as acp;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

static MESSAGE_IDS: AtomicU64 = AtomicU64::new(0);

fn next_message_id() -> MessageId {
    MessageId(MESSAGE_IDS.fetch_add(1, Ordering::Relaxed))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MessageId(u64);

impl MessageId {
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
    pub role: Role,
    pub content: Vec<MessageContent>,
    pub submission: Option<Arc<Submission>>,
}

impl Message {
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
    Tool(Box<ToolCall>),
    Content(Box<Content>),
    Stopped { replied: bool },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ToolKind {
    Read,
    Edit,
    Delete,
    Move,
    Search,
    Execute,
    Think,
    Fetch,
    SwitchMode,
    #[default]
    Other,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ToolCallStatus {
    #[default]
    Pending,
    InProgress,
    Completed,
    Failed,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ToolCall {
    pub tool_call_id: String,
    pub title: String,
    pub name: Option<String>,
    pub kind: ToolKind,
    pub status: ToolCallStatus,
    pub raw_input: Option<serde_json::Value>,
    pub raw_output: Option<serde_json::Value>,
}

fn tool_kind_from_acp(kind: acp::ToolKind) -> ToolKind {
    match kind {
        acp::ToolKind::Read => ToolKind::Read,
        acp::ToolKind::Edit => ToolKind::Edit,
        acp::ToolKind::Delete => ToolKind::Delete,
        acp::ToolKind::Move => ToolKind::Move,
        acp::ToolKind::Search => ToolKind::Search,
        acp::ToolKind::Execute => ToolKind::Execute,
        acp::ToolKind::Think => ToolKind::Think,
        acp::ToolKind::Fetch => ToolKind::Fetch,
        acp::ToolKind::SwitchMode => ToolKind::SwitchMode,
        _ => ToolKind::Other,
    }
}

fn tool_status_from_acp(status: acp::ToolCallStatus) -> ToolCallStatus {
    match status {
        acp::ToolCallStatus::Pending => ToolCallStatus::Pending,
        acp::ToolCallStatus::InProgress => ToolCallStatus::InProgress,
        acp::ToolCallStatus::Completed => ToolCallStatus::Completed,
        acp::ToolCallStatus::Failed => ToolCallStatus::Failed,
        _ => ToolCallStatus::Pending,
    }
}

fn tool_call_from_acp(call: acp::ToolCall) -> ToolCall {
    ToolCall {
        tool_call_id: call.tool_call_id.0.to_string(),
        title: call.title,
        name: call.name,
        kind: tool_kind_from_acp(call.kind),
        status: tool_status_from_acp(call.status),
        raw_input: call.raw_input,
        raw_output: call.raw_output,
    }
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
    messages: Arc<Vec<Message>>,
}

impl Transcript {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn shared(&self) -> Arc<Vec<Message>> {
        self.messages.clone()
    }

    pub(crate) fn push_submission(
        &mut self,
        submission: Submission,
        content: &[acp::ContentBlock],
    ) -> TranscriptChange {
        let mut blocks: Vec<_> = content.iter().cloned().filter_map(display).collect();
        if blocks.is_empty() {
            blocks.push(MessageContent::Text(String::new()));
        }
        let messages = Arc::make_mut(&mut self.messages);
        messages.push(Message {
            id: next_message_id(),
            role: Role::User,
            content: blocks,
            submission: Some(Arc::new(submission)),
        });
        TranscriptChange::Appended {
            index: messages.len() - 1,
        }
    }

    pub(crate) fn push_stopped(&mut self, replied: bool) -> TranscriptChange {
        self.push_message(Role::Assistant, MessageContent::Stopped { replied })
    }

    pub(crate) fn apply(&mut self, update: acp::SessionUpdate) -> Vec<TranscriptChange> {
        match update {
            acp::SessionUpdate::AgentMessageChunk(chunk) => {
                self.append(Role::Assistant, Block::Text, chunk.content)
            }
            acp::SessionUpdate::AgentThoughtChunk(chunk) => {
                self.append(Role::Assistant, Block::Thinking, chunk.content)
            }
            acp::SessionUpdate::UserMessageChunk(chunk) => {
                self.append(Role::User, Block::Text, chunk.content)
            }
            acp::SessionUpdate::ToolCall(call) => {
                let (index, opened) = self.blocks(Role::Assistant);
                self.last_blocks()
                    .push(MessageContent::Tool(Box::new(tool_call_from_acp(call))));
                vec![if opened {
                    TranscriptChange::Appended { index }
                } else {
                    TranscriptChange::Updated { index }
                }]
            }
            acp::SessionUpdate::ToolCallUpdate(call) => {
                let call_id = call.tool_call_id.0.to_string();
                let messages = Arc::make_mut(&mut self.messages);
                for (index, message) in messages.iter_mut().enumerate() {
                    let Some(MessageContent::Tool(tool)) =
                        message.content.iter_mut().find(|content| {
                            matches!(content, MessageContent::Tool(tool) if tool.tool_call_id == call_id)
                        })
                    else {
                        continue;
                    };
                    if let Some(title) = call.fields.title.clone() {
                        tool.title = title;
                    }
                    if let Some(input) = call.fields.raw_input.clone() {
                        tool.raw_input = Some(input);
                    }
                    if let Some(output) = call.fields.raw_output.clone() {
                        tool.raw_output = Some(output);
                    }
                    if let Some(status) = call.fields.status {
                        tool.status = tool_status_from_acp(status);
                    }
                    if let Some(kind) = call.fields.kind {
                        tool.kind = tool_kind_from_acp(kind);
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
        messages.push(Message {
            id: next_message_id(),
            role,
            content: vec![content],
            submission: None,
        });
        TranscriptChange::Appended {
            index: messages.len() - 1,
        }
    }

    fn blocks(&mut self, role: Role) -> (usize, bool) {
        let messages = Arc::make_mut(&mut self.messages);
        let opened = messages.last().map(|message| message.role) != Some(role);
        if opened {
            messages.push(Message {
                id: next_message_id(),
                role,
                content: Vec::new(),
                submission: None,
            });
        }
        (messages.len() - 1, opened)
    }

    fn last_blocks(&mut self) -> &mut Vec<MessageContent> {
        &mut Arc::make_mut(&mut self.messages)
            .last_mut()
            .expect("a message was just ensured")
            .content
    }

    fn append(
        &mut self,
        role: Role,
        block: Block,
        content: acp::ContentBlock,
    ) -> Vec<TranscriptChange> {
        let text = match content {
            acp::ContentBlock::Text(text) => text.text,
            other => return self.attach(role, other),
        };
        let (index, opened) = self.blocks(role);
        let blocks = self.last_blocks();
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

    fn attach(&mut self, role: Role, content: acp::ContentBlock) -> Vec<TranscriptChange> {
        let Some(content) = display(content) else {
            return Vec::new();
        };
        let (index, opened) = self.blocks(role);
        self.last_blocks().push(content);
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
        acp::ContentBlock::Image(_)
        | acp::ContentBlock::Audio(_)
        | acp::ContentBlock::Resource(_)
        | acp::ContentBlock::ResourceLink(_) => {
            Content::from_acp(content).map(|content| MessageContent::Content(Box::new(content)))
        }
        _ => None,
    }
}

impl std::fmt::Debug for Transcript {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Transcript")
            .field("messages", &self.messages.len())
            .finish()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct TranscriptSnapshot {
    revision: u64,
    messages: Arc<Vec<Message>>,
}

impl TranscriptSnapshot {
    pub(crate) fn new(revision: u64, messages: Arc<Vec<Message>>) -> Self {
        Self { revision, messages }
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn messages(&self) -> Arc<Vec<Message>> {
        self.messages.clone()
    }

    pub fn message(&self, index: usize) -> Option<&Message> {
        self.messages.get(index)
    }

    pub fn len(&self) -> usize {
        self.messages.len()
    }

    pub fn is_empty(&self) -> bool {
        self.messages.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::{MessageContent, Role, Transcript};
    use agent_client_protocol::schema::v1 as acp;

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
        let submission = crate::Submission::text("second");
        let content = submission.assemble();
        conversation.push_submission(submission, &content);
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
        let submission = crate::Submission::text("one");
        let content = submission.assemble();
        first.push_submission(submission, &content);
        let mut second = Transcript::new();
        let submission = crate::Submission::text("two");
        let content = submission.assemble();
        second.push_submission(submission, &content);
        assert_ne!(first.shared()[0].id, second.shared()[0].id);
    }
}

#[cfg(test)]
mod tool_identity_tests {
    use super::*;
    use agent_client_protocol::schema::v1 as acp;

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
        assert_eq!(tool.status, ToolCallStatus::Failed);
        assert_eq!(tool.title, "Read failed");
        let MessageContent::Tool(first) = &first.shared()[0].content[0] else {
            panic!("expected a tool call");
        };
        assert_ne!(first.status, ToolCallStatus::Failed);
    }
}

#[cfg(test)]
mod change_tests {
    use super::{Transcript, TranscriptChange};
    use agent_client_protocol::schema::v1 as acp;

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

        let submission = crate::Submission::text("next");
        let content = submission.assemble();
        conversation.push_submission(submission, &content);
        assert_eq!(
            conversation.apply(text("again")),
            [TranscriptChange::Appended { index: 2 }]
        );
    }
}

#[cfg(test)]
mod structured_tests {
    use super::{MessageContent, Transcript};
    use agent_client_protocol::schema::v1 as acp;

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
        assert_eq!(tool.status, super::ToolCallStatus::Failed);
        assert_eq!(tool.kind, super::ToolKind::Read);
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
mod first_block_tests {
    use super::{Transcript, TranscriptChange};
    use agent_client_protocol::schema::v1 as acp;

    #[test]
    fn a_tool_call_that_opens_a_message_is_an_append() {
        let mut conversation = Transcript::new();
        let submission = crate::Submission::text("please read this");
        let content = submission.assemble();
        conversation.push_submission(submission, &content);
        assert_eq!(
            conversation.apply(acp::SessionUpdate::ToolCall(acp::ToolCall::new(
                "read", "Read"
            ))),
            [TranscriptChange::Appended { index: 1 }]
        );
    }
}
