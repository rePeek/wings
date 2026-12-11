//! Provider configuration over Goose's ACP extension methods.
//!
//! Goose owns credentials, subscription sign-in and the model catalog. Wings
//! only lists providers, edits their configuration fields and starts the
//! provider-owned sign-in flow.

use agent_client_protocol::{Agent, ConnectionTo, JsonRpcRequest, JsonRpcResponse};
use serde::{Deserialize, Serialize};

/// One provider as Goose reports it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct Provider {
    #[serde(rename = "providerId")]
    pub(crate) id: String,
    #[serde(rename = "providerName")]
    pub(crate) name: String,
    pub(crate) description: String,
    pub(crate) configured: bool,
    pub(crate) acp: bool,
    pub(crate) visible_in_setup: bool,
    pub(crate) deprecated: bool,
    pub(crate) models: Vec<ProviderModel>,
    pub(crate) default_model: String,
    pub(crate) config_keys: Vec<ConfigKey>,
}

/// A configuration field a provider needs, such as an API key.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct ConfigKey {
    pub(crate) name: String,
    pub(crate) label: String,
    pub(crate) secret: bool,
    pub(crate) required: bool,
    pub(crate) oauth_flow: bool,
    pub(crate) device_code_flow: bool,
}

impl Provider {
    /// Models configures Goose's model services, not external agent runtimes.
    pub(crate) fn visible_in_models(&self) -> bool {
        self.visible_in_setup && !self.deprecated && !self.acp
    }

    /// API-key setup requires an editable secret; endpoint-only local services
    /// are deliberately omitted until Models supports local configuration.
    pub(crate) fn uses_api_key(&self) -> bool {
        !self.needs_sign_in() && self.editable_keys().any(|key| key.secret)
    }

    /// Fields a person can fill in. OAuth providers have none.
    pub(crate) fn editable_keys(&self) -> impl Iterator<Item = &ConfigKey> {
        self.config_keys
            .iter()
            .filter(|key| !key.oauth_flow && !key.device_code_flow)
    }

    /// Goose signs this provider in through its own provider-owned flow.
    pub(crate) fn needs_sign_in(&self) -> bool {
        self.config_keys
            .iter()
            .any(|key| key.oauth_flow || key.device_code_flow)
    }
}

/// A request the window sends to the agent thread.
#[derive(Clone, PartialEq, Eq)]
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
    SetDefault {
        provider: String,
        model: Option<String>,
    },
}

#[derive(Debug)]
pub(crate) struct ProviderSetup {
    pub(crate) providers: Vec<Provider>,
    pub(crate) defaults: Defaults,
}

pub(crate) type ProviderResult = Result<ProviderSetup, String>;

impl std::fmt::Debug for ProviderAction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Save { provider, .. } => f
                .debug_struct("Save")
                .field("provider", provider)
                .field("fields", &"[REDACTED]")
                .finish(),
            Self::List => f.write_str("List"),
            Self::SignIn { provider } => f.debug_tuple("SignIn").field(provider).finish(),
            Self::Remove { provider } => f.debug_tuple("Remove").field(provider).finish(),
            Self::SetDefault { provider, model } => f
                .debug_tuple("SetDefault")
                .field(provider)
                .field(model)
                .finish(),
        }
    }
}

#[derive(Debug)]
pub(crate) struct ProviderRequest {
    pub(crate) action: ProviderAction,
    pub(crate) reply: async_channel::Sender<ProviderResult>,
}

/// A sign-in code Goose asks the person to enter on another device.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub(crate) struct DeviceCode {
    #[serde(rename = "providerId")]
    pub(crate) provider: String,
    #[serde(rename = "userCode")]
    pub(crate) code: String,
    #[serde(rename = "verificationUri")]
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
        ProviderAction::SetDefault { provider, model } => {
            connection
                .send_request(DefaultsSaveRequest {
                    provider_id: provider,
                    model_id: model,
                })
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
    let defaults = connection
        .send_request(DefaultsReadRequest {})
        .block_task()
        .await
        .map_err(|error| error.to_string())?;
    Ok(ProviderSetup {
        providers: response.entries,
        defaults,
    })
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
    entries: Vec<Provider>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ProviderModel {
    pub(crate) id: String,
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

/// Goose owns and persists these defaults; Wings only displays its response.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonRpcResponse)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Defaults {
    pub(crate) provider_id: Option<String>,
    pub(crate) model_id: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonRpcRequest)]
