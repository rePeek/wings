use agent_client_protocol::v1::schema as acp;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

static MESSAGE_IDS: AtomicU64 = AtomicU64::new(0);

fn next_message_id() -> MessageId {
    MessageId(MESSAGE_IDS.fetch_add(1, Ordering::Relaxed))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MessageId(u64);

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
    pub attachment_start: Option<usize>,
    pub local: bool,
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
