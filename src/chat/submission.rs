use agent_client_protocol::v1::schema as acp;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Submission {
    pub input: Vec<acp::ContentBlock>,
    pub attachments: Vec<acp::ContentBlock>,
}

impl From<&str> for Submission {
    fn from(text: &str) -> Self {
        Self::text(text)
    }
}

impl From<String> for Submission {
    fn from(text: String) -> Self {
        Self::text(text)
    }
}

impl Submission {
    pub fn text(text: impl Into<String>) -> Self {
        let text: String = text.into();
        Self {
            input: vec![acp::ContentBlock::Text(acp::TextContent::new(text))],
            ..Self::default()
        }
    }

    #[cfg(test)]
    pub fn with_attachment(mut self, content: impl Into<acp::ContentBlock>) -> Self {
        self.attachments.push(content.into());
        self
    }

    pub fn input_text(&self) -> String {
        self.input
            .iter()
            .filter_map(|block| match block {
                acp::ContentBlock::Text(text) => Some(text.text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub(crate) fn assemble(&self) -> Vec<acp::ContentBlock> {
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
    use agent_client_protocol::v1::schema as acp;

    #[test]
    fn a_text_submission_is_all_input() {
        let submission = Submission::text("keep me");
        assert_eq!(submission.input.len(), 1);
        assert!(submission.attachments.is_empty());
        assert_eq!(submission.input_text(), "keep me");
        assert_eq!(
            submission.assemble(),
            vec![acp::ContentBlock::Text(acp::TextContent::new("keep me"))]
        );
    }
}
