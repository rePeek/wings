//! Wings' display model of a conversation.
//!
//! The agent owns session history and persistence. This holds what the window
//! renders: messages from one role, each made of content blocks, so a streamed
//! answer grows one block instead of one row per chunk.
//!
//! Messages are the unit of identity; blocks are the unit of folding.
//!
//! `Conversation` holds `Arc<Vec<Message>>` so handing the transcript to a screen is
//! free. That is not a promise that mutation is free: `Arc::make_mut` copies the
//! whole vector (and every message in it) whenever another strong reference is
//! alive. The screen only holds a snapshot for the duration of a reload, so the
//! count is one on the streaming path. A long-lived holder — a viewer keeping a
//! snapshot between frames — would turn every streamed chunk into a full copy,
//! and that is the point where this needs an incremental API instead.

use agent_client_protocol::schema::v1::{ContentBlock, SessionUpdate};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Ids stay unique across conversations so switching sessions cannot resurrect
/// a view that belonged to the previous transcript.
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
}

impl Message {
    /// Everything this message says as prose; reasoning and tool calls are not
    /// part of it.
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
    Tool(ToolCard),
    /// Non-text content stays identifiable instead of a debug dump.
    Image {
        mime_type: String,
    },
    Audio {
        mime_type: String,
    },
    Resource {
        uri: String,
        title: Option<String>,
    },
    /// The turn stopped early; `replied` says whether anything was answered.
    Stopped {
        replied: bool,
    },
}

/// What changed in a transcript, so the screen can touch one message instead of
/// walking all of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConversationChange {
    Appended {
        index: usize,
    },
    Updated {
        index: usize,
    },
    /// The whole transcript was replaced.
    Reset,
}

/// Which prose block a streamed chunk extends.
#[derive(Clone, Copy)]
enum Block {
    Text,
    Thinking,
}

/// What a tool call is doing, kept as the agent reported it instead of a bool.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolCard {
    pub tool_call_id: agent_client_protocol::schema::v1::ToolCallId,
    pub name: String,
    pub kind: Option<agent_client_protocol::schema::v1::ToolKind>,
    pub status: agent_client_protocol::schema::v1::ToolCallStatus,
    /// Arguments and result stay structured; the screen decides how to show them.
    pub input: Option<serde_json::Value>,
    pub output: Option<serde_json::Value>,
}

impl ToolCard {
    pub fn failed(&self) -> bool {
        self.status == agent_client_protocol::schema::v1::ToolCallStatus::Failed
    }
}

#[derive(Clone, Default)]
pub struct Conversation {
    messages: Arc<Vec<Message>>,
}

impl Conversation {
    pub fn new() -> Self {
        Self::default()
    }

    /// The transcript as it currently stands. Cheap: the screen and the session
    /// share one buffer until something changes.
    pub fn shared(&self) -> Arc<Vec<Message>> {
        self.messages.clone()
    }

    /// Records what the business sent, with the blocks it sent them as.
    pub fn push_user_prompt(&mut self, content: &[ContentBlock]) -> ConversationChange {
        let mut blocks: Vec<_> = content.iter().cloned().filter_map(display).collect();
        if blocks.is_empty() {
            // A prompt the screen cannot draw still gets a row, so the turn
            // has a message the answer can follow.
            blocks.push(MessageContent::Text(String::new()));
        }
        let messages = Arc::make_mut(&mut self.messages);
        messages.push(Message {
            id: next_message_id(),
            role: Role::User,
            content: blocks,
        });
        ConversationChange::Appended {
            index: messages.len() - 1,
        }
    }

    pub fn push_stopped(&mut self, replied: bool) -> ConversationChange {
        self.push_message(Role::Assistant, MessageContent::Stopped { replied })
    }

