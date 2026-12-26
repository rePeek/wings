use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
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
    pub parents: Vec<BlockId>,
    pub question: String,
    pub answer: String,
}

impl Block {
    fn new(question: String, parents: Vec<BlockId>) -> Self {
        Self {
            id: BlockId::next(),
            parents,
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

    pub(crate) fn head(&self) -> Option<&Block> {
        self.blocks.last()
    }

    pub(crate) fn begin(&mut self, question: String) {
        debug_assert!(self.pending.is_none());
        let parents = self
            .head()
            .map(|block| vec![block.id.clone()])
            .unwrap_or_default();
        self.pending = Some(Block::new(question, parents));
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

    let indices: HashMap<&BlockId, usize> = blocks
        .iter()
        .enumerate()
        .map(|(index, block)| (&block.id, index))
        .collect();
    let mut indegree = vec![0usize; blocks.len()];
    let mut children = vec![Vec::<usize>::new(); blocks.len()];

    for (index, block) in blocks.iter().enumerate() {
        indegree[index] = block.parents.len();
        for parent in &block.parents {
            let Some(&parent_index) = indices.get(parent) else {
                return Err(ConversationError::new(format!(
                    "Block {} references missing parent {}",
                    block.id, parent
                )));
            };
            children[parent_index].push(index);
        }
    }

    let mut queue: VecDeque<usize> = indegree
        .iter()
        .enumerate()
        .filter_map(|(index, degree)| (*degree == 0).then_some(index))
        .collect();
    let mut visited = 0;
    while let Some(index) = queue.pop_front() {
        visited += 1;
        for &child in &children[index] {
            indegree[child] -= 1;
            if indegree[child] == 0 {
                queue.push_back(child);
            }
        }
    }
    if visited != blocks.len() {
        return Err(ConversationError::new("Conversation contains a cycle."));
    }
    Ok(())
}
