use crate::chat::ChatId;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fmt;

pub(crate) mod storage;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ConversationError(String);

impl ConversationError {
    pub(crate) fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl fmt::Display for ConversationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ConversationError {}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub(crate) struct BlockId(String);

impl BlockId {
    fn next() -> Self {
        Self(uuid::Uuid::now_v7().to_string())
    }
}

impl fmt::Display for BlockId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Block {
    pub id: BlockId,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub branches: Vec<ChatId>,
    pub question: String,
    pub answer: String,
}

impl Block {
    fn new(question: String) -> Self {
        Self {
            id: BlockId::next(),
            branches: Vec::new(),
            question,
            answer: String::new(),
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct Conversation {
    blocks: Vec<Block>,
    pending: Option<Block>,
}

impl Conversation {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn from_blocks(blocks: Vec<Block>) -> Self {
        Self {
            blocks,
            pending: None,
        }
    }

    pub(crate) fn blocks(&self) -> &[Block] {
        &self.blocks
    }

    pub(crate) fn pending(&self) -> Option<&Block> {
        self.pending.as_ref()
    }

    pub(crate) fn begin(&mut self, question: String) {
        debug_assert!(self.pending.is_none());
        self.pending = Some(Block::new(question));
    }

    pub(crate) fn append_answer(&mut self, text: &str) {
        if let Some(block) = self.pending.as_mut() {
            block.answer.push_str(text);
        }
    }

    pub(crate) fn commit(&mut self) {
        if let Some(block) = self.pending.take() {
            self.blocks.push(block);
        }
    }

    pub(crate) fn discard_pending(&mut self) {
        self.pending = None;
    }

    pub(crate) fn set_blocks(&mut self, blocks: Vec<Block>) {
        self.blocks = blocks;
    }
}

pub(crate) fn validate_blocks(blocks: &[Block]) -> Result<(), ConversationError> {
    let mut seen = HashSet::new();
    for block in blocks {
        if !seen.insert(&block.id) {
            return Err(ConversationError::new(format!(
                "Duplicate block id: {}",
                block.id
            )));
        }
    }
    Ok(())
}
