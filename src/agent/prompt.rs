//! What an application asks an agent to do.
//!
//! A prompt is content, not a string: a viewer sends an excerpt with a question,
//! a chat sends what was typed. The blocks are the ones ACP already defines, so
//! Wings does not invent a second multimodal format. The agent executes a prompt
//! without knowing which business produced it.

use agent_client_protocol::schema::v1::ContentBlock;

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Prompt {
    content: Vec<ContentBlock>,
}

impl Prompt {
    pub(crate) fn text(text: impl Into<String>) -> Self {
        let text: String = text.into();
        Self::new(vec![text.into()])
    }

    pub(crate) fn new(content: Vec<ContentBlock>) -> Self {
        Self { content }
    }

    pub(crate) fn content(&self) -> &[ContentBlock] {
        &self.content
    }

    /// The prose part of the prompt, which is what a composer can hand back.
    pub(crate) fn text_content(&self) -> String {
        let mut text = String::new();
        for block in &self.content {
            if let ContentBlock::Text(chunk) = block {
                text.push_str(&chunk.text);
            }
        }
        text
    }
}

#[cfg(test)]
mod tests {
    use super::Prompt;

    #[test]
    fn a_text_prompt_keeps_its_prose_for_the_composer() {
        let prompt = Prompt::text("keep me");
        assert_eq!(prompt.content().len(), 1);
        assert_eq!(prompt.text_content(), "keep me");
    }
}
