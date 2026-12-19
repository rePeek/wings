//! The model a new conversation starts on, and the model configuration
//! transactions shared by Chat and the ACP session setup.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

const FILE: &str = "model.json";

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ModelConfig {
    pub provider_id: String,
    pub model_id: String,
    pub thinking_effort: Option<String>,
}

impl ModelConfig {
    #[cfg(test)]
    pub fn new(provider: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            provider_id: provider.into(),
            model_id: model.into(),
            thinking_effort: None,
        }
    }

    pub fn provider(&self) -> Option<&str> {
        named(&self.provider_id)
    }

    pub fn model(&self) -> Option<&str> {
        named(&self.model_id)
    }

    pub fn effort(&self) -> Option<&str> {
        self.thinking_effort.as_deref().and_then(named)
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.provider().is_none() && self.model().is_none() && self.effort().is_none()
    }

    #[cfg(test)]
    pub fn with_thinking_effort(mut self, effort: impl Into<String>) -> Self {
        self.thinking_effort = Some(effort.into());
        self
    }
}

fn named(value: &str) -> Option<&str> {
    (!value.trim().is_empty()).then_some(value.trim())
}

/// Reads `model.json`. A missing or unreadable file means "let Goose decide", so
/// it is not an error.
pub(crate) fn load() -> ModelConfig {
    load_from(path())
}

pub(crate) fn load_from(path: PathBuf) -> ModelConfig {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

pub(crate) fn path() -> PathBuf {
    crate::config::data_dir().join(FILE)
}

use agent_client_protocol::v1::schema as acp;

#[derive(Clone)]
pub(crate) struct ConfigStep {
    pub(crate) id: &'static str,
    pub(crate) value: String,
    pub(crate) required: bool,
}

pub(crate) fn configuration_steps(model: &ModelConfig) -> Vec<ConfigStep> {
    let mut steps = Vec::new();
    if let Some(provider) = model.provider() {
        steps.push(ConfigStep {
            id: "provider",
            value: provider.to_owned(),
            required: true,
        });
    }
    if let Some(id) = model.model() {
        steps.push(ConfigStep {
            id: "model",
            value: id.to_owned(),
            required: true,
        });
    }
    if let Some(effort) = model.effort() {
        steps.push(ConfigStep {
            id: "thinking_effort",
            value: effort.to_owned(),
            required: false,
        });
    }
    steps
}

pub(crate) fn reported_option(options: &[acp::SessionConfigOption], id: &str) -> Option<String> {
    let option = options.iter().find(|option| option.id.to_string() == id)?;
    Some(match &option.kind {
        acp::SessionConfigKind::Select(select) => select.current_value.to_string(),
        acp::SessionConfigKind::Boolean(boolean) => boolean.current_value.to_string(),
        _ => String::new(),
    })
}

pub(crate) fn requested_model_is_applied(
    requested: &ModelConfig,
    options: &[acp::SessionConfigOption],
) -> bool {
    configuration_steps(requested).iter().all(|step| {
        !step.required || reported_option(options, step.id).as_deref() == Some(step.value.as_str())
    })
}

pub(crate) fn model_before_config_choice(
    requested: &ModelConfig,
    options: &[acp::SessionConfigOption],
) -> ModelConfig {
    let mut model = requested.clone();
    if model.provider().is_none()
        && let Some(provider) = reported_option(options, "provider")
    {
        model.provider_id = provider;
    }
    if model.model().is_none()
        && let Some(id) = reported_option(options, "model")
    {
        model.model_id = id;
    }
    if model.effort().is_none() {
        model.thinking_effort = reported_option(options, "thinking_effort");
    }
    model
}

pub(crate) fn commit_config_choice(
    requested: &mut ModelConfig,
    options: &[acp::SessionConfigOption],
    id: &str,
) -> Result<(), String> {
    let Some(reported) = reported_option(options, id) else {
        return Err(format!("the agent did not confirm option '{id}'"));
    };
    match id {
        "provider" => {
            requested.provider_id = reported;
            if let Some(model) = reported_option(options, "model") {
                requested.model_id = model;
            }
        }
        "model" => {
            requested.model_id = reported;
            if let Some(provider) = reported_option(options, "provider") {
                requested.provider_id = provider;
            }
        }
        "thinking_effort" => {
            requested.thinking_effort = (!reported.is_empty()).then_some(reported);
        }
        _ => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{ModelConfig, load_from};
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
}

#[cfg(test)]
mod configuration_tests {
    use super::{
        ModelConfig, commit_config_choice, configuration_steps, model_before_config_choice,
        reported_option, requested_model_is_applied,
    };
    use agent_client_protocol::v1::schema::{
        SessionConfigOption, SessionConfigOptionValue, SessionConfigSelectOption,
    };

    fn option(id: &'static str, value: &'static str) -> SessionConfigOption {
        SessionConfigOption::select(
            id,
            id,
            value,
            vec![SessionConfigSelectOption::new(value, value)],
        )
    }

    #[test]
    fn configuration_steps_follow_provider_model_effort_order() {
        let model = ModelConfig::new("openai", "gpt-5").with_thinking_effort("high");
        let steps = configuration_steps(&model);
        assert_eq!(
            steps.iter().map(|step| step.id).collect::<Vec<_>>(),
            ["provider", "model", "thinking_effort"]
        );
        assert_eq!(steps[0].value, "openai");
        assert!(steps[0].required);
        assert!(!steps[2].required);
    }

    #[test]
    fn a_requested_model_is_applied_only_when_the_agent_reports_it() {
        let requested = ModelConfig::new("openai", "gpt-5");
        assert!(!requested_model_is_applied(
            &requested,
            &[option("provider", "openai"), option("model", "other")]
        ));
        assert!(requested_model_is_applied(
            &requested,
            &[option("provider", "openai"), option("model", "gpt-5")]
        ));
        assert_eq!(
            reported_option(&[option("provider", "openai")], "provider").as_deref(),
            Some("openai")
        );
    }

    #[test]
    fn config_choices_commit_reported_values_and_reject_missing_confirmation() {
        let options = [
            option("provider", "anthropic"),
            option("model", "claude"),
            option("thinking_effort", "high"),
        ];
        let mut requested = ModelConfig::default();
        let recovered = model_before_config_choice(&requested, &options);
        assert_eq!(recovered.provider(), Some("anthropic"));
        assert_eq!(recovered.model(), Some("claude"));
        assert_eq!(recovered.effort(), Some("high"));

        commit_config_choice(&mut requested, &options, "provider").unwrap();
        assert_eq!(requested.provider(), Some("anthropic"));
        assert_eq!(requested.model(), Some("claude"));
        commit_config_choice(&mut requested, &options, "thinking_effort").unwrap();
        assert_eq!(requested.effort(), Some("high"));

        assert!(
            commit_config_choice(&mut requested, &[option("provider", "anthropic")], "model")
                .unwrap_err()
                .contains("model")
        );
        assert_eq!(
            reported_option(
                &[SessionConfigOption::boolean("flag", "Flag", true)],
                "flag"
            )
            .as_deref(),
            Some("true")
        );
        let value = SessionConfigOptionValue::value_id("gpt-5");
        assert_eq!(value.as_value_id().unwrap().to_string(), "gpt-5");
    }
}
