//! The model a new conversation starts on.
//!
//! Goose owns providers, credentials and the model list they report. Wings keeps
//! one small file that names the provider and model it wants agents to start
//! with; without one the choice belongs to Goose. The agent crate never reads
//! this file: it only receives the [`ModelConfig`] this module produces.

use crate::agent::ModelConfig;
use serde_json::Value;
use std::path::PathBuf;

const FILE: &str = "model.json";

/// Reads `model.json`. A missing or unreadable file means "let Goose decide", so
/// it is not an error.
pub(crate) fn load() -> ModelConfig {
    load_from(path())
}

pub(crate) fn load_from(path: PathBuf) -> ModelConfig {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|value| serde_json::from_value::<ModelConfig>(value).ok())
        .unwrap_or_default()
}

pub(crate) fn path() -> PathBuf {
    crate::config::data_dir().join(FILE)
}

#[cfg(test)]
mod tests {
    use super::load_from;
    use std::path::PathBuf;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("wings-model-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("model.json")
    }

    #[test]
    fn a_missing_or_broken_file_leaves_the_choice_to_goose() {
        assert!(load_from(temp("missing")).is_empty());

        let path = temp("broken");
        std::fs::write(&path, "{ not json").unwrap();
        assert!(load_from(path).is_empty());
    }

    #[test]
    fn the_file_names_a_provider_a_model_and_an_effort() {
        let path = temp("full");
        std::fs::write(
            &path,
            r#"{"providerId": "openai", "modelId": "gpt-5", "thinkingEffort": "high"}"#,
        )
        .unwrap();
        let model = load_from(path);
        assert_eq!(model.provider(), Some("openai"));
        assert_eq!(model.model(), Some("gpt-5"));
        assert_eq!(model.effort(), Some("high"));
    }

    #[test]
    fn a_model_without_a_provider_is_kept() {
        let path = temp("model-only");
        std::fs::write(&path, r#"{"modelId": " sonnet "}"#).unwrap();
        let model = load_from(path);
        assert_eq!(model.provider(), None);
        assert_eq!(model.model(), Some("sonnet"));
    }
}