    /// Applies one agent update and reports what it touched.
    pub fn apply(&mut self, update: SessionUpdate) -> Vec<ConversationChange> {
        match update {
            SessionUpdate::AgentMessageChunk(chunk) => {
                self.append(Role::Assistant, Block::Text, chunk.content)
            }
            SessionUpdate::AgentThoughtChunk(chunk) => {
                self.append(Role::Assistant, Block::Thinking, chunk.content)
            }
            SessionUpdate::UserMessageChunk(chunk) => {
                self.append(Role::User, Block::Text, chunk.content)
            }
            SessionUpdate::ToolCall(call) => {
                let (index, opened) = self.blocks(Role::Assistant);
                self.last_blocks().push(MessageContent::Tool(ToolCard {
                    tool_call_id: call.tool_call_id,
                    name: call.title,
                    kind: Some(call.kind),
                    status: call.status,
                    input: call.raw_input,
                    output: call.raw_output,
                }));
                vec![if opened {
                    ConversationChange::Appended { index }
                } else {
                    ConversationChange::Updated { index }
                }]
            }
            SessionUpdate::ToolCallUpdate(call) => {
                let messages = Arc::make_mut(&mut self.messages);
                for (index, message) in messages.iter_mut().enumerate() {
                    let Some(MessageContent::Tool(tool)) =
                        message.content.iter_mut().find(|content| {
                            matches!(content, MessageContent::Tool(tool) if tool.tool_call_id == call.tool_call_id)
                        })
                    else {
                        continue;
                    };
                    if let Some(title) = call.fields.title.clone() {
                        tool.name = title;
                    }
                    if let Some(input) = call.fields.raw_input.clone() {
                        tool.input = Some(input);
                    }
                    if let Some(output) = call.fields.raw_output.clone() {
                        tool.output = Some(output);
                    }
                    if let Some(status) = call.fields.status {
                        tool.status = status;
                    }
                    if let Some(kind) = call.fields.kind {
                        tool.kind = Some(kind);
                    }
                    return vec![ConversationChange::Updated { index }];
                }
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    fn push_message(&mut self, role: Role, content: MessageContent) -> ConversationChange {
        let messages = Arc::make_mut(&mut self.messages);
        messages.push(Message {
            id: next_message_id(),
            role,
            content: vec![content],
        });
        ConversationChange::Appended {
            index: messages.len() - 1,
        }
    }

    /// The blocks of the message being streamed, opening a message if the last
    /// one belongs to the other role. Returns the message index and whether it
    /// is new, which is exactly what the screen needs to know.
    fn blocks(&mut self, role: Role) -> (usize, bool) {
        let messages = Arc::make_mut(&mut self.messages);
        let opened = messages.last().map(|message| message.role) != Some(role);
        if opened {
            messages.push(Message {
                id: next_message_id(),
                role,
                content: Vec::new(),
            });
        }
        (messages.len() - 1, opened)
    }

    /// The blocks of the last message, without opening one.
    fn last_blocks(&mut self) -> &mut Vec<MessageContent> {
        &mut Arc::make_mut(&mut self.messages)
            .last_mut()
            .expect("a message was just ensured")
            .content
    }

    /// Appends prose to the block being streamed, so a streamed answer grows one
    /// block instead of creating one per chunk.
    fn append(
        &mut self,
        role: Role,
        block: Block,
        content: ContentBlock,
    ) -> Vec<ConversationChange> {
        let text = match content {
            ContentBlock::Text(text) => text.text,
            other => return self.attach(role, block, other),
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
            ConversationChange::Appended { index }
        } else {
            ConversationChange::Updated { index }
        }]
    }

    /// Attaches a non-text block as itself, so the screen can say what it is.
    fn attach(
        &mut self,
        role: Role,
        block: Block,
        content: ContentBlock,
    ) -> Vec<ConversationChange> {
        let Some(content) = display(content) else {
            return Vec::new();
        };
        let _ = block;
        let (index, opened) = self.blocks(role);
        self.last_blocks().push(content);
        vec![if opened {
            ConversationChange::Appended { index }
        } else {
            ConversationChange::Updated { index }
        }]
    }

    /// The message at `index`, for a screen that only updates what changed.
    pub fn message(&self, index: usize) -> Option<&Message> {
        self.messages.get(index)
    }
}

/// One content block as the transcript shows it. Content Wings cannot draw
/// keeps its kind instead of being dropped silently into a debug dump.
fn display(content: ContentBlock) -> Option<MessageContent> {
    match content {
        ContentBlock::Text(text) => Some(MessageContent::Text(text.text)),
        ContentBlock::Image(image) => Some(MessageContent::Image {
            mime_type: image.mime_type,
        }),
        ContentBlock::Audio(audio) => Some(MessageContent::Audio {
            mime_type: audio.mime_type,
        }),
        ContentBlock::ResourceLink(link) => Some(MessageContent::Resource {
            uri: link.uri,
            title: Some(link.name).filter(|name| !name.is_empty()),
        }),
        // Embedded contents carry their payload, not a URI; name the kind.
        ContentBlock::Resource(_) => Some(MessageContent::Resource {
            uri: "embedded resource".to_owned(),
            title: None,
        }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{Conversation, MessageContent, Role};
    use agent_client_protocol::schema::v1::{ContentChunk, SessionUpdate};

    fn chunk(text: &str) -> SessionUpdate {
        SessionUpdate::AgentMessageChunk(ContentChunk::new(text.to_owned().into()))
    }

    #[test]
    fn streaming_chunks_grow_one_block_not_one_message() {
        let mut conversation = Conversation::new();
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

        conversation.apply(SessionUpdate::AgentThoughtChunk(ContentChunk::new(
            "thinking".into(),
        )));
        let messages = conversation.shared();
        assert_eq!(messages.len(), 1, "reasoning belongs to the same answer");
        assert_eq!(
            messages[0].content.last(),
            Some(&MessageContent::Thinking("thinking".into()))
        );
    }

    #[test]
    fn a_user_turn_opens_its_own_message() {
        let mut conversation = Conversation::new();
        conversation.apply(SessionUpdate::UserMessageChunk(ContentChunk::new(
            "hi".into(),
        )));
        conversation.apply(chunk("hello"));
        conversation.push_user_prompt(&["second".into()]);
        let messages = conversation.shared();
        assert_eq!(messages.len(), 3);
        assert_eq!(
            messages.iter().map(|m| m.role).collect::<Vec<_>>(),
            [Role::User, Role::Assistant, Role::User]
        );
    }

    #[test]
    fn messages_of_different_conversations_are_never_reused() {
        let mut first = Conversation::new();
        first.push_user_prompt(&["one".into()]);
        let mut second = Conversation::new();
        second.push_user_prompt(&["two".into()]);
        assert_ne!(first.shared()[0].id, second.shared()[0].id);
    }
}

#[cfg(test)]
mod tool_identity_tests {
    use super::*;
    use agent_client_protocol::schema::v1::{
        ToolCall, ToolCallStatus, ToolCallUpdate, ToolCallUpdateFields,
    };

    #[test]
    fn tool_updates_find_the_card_by_protocol_id() {
        let call = || SessionUpdate::ToolCall(ToolCall::new("shared", "Read"));
        let mut first = Conversation::new();
        let mut second = Conversation::new();
        first.apply(call());
        second.apply(call());
        assert_ne!(first.shared()[0].id, second.shared()[0].id);

        second.apply(SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
            "shared",
            ToolCallUpdateFields::new()
                .status(ToolCallStatus::Failed)
                .title("Read failed"),
        )));
        let second = second.shared();
        assert!(matches!(
            &second[0].content[0],
            MessageContent::Tool(tool) if tool.failed() && tool.name == "Read failed"
        ));
        assert!(matches!(
            &first.shared()[0].content[0],
            MessageContent::Tool(tool) if !tool.failed()
        ));
    }
}

#[cfg(test)]
mod change_tests {
    use super::{Conversation, ConversationChange};
    use agent_client_protocol::schema::v1::{ContentChunk, SessionUpdate};

    fn text(text: &str) -> SessionUpdate {
        SessionUpdate::AgentMessageChunk(ContentChunk::new(text.to_owned().into()))
    }

    #[test]
    fn a_streamed_answer_reports_one_message_until_the_role_changes() {
        let mut conversation = Conversation::new();
        assert_eq!(
            conversation.apply(text("one")),
            [ConversationChange::Appended { index: 0 }]
        );
        assert_eq!(
            conversation.apply(text(" two")),
            [ConversationChange::Updated { index: 0 }]
        );
        assert_eq!(conversation.shared()[0].text(), "one two");

        conversation.push_user_prompt(&["next".into()]);
        assert_eq!(
            conversation.apply(text("again")),
            [ConversationChange::Appended { index: 2 }]
        );
    }
}

#[cfg(test)]
mod structured_tests {
    use super::{Conversation, MessageContent, ToolCard};
    use agent_client_protocol::schema::v1::{
        ContentBlock, ImageContent, SessionUpdate, ToolCall, ToolCallStatus, ToolCallUpdate,
        ToolCallUpdateFields, ToolKind,
    };

    #[test]
    fn a_tool_call_keeps_its_status_and_structured_values() {
        let mut conversation = Conversation::new();
        let mut call = ToolCall::new("read-1", "Read file");
        call.kind = ToolKind::Read;
        call.raw_input = Some(serde_json::json!({"path": "src/main.rs"}));
        conversation.apply(SessionUpdate::ToolCall(call));

        conversation.apply(SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
            "read-1",
            ToolCallUpdateFields::new()
                .status(ToolCallStatus::Failed)
                .raw_output(serde_json::json!({"error": "no such file"})),
        )));

        let messages = conversation.shared();
        let MessageContent::Tool(tool) = &messages[0].content[0] else {
            panic!("expected a tool card");
        };
        assert_eq!(tool.status, ToolCallStatus::Failed);
        assert_eq!(tool.kind, Some(ToolKind::Read));
        assert_eq!(tool.input.as_ref().unwrap()["path"], "src/main.rs");
        assert_eq!(tool.output.as_ref().unwrap()["error"], "no such file");
        let _ = tool as &ToolCard;
    }

    #[test]
    fn an_image_block_stays_identifiable() {
        let mut conversation = Conversation::new();
        conversation.apply(SessionUpdate::AgentMessageChunk(
            agent_client_protocol::schema::v1::ContentChunk::new(ContentBlock::Image(
                ImageContent::new("iVBORw0KGgo=", "image/png"),
            )),
        ));
        let messages = conversation.shared();
        assert!(matches!(
            &messages[0].content[0],
            MessageContent::Image { mime_type } if mime_type == "image/png"
        ));
    }
}

#[cfg(test)]
mod first_block_tests {
    use super::{Conversation, ConversationChange};
    use agent_client_protocol::schema::v1::{SessionUpdate, ToolCall};

    #[test]
    fn a_tool_call_that_opens_a_message_is_an_append() {
        let mut conversation = Conversation::new();
        conversation.push_user_prompt(&["please read this".into()]);
        assert_eq!(
            conversation.apply(SessionUpdate::ToolCall(ToolCall::new("read", "Read"))),
            [ConversationChange::Appended { index: 1 }]
        );
    }
}

impl std::fmt::Debug for Conversation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Conversation")
            .field("messages", &self.messages.len())
            .finish()
    }
}