#[request(method = "_goose/unstable/defaults/read", response = Defaults)]
struct DefaultsReadRequest {}

#[derive(Clone, Debug, Serialize, Deserialize, JsonRpcRequest)]
#[request(method = "_goose/unstable/defaults/save", response = Defaults)]
#[serde(rename_all = "camelCase")]
struct DefaultsSaveRequest {
    provider_id: String,
    model_id: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_entries_become_provider_views() {
        let provider: Provider = serde_json::from_str(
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
        assert_eq!(provider.id, "openai");
        assert_eq!(
            provider
                .models
                .iter()
                .map(|model| model.id.as_str())
                .collect::<Vec<_>>(),
            ["gpt-5", "gpt-5-mini"]
        );
        assert!(provider.configured);
        assert!(!provider.needs_sign_in());
        assert_eq!(provider.editable_keys().count(), 1);
    }

    #[test]
    fn authentication_uses_metadata_not_acp_or_empty_fields() {
        for json in [
            r#"{"providerId":"claude-acp","acp":true}"#,
            r#"{"providerId":"local","configKeys":[]}"#,
        ] {
            let provider = serde_json::from_str::<Provider>(json).unwrap();
            assert!(!provider.needs_sign_in());
        }
        for flow in ["oauthFlow", "deviceCodeFlow"] {
            let provider = serde_json::from_value::<Provider>(serde_json::json!({
                "providerId": "subscription",
                "configKeys": [{"name":"TOKEN", "secret":true, "required":true, flow:true}]
            }))
            .unwrap();
            assert!(provider.needs_sign_in());
            assert_eq!(provider.editable_keys().count(), 0);
        }
    }
}

#[cfg(test)]
mod visibility_tests {
    use super::Provider;

    #[test]
    fn models_only_lists_visible_non_deprecated_model_services() {
        for (visible, deprecated, acp, expected) in [
            (true, false, false, true),
            (false, false, false, false),
            (true, true, false, false),
            (true, false, true, false),
        ] {
            for configured in [false, true] {
                let provider: Provider = serde_json::from_value(serde_json::json!({
                    "providerId": "arbitrary-provider",
                    "visibleInSetup": visible,
                    "deprecated": deprecated,
                    "acp": acp,
                    "configured": configured,
                }))
                .unwrap();
                assert_eq!(provider.visible_in_models(), expected);
            }
        }
    }

    #[test]
    fn subscription_metadata_does_not_hide_native_model_services() {
        let provider: Provider = serde_json::from_value(serde_json::json!({
            "providerId": "subscription",
            "visibleInSetup": true,
            "configKeys": [{"name": "TOKEN", "oauthFlow": true}],
        }))
        .unwrap();
        assert!(provider.visible_in_models());
        assert!(provider.needs_sign_in());
    }

    #[test]
    fn api_key_group_excludes_subscriptions_and_endpoint_only_services() {
        for (keys, expected) in [
            (serde_json::json!([{ "name": "KEY", "secret": true }]), true),
            (
                serde_json::json!([{ "name": "TOKEN", "secret": true, "oauthFlow": true }]),
                false,
            ),
            (
                serde_json::json!([{ "name": "TOKEN", "secret": true, "deviceCodeFlow": true }]),
                false,
            ),
            (
                serde_json::json!([{ "name": "HOST", "secret": false }]),
                false,
            ),
            (serde_json::json!([]), false),
        ] {
            let provider: Provider = serde_json::from_value(serde_json::json!({
                "providerId": "arbitrary", "configKeys": keys,
            }))
            .unwrap();
            assert_eq!(provider.uses_api_key(), expected);
        }
    }
}

#[cfg(test)]
mod protocol_tests {
    use super::*;

    #[test]
    fn api_key_is_redacted_in_debug_output() {
        let action = ProviderAction::Save {
            provider: "openai".into(),
            fields: vec![("KEY".into(), "secret-api-key".into())],
        };
        assert!(!format!("{action:?}").contains("secret-api-key"));
    }

    #[test]
    fn device_code_uses_goose_field_names() {
        let code: DeviceCode = serde_json::from_value(serde_json::json!({
            "providerId":"copilot", "userCode":"ABCD", "verificationUri":"https://example.com"
        }))
        .unwrap();
        assert_eq!(code.provider, "copilot");
        assert_eq!(code.code, "ABCD");
    }
}
