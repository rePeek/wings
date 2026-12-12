//! The model an agent runs on: the one value [`super::Providers`] and
//! [`super::Agent`] share.
//!
//! It holds no connection, entity, credential or execution state, so it can be
//! cloned, stored and passed around freely. A provider entry produces one, an
//! agent consumes one, and neither side knows the other exists.
//!
//! `model.json` in the data directory is Wings' own answer to "what should a new
//! conversation run on"; without one the choice belongs to Goose.

use serde::{Deserialize, Serialize};

const FILE: &str = "model.json";

/// Which provider and model an agent should use, and how hard it should think.
/// An empty field means "leave this to Goose".
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct ModelConfig {
    pub(crate) provider_id: String,
    pub(crate) model_id: String,
    pub(crate) thinking_effort: Option<String>,
}

impl ModelConfig {
    pub(crate) fn new(provider: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            provider_id: provider.into(),
            model_id: model.into(),
            thinking_effort: None,
        }
    }

    /// The provider, when one was named.
    pub(crate) fn provider(&self) -> Option<&str> {
        named(&self.provider_id)
    }

    /// The model, when one was named.
    pub(crate) fn model(&self) -> Option<&str> {
        named(&self.model_id)
    }

    /// The thinking effort, when one was named.
    pub(crate) fn effort(&self) -> Option<&str> {
        self.thinking_effort.as_deref().and_then(named)
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.provider().is_none() && self.model().is_none() && self.effort().is_none()
    }

    /// Reads `model.json`. A missing or unreadable file means "let Goose decide",
    /// so it is not an error.
    pub(crate) fn load() -> Self {
        Self::load_from(path())
    }

    pub(crate) fn load_from(path: std::path::PathBuf) -> Self {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }
}

fn named(value: &str) -> Option<&str> {
    (!value.trim().is_empty()).then_some(value.trim())
}

fn path() -> std::path::PathBuf {
    crate::config::data_dir().join(FILE)
}

#[cfg(test)]
mod tests {
    use super::ModelConfig;
    use std::path::PathBuf;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("wings-model-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("model.json")
    }

    #[test]
    fn a_missing_or_broken_file_leaves_the_choice_to_goose() {
        assert!(ModelConfig::load_from(temp("missing")).is_empty());

        let path = temp("broken");
        std::fs::write(&path, "{ not json").unwrap();
        assert!(ModelConfig::load_from(path).is_empty());

        let path = temp("blank");
        std::fs::write(&path, r#"{"providerId": "  ", "modelId": ""}"#).unwrap();
        assert!(ModelConfig::load_from(path).is_empty());
    }

    #[test]
    fn the_file_names_a_provider_a_model_and_an_effort() {
        let path = temp("full");
        std::fs::write(
            &path,
            r#"{"providerId": "openai", "modelId": "gpt-5", "thinkingEffort": "high"}"#,
        )
        .unwrap();
        let model = ModelConfig::load_from(path);
        assert_eq!(model.provider(), Some("openai"));
        assert_eq!(model.model(), Some("gpt-5"));
        assert_eq!(model.effort(), Some("high"));
    }

    #[test]
    fn a_model_without_a_provider_is_kept() {
        let path = temp("model-only");
        std::fs::write(&path, r#"{"modelId": " sonnet "}"#).unwrap();
        let model = ModelConfig::load_from(path);
        assert_eq!(model.provider(), None);
        assert_eq!(model.model(), Some("sonnet"));
        assert_eq!(model.effort(), None);
    }
}
