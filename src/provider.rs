//! Provider configuration over Goose's ACP extension methods.
//!
//! Goose owns credentials, subscription sign-in and the model catalog. Wings
//! only lists providers, edits their configuration fields and starts the
//! provider-owned sign-in flow.

use agent_client_protocol::{Agent, ConnectionTo, JsonRpcRequest, JsonRpcResponse};
use serde::{Deserialize, Serialize};

/// One provider as Goose reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Provider {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) description: String,
    pub(crate) configured: bool,
    pub(crate) available: bool,
    pub(crate) acp: bool,
    pub(crate) visible_in_setup: bool,
    pub(crate) models: Vec<String>,
    pub(crate) default_model: String,
    pub(crate) config_keys: Vec<ConfigKey>,
}

/// A configuration field a provider needs, such as an API key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ConfigKey {
    pub(crate) name: String,
    pub(crate) label: String,
    pub(crate) secret: bool,
    pub(crate) required: bool,
    pub(crate) placeholder: String,
}

impl Provider {
    /// Fields a person can fill in. OAuth providers have none.
    pub(crate) fn editable_keys(&self) -> impl Iterator<Item = &ConfigKey> {
        self.config_keys
            .iter()
            .filter(|key| !key.secret || key.required)
    }

    /// Goose signs this provider in through its own provider-owned flow.
    pub(crate) fn needs_sign_in(&self) -> bool {
        self.acp || self.config_keys.is_empty()
    }
}

/// A request the window sends to the agent thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ProviderAction {
    List,
    Save {
        provider: String,
        fields: Vec<(String, String)>,
    },
    SignIn {
        provider: String,
    },
    Remove {
        provider: String,
    },
}

pub(crate) type ProviderResult = Result<Vec<Provider>, String>;

#[derive(Debug)]
pub(crate) struct ProviderRequest {
    pub(crate) action: ProviderAction,
    pub(crate) reply: async_channel::Sender<ProviderResult>,
}

/// A sign-in code Goose asks the person to enter on another device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DeviceCode {
    pub(crate) provider: String,
    pub(crate) code: String,
    pub(crate) uri: String,
}

/// Runs one action and answers with the refreshed provider list, so the window
/// never has to reconcile incremental updates.
pub(crate) async fn apply(
    connection: &ConnectionTo<Agent>,
    action: ProviderAction,
) -> ProviderResult {
    match action {
        ProviderAction::List => {}
        ProviderAction::Save { provider, fields } => {
            let fields = fields
                .into_iter()
                .map(|(key, value)| ProviderConfigFieldUpdate { key, value })
                .collect();
            let request = ProviderConfigSaveRequest {
                provider_id: provider,
                fields,
            };
            connection
                .send_request(request)
                .block_task()
                .await
                .map_err(|error| error.to_string())?;
        }
        ProviderAction::SignIn { provider } => {
            let request = ProviderConfigAuthenticateRequest {
                provider_id: provider,
            };
            connection
                .send_request(request)
                .block_task()
                .await
                .map_err(|error| error.to_string())?;
        }
        ProviderAction::Remove { provider } => {
            let request = ProviderConfigDeleteRequest {
                provider_id: provider,
            };
            connection
                .send_request(request)
                .block_task()
                .await
                .map_err(|error| error.to_string())?;
        }
    }

    let response = connection
        .send_request(ListProvidersRequest::default())
        .block_task()
        .await
        .map_err(|error| error.to_string())?;
    Ok(response.entries.into_iter().map(Provider::from).collect())
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonRpcRequest)]
#[request(method = "_goose/unstable/providers/list", response = ListProvidersResponse)]
#[serde(rename_all = "camelCase")]
struct ListProvidersRequest {
    #[serde(default)]
    provider_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonRpcResponse)]
