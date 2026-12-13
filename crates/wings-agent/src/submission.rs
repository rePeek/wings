//! What an application asks an agent to do, as one complete submission.
//!
//! A submission is content, not a string, and it keeps the three kinds of
//! content apart so the agent can assemble them in the right order and a screen
//! can tell what a person typed from what an application injected:
//!
//! - `input` is what the person said;
//! - `instructions` is what an application or a skill adds on the person's behalf;
//! - `context` is the extra material — code, documents, images — a question is
//!   about.
//!
//! The blocks are the ones ACP already defines, so the crate does not invent a
//! second multimodal format. `assemble` is private to the crate: only it needs to
//! flatten a submission into the `ContentBlock`s an ACP prompt carries.

use agent_client_protocol::schema::v1::ContentBlock;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Submission {
    pub input: Vec<ContentBlock>,
    pub instructions: Vec<ContentBlock>,
    pub context: Vec<ContentBlock>,
}

impl Submission {
    /// A plain chat turn: the text is the input, nothing is injected.
    pub fn text(text: impl Into<String>) -> Self {
        let text: String = text.into();
        Self {
            input: vec![text.into()],
            ..Self::default()
        }
    }

    /// The prose the person typed, so a failed submission can put it back in the
    /// composer without also putting back a skill's injected instruction.
    pub fn input_text(&self) -> String {
        self.input
            .iter()
            .filter_map(|block| match block {
                ContentBlock::Text(text) => Some(text.text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The protocol order: what the agent must do and read first, then the
    /// person's question last.
    pub(crate) fn assemble(&self) -> Vec<ContentBlock> {
        self.instructions
            .iter()
            .chain(self.context.iter())
            .chain(self.input.iter())
            .cloned()
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::Submission;

    #[test]
    fn a_text_submission_is_all_input() {
        let submission = Submission::text("keep me");
        assert_eq!(submission.input.len(), 1);
        assert_eq!(submission.instructions, Vec::new());
        assert_eq!(submission.context, Vec::new());
        assert_eq!(submission.input_text(), "keep me");
    }

    #[test]
    fn assembly_puts_instructions_and_context_before_the_input() {
        let submission = Submission {
            input: vec!["the question".into()],
            instructions: vec!["the instruction".into()],
            context: vec!["the file".into()],
        };
        let assembled = submission.assemble();
        let prose = |block: &agent_client_protocol::schema::v1::ContentBlock| match block {
            agent_client_protocol::schema::v1::ContentBlock::Text(text) => text.text.clone(),
            _ => String::new(),
        };
        assert_eq!(
            assembled.iter().map(prose).collect::<Vec<_>>(),
            ["the instruction", "the file", "the question"]
        );
    }
}
