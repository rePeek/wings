use super::{Block, ConversationError, validate_blocks};
use crate::chat::ChatId;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

pub(crate) fn path(workspace: &Path, chat: ChatId) -> PathBuf {
    workspace
        .join("conversations")
        .join(format!("{chat}.jsonl"))
}

pub(crate) struct Loaded {
    pub blocks: Vec<Block>,
    pub warning: Option<String>,
}

pub(crate) fn load(path: &Path) -> Result<Loaded, ConversationError> {
    let contents = match fs::read(path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Loaded {
                blocks: Vec::new(),
                warning: None,
            });
        }
        Err(error) => {
            return Err(ConversationError::new(format!(
                "Could not read conversation {}: {error}",
                path.display()
            )));
        }
    };

    let lines: Vec<&[u8]> = contents.split(|byte| *byte == b'\n').collect();
    let mut blocks = Vec::new();
    let mut warning = None;
    for (index, line) in lines.iter().enumerate() {
        if line.iter().all(|byte| byte.is_ascii_whitespace()) {
            continue;
        }
        match serde_json::from_slice::<Block>(line) {
            Ok(block) => blocks.push(block),
            Err(error) => {
                let is_last = lines[index + 1..]
                    .iter()
                    .all(|line| line.iter().all(|byte| byte.is_ascii_whitespace()));
                if is_last {
                    warning = Some(format!(
                        "Ignored a damaged last conversation record: {error}"
                    ));
                    break;
                }
                return Err(ConversationError::new(format!(
                    "Invalid conversation record at line {}: {error}",
                    index + 1
                )));
            }
        }
    }
    validate_blocks(&blocks)?;
    Ok(Loaded { blocks, warning })
}

pub(crate) fn append(path: &Path, block: &Block) -> Result<(), ConversationError> {
    let existing = load(path)?;
    if existing.blocks.iter().any(|item| item.id == block.id) {
        return Ok(());
    }

    let mut blocks = existing.blocks;
    blocks.push(block.clone());
    validate_blocks(&blocks)?;

    if existing.warning.is_some() {
        return write_all(path, &blocks);
    }

    let needs_newline = fs::read(path)
        .map(|bytes| !bytes.is_empty() && bytes.last() != Some(&b'\n'))
        .unwrap_or(false);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| {
            ConversationError::new(format!(
                "Could not create conversation directory {}: {error}",
                parent.display()
            ))
        })?;
    }
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|error| {
            ConversationError::new(format!(
                "Could not open conversation {}: {error}",
                path.display()
            ))
        })?;
    let mut record = Vec::new();
    if needs_newline {
        record.push(b'\n');
    }
    record.extend(serde_json::to_vec(block).map_err(|error| {
        ConversationError::new(format!("Could not encode conversation block: {error}"))
    })?);
    record.push(b'\n');
    file.write_all(&record)
        .and_then(|_| file.sync_data())
        .map_err(|error| {
            ConversationError::new(format!(
                "Could not save conversation {}: {error}",
                path.display()
            ))
        })
}

pub(crate) fn replace(
    path: &Path,
    expected: &[Block],
    blocks: &[Block],
) -> Result<(), ConversationError> {
    validate_blocks(blocks)?;
    let existing = load(path)?;
    if existing.warning.is_some() || existing.blocks != expected {
        return Err(ConversationError::new(format!(
            "Conversation {} changed on disk",
            path.display()
        )));
    }
    write_all(path, blocks)
}

pub(crate) fn fork(
    parent_path: &Path,
    branch_path: &Path,
    expected: &[Block],
    blocks: &[Block],
) -> Result<(), ConversationError> {
    replace(branch_path, &[], &[])?;
    if let Err(error) = replace(parent_path, expected, blocks) {
        let _ = fs::remove_file(branch_path);
        return Err(error);
    }
    Ok(())
}

