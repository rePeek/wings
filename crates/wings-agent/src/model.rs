//! The model an agent runs on: the one value a provider and an agent share.
//!
//! It holds no connection, entity, credential or execution state, so it can be
//! cloned, stored and passed around freely. A provider entry produces one, an
//! agent consumes one, and neither side knows the other exists.
//!
//! Where a caller keeps its default model is its own business: this crate never
//! reads a file.

use serde::{Deserialize, Serialize};

/// Which provider and model an agent should use, and how hard it should think.
/// An empty field means "leave this to Goose".
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ModelConfig {
    pub provider_id: String,
    pub model_id: String,
    pub thinking_effort: Option<String>,
}

impl ModelConfig {
    pub fn new(provider: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            provider_id: provider.into(),
            model_id: model.into(),
            thinking_effort: None,
        }
    }

    /// The provider, when one was named.
    pub fn provider(&self) -> Option<&str> {
        named(&self.provider_id)
    }

    /// The model, when one was named.
    pub fn model(&self) -> Option<&str> {
        named(&self.model_id)
    }

    /// The thinking effort, when one was named.
    pub fn effort(&self) -> Option<&str> {
        self.thinking_effort.as_deref().and_then(named)
    }

    pub fn with_thinking_effort(mut self, effort: impl Into<String>) -> Self {
        self.thinking_effort = Some(effort.into());
        self
    }

    pub fn is_empty(&self) -> bool {
        self.provider().is_none() && self.model().is_none() && self.effort().is_none()
    }
}

fn named(value: &str) -> Option<&str> {
    (!value.trim().is_empty()).then_some(value.trim())
}

#[cfg(test)]
mod tests {
    use super::ModelConfig;

    #[test]
    fn a_file_style_config_keeps_its_three_fields() {
        let model: ModelConfig = serde_json::from_str(
            r#"{"providerId": "openai", "modelId": "gpt-5", "thinkingEffort": "high"}"#,
        )
        .unwrap();
        assert_eq!(model.provider(), Some("openai"));
        assert_eq!(model.model(), Some("gpt-5"));
        assert_eq!(model.effort(), Some("high"));
        assert_eq!(
            model,
            ModelConfig::new("openai", "gpt-5").with_thinking_effort("high")
        );
    }

    #[test]
    fn blank_fields_mean_goose_decides() {
        let model: ModelConfig =
            serde_json::from_str(r#"{"providerId": "  ", "modelId": ""}"#).unwrap();
        assert!(model.is_empty());
    }

    #[test]
    fn a_model_without_a_provider_is_kept() {
        let model: ModelConfig = serde_json::from_str(r#"{"modelId": " sonnet "}"#).unwrap();
        assert_eq!(model.provider(), None);
        assert_eq!(model.model(), Some("sonnet"));
        assert_eq!(model.effort(), None);
    }
}