struct ListProvidersResponse {
    #[serde(default)]
    entries: Vec<ProviderEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProviderEntry {
    provider_id: String,
    #[serde(default)]
    provider_name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    configured: bool,
    #[serde(default)]
    available: bool,
    #[serde(default)]
    acp: bool,
    #[serde(default)]
    visible_in_setup: bool,
    #[serde(default)]
    default_model: String,
    #[serde(default)]
    config_keys: Vec<ProviderConfigKey>,
    #[serde(default)]
    models: Vec<ProviderModel>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProviderModel {
    id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProviderConfigKey {
    name: String,
    #[serde(default)]
    label: String,
    #[serde(default)]
    secret: bool,
    #[serde(default)]
    required: bool,
    #[serde(default)]
    placeholder: Option<String>,
}

impl From<ProviderEntry> for Provider {
    fn from(entry: ProviderEntry) -> Self {
        Self {
            id: entry.provider_id,
            name: entry.provider_name,
            description: entry.description,
            configured: entry.configured,
            available: entry.available,
            acp: entry.acp,
            visible_in_setup: entry.visible_in_setup,
            models: entry.models.into_iter().map(|model| model.id).collect(),
            default_model: entry.default_model,
            config_keys: entry
                .config_keys
                .into_iter()
                .map(|key| ConfigKey {
                    name: key.name,
                    label: key.label,
                    secret: key.secret,
                    required: key.required,
                    placeholder: key.placeholder.unwrap_or_default(),
                })
                .collect(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonRpcRequest)]
#[request(
    method = "_goose/unstable/providers/config/save",
    response = ProviderConfigChangeResponse
)]
#[serde(rename_all = "camelCase")]
struct ProviderConfigSaveRequest {
    provider_id: String,
    fields: Vec<ProviderConfigFieldUpdate>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ProviderConfigFieldUpdate {
    key: String,
    value: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonRpcRequest)]
#[request(
    method = "_goose/unstable/providers/config/delete",
    response = ProviderConfigChangeResponse
)]
#[serde(rename_all = "camelCase")]
struct ProviderConfigDeleteRequest {
    provider_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonRpcRequest)]
#[request(
    method = "_goose/unstable/providers/config/authenticate",
    response = ProviderConfigChangeResponse
)]
#[serde(rename_all = "camelCase")]
struct ProviderConfigAuthenticateRequest {
    provider_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonRpcResponse)]
struct ProviderConfigChangeResponse {
    #[serde(default)]
    status: Option<serde_json::Value>,
}

pub(crate) const DEVICE_CODE_METHOD: &str = "_goose/unstable/providers/authentication/device-code";

/// The device code notification Goose sends while signing in.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DeviceCodeNotification {
    provider_id: String,
    user_code: String,
    verification_uri: String,
}

impl DeviceCodeNotification {
    pub(crate) fn into_device_code(self) -> DeviceCode {
        DeviceCode {
            provider: self.provider_id,
            code: self.user_code,
            uri: self.verification_uri,
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_entries_become_provider_views() {
        let entry: ProviderEntry = serde_json::from_str(
            r#"{
                "providerId": "openai",
                "providerName": "OpenAI",
                "description": "OpenAI models",
                "configured": true,
                "available": true,
                "acp": false,
                "defaultModel": "gpt-5",
                "configKeys": [
                    {"name": "OPENAI_API_KEY", "label": "API Key", "secret": true, "required": true}
                ],
                "models": [{"id": "gpt-5"}, {"id": "gpt-5-mini"}]
            }"#,
        )
        .unwrap();
        let provider = Provider::from(entry);
        assert_eq!(provider.id, "openai");
        assert_eq!(provider.models, ["gpt-5", "gpt-5-mini"]);
        assert!(provider.configured);
        assert!(!provider.needs_sign_in());
        assert_eq!(provider.editable_keys().count(), 1);
    }

    #[test]
    fn acp_providers_are_signed_in_rather_than_filled_in() {
        let entry: ProviderEntry = serde_json::from_str(
            r#"{"providerId": "claude-acp", "acp": true, "available": false, "configKeys": []}"#,
        )
        .unwrap();
        let provider = Provider::from(entry);
        assert!(provider.needs_sign_in());
        assert_eq!(provider.editable_keys().count(), 0);
    }
}
