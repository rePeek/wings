use agent_client_protocol::schema::v1::ContentBlock;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Submission {
    pub input: Vec<ContentBlock>,
    pub attachments: Vec<ContentBlock>,
}

impl Submission {
    pub fn text(text: impl Into<String>) -> Self {
        let text: String = text.into();
        Self {
            input: vec![text.into()],
            ..Self::default()
        }
    }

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
