//! What an application asks an agent to do, as one complete submission.

use agent_client_protocol::schema::v1::ContentBlock;

/// User input and supporting material for one turn, both in ACP's native format.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Submission {
    /// Content the user actively submitted.
    pub input: Vec<ContentBlock>,
    /// Material attached to this turn, such as text, images or resources.
    pub attachments: Vec<ContentBlock>,
}

impl Submission {
    /// A plain chat turn with no attachments.
    pub fn text(text: impl Into<String>) -> Self {
        let text: String = text.into();
        Self {
            input: vec![text.into()],
            ..Self::default()
        }
    }

    /// Text the user entered, without any attached material.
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

    /// The ACP prompt carries input first, followed by attachments.
    pub(crate) fn assemble(&self) -> Vec<ContentBlock> {
        self.input
            .iter()
            .chain(self.attachments.iter())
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
        assert!(submission.attachments.is_empty());
        assert_eq!(submission.input_text(), "keep me");
        assert_eq!(submission.assemble(), submission.input);
    }
}