fn write_all(path: &Path, blocks: &[Block]) -> Result<(), ConversationError> {
    let mut contents = Vec::new();
    for block in blocks {
        contents.extend(serde_json::to_vec(block).map_err(|error| {
            ConversationError::new(format!("Could not encode conversation block: {error}"))
        })?);
        contents.push(b'\n');
    }
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("conversation");
    let temp_path = path.with_file_name(format!(".{file_name}.tmp.{}", std::process::id()));
    let write_result = (|| -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut file = File::create(&temp_path)?;
        file.write_all(&contents)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp_path, path)
    })();
    if let Err(error) = write_result {
        let _ = fs::remove_file(&temp_path);
        return Err(ConversationError::new(format!(
            "Could not save conversation {}: {error}",
            path.display()
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path() -> PathBuf {
        std::env::temp_dir()
            .join(format!("wings-storage-test-{}", uuid::Uuid::now_v7()))
            .join("chat.jsonl")
    }

    #[test]
    fn replace_persists_edits_and_rejects_stale_expected() {
        let path = temp_path();
        let original = vec![Block {
            id: super::super::BlockId::next(),
            branches: Vec::new(),
            question: "question".into(),
            answer: "answer".into(),
        }];
        replace(&path, &[], &original).unwrap();

        let mut edited = original.clone();
        edited[0].question = "edited".into();
        edited[0].answer = "updated".into();
        edited[0].branches.push(ChatId::new());
        replace(&path, &original, &edited).unwrap();

        let loaded = load(&path).unwrap();
        assert_eq!(loaded.blocks, edited);

        let stale = replace(&path, &original, &original);
        assert!(stale.is_err());
        assert_eq!(load(&path).unwrap().blocks, edited);

        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn replace_preserves_multiline_content_and_delete() {
        let path = temp_path();
        let first = Block {
            id: super::super::BlockId::next(),
            branches: Vec::new(),
            question: "line 1\n\tline 2\n\nline 4".into(),
            answer: "answer line 1\n\tanswer line 2".into(),
        };
        let second = Block {
            id: super::super::BlockId::next(),
            branches: Vec::new(),
            question: "second".into(),
            answer: "answer".into(),
        };
        let original = vec![first.clone(), second.clone()];
        replace(&path, &[], &original).unwrap();

        let mut edited = original.clone();
        edited[0].question = "edited line 1\n\tedited line 2".into();
        edited[0].answer = "edited answer 1\nedited answer 2".into();
        replace(&path, &original, &edited).unwrap();
        assert_eq!(load(&path).unwrap().blocks, edited);

        let after_delete = vec![edited[1].clone()];
        replace(&path, &edited, &after_delete).unwrap();
        assert_eq!(load(&path).unwrap().blocks, after_delete);

        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn fork_rolls_back_branch_file_when_parent_conflicts() {
        let parent = temp_path();
        let branch = parent.with_file_name("branch.jsonl");
        let original = vec![Block {
            id: super::super::BlockId::next(),
            branches: Vec::new(),
            question: "question".into(),
            answer: "answer".into(),
        }];
        replace(&parent, &[], &original).unwrap();

        let mut external = original.clone();
        external[0].answer = "external edit".into();
        replace(&parent, &original, &external).unwrap();

        let mut forked = original.clone();
        forked[0].branches.push(ChatId::new());
        let result = fork(&parent, &branch, &original, &forked);
        assert!(result.is_err());
        assert!(!branch.exists());
        assert_eq!(load(&parent).unwrap().blocks, external);

        let branch_id = forked[0].branches[0];
        fork(&parent, &branch, &external, &forked).unwrap();
        assert!(branch.exists());
        assert_eq!(load(&branch).unwrap().blocks, Vec::<Block>::new());
        assert_eq!(load(&parent).unwrap().blocks, forked);
        assert_eq!(forked[0].branches, vec![branch_id]);

        let _ = fs::remove_dir_all(parent.parent().unwrap());
    }
}
