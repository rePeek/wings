//! Provider business state: the catalog, defaults, and the sign-in/save flows.
//! Credentials and defaults are owned and persisted by Goose; Wings only tracks
//! the state it has read and the current authentication flow.

use super::acp::{Backend, ConfigKey, Defaults, DeviceCode, Provider, ProviderAction};
use super::model::ModelConfig;
use gpui_kit::Context;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum RequestState {
    #[default]
    Idle,
    Loading,
    Authenticating(String),
}

impl RequestState {
    pub(crate) fn is_busy(&self) -> bool {
        !matches!(self, Self::Idle)
    }

    pub(crate) fn is_authenticating(&self, provider: &str) -> bool {
        matches!(self, Self::Authenticating(id) if id == provider)
    }
}

pub(crate) struct Providers {
    backend: Backend,
    providers: Vec<Provider>,
    defaults: Defaults,
    state: RequestState,
    device_code: Option<DeviceCode>,
    error: Option<String>,
}

impl Providers {
    pub(crate) fn new(backend: Backend) -> Self {
        Self {
            backend,
            providers: Vec::new(),
            defaults: Defaults::default(),
            state: RequestState::Idle,
            device_code: None,
            error: None,
        }
    }

    pub(crate) fn refresh(&mut self, cx: &mut Context<Self>) {
        self.run(ProviderAction::List, cx);
    }

    pub(crate) fn sign_in(&mut self, provider: String, cx: &mut Context<Self>) {
        self.run(ProviderAction::SignIn { provider }, cx);
    }

    pub(crate) fn save(
        &mut self,
        provider: String,
        fields: Vec<(String, String)>,
        cx: &mut Context<Self>,
    ) {
        self.run(ProviderAction::Save { provider, fields }, cx);
    }

    pub(crate) fn remove(&mut self, provider: String, cx: &mut Context<Self>) {
        self.run(ProviderAction::Remove { provider }, cx);
    }

    pub(crate) fn set_default(
        &mut self,
        provider: String,
        model: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.run(ProviderAction::SetDefault { provider, model }, cx);
    }

    pub(crate) fn set_device_code(&mut self, code: Option<DeviceCode>, cx: &mut Context<Self>) {
        if code
            .as_ref()
            .is_some_and(|code| !self.state.is_authenticating(&code.provider))
        {
            return;
        }
        self.device_code = code;
        cx.notify();
    }

    pub(crate) fn on_disconnected(&mut self, cx: &mut Context<Self>) {
        self.abandon_request();
        cx.notify();
    }

    /// A connection failure ends whatever the page was waiting for.
    pub(crate) fn on_failed(&mut self, message: String, cx: &mut Context<Self>) {
        self.error = Some(message);
        self.abandon_request();
        cx.notify();
    }

    fn abandon_request(&mut self) {
        if self.state.is_busy() {
            self.state = RequestState::Idle;
            self.device_code = None;
        }
    }

    /// Sends one action and replaces the list with Goose's answer, so the page
    /// never has to guess whether a change took effect.
    fn run(&mut self, action: ProviderAction, cx: &mut Context<Self>) {
        if self.state.is_busy() {
            return;
        }
        self.device_code = None;
        self.state = match &action {
            ProviderAction::SignIn { provider } => RequestState::Authenticating(provider.clone()),
            _ => RequestState::Loading,
        };
        self.error = None;
        let backend = self.backend.clone();
        cx.spawn(async move |this, cx| {
            let result = backend.providers(action).await;
            let _ = this.update(cx, |this, cx| {
                this.state = RequestState::Idle;
                this.device_code = None;
                match result {
                    Ok(setup) => {
                        this.providers = setup.providers;
                        this.defaults = setup.defaults;
                    }
                    Err(error) => this.error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn providers(&self) -> &[Provider] {
        &self.providers
    }

    pub(crate) fn defaults(&self) -> &Defaults {
        &self.defaults
    }

    /// The model configuration for one of this provider's models. An empty model
    /// name means the provider's own default.
    ///
    /// This and [`Self::default_model_config`] are the whole connection between
    /// this catalog and an agent: they produce a value, and Providers stays
    /// unaware of how many agents exist.
    pub(crate) fn model_config(&self, provider: &str, model: &str) -> Option<ModelConfig> {
        let entry = self.providers.iter().find(|entry| entry.id == provider)?;
        let model = if model.trim().is_empty() {
            entry.default_model.clone()
        } else {
            model.trim().to_owned()
        };
        if model.is_empty() {
            return None;
        }
        Some(ModelConfig::new(entry.id.clone(), model))
    }

    /// The model Goose itself considers the default.
    pub(crate) fn default_model_config(&self) -> Option<ModelConfig> {
        let provider = self.defaults.provider_id.as_deref()?;
        let model = self.defaults.model_id.as_deref().unwrap_or_default();
        self.model_config(provider, model)
    }

    pub(crate) fn device_code(&self) -> Option<&DeviceCode> {
        self.device_code.as_ref()
    }

    pub(crate) fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub(crate) fn is_busy(&self) -> bool {
        self.state.is_busy()
    }

    pub(crate) fn is_authenticating(&self, provider: &str) -> bool {
        self.state.is_authenticating(provider)
    }

    #[cfg(test)]
    pub(crate) fn set_providers(&mut self, providers: Vec<Provider>) {
        self.providers = providers;
    }

    #[cfg(test)]
    pub(crate) fn set_defaults(&mut self, defaults: Defaults) {
        self.defaults = defaults;
    }
}

// ---------------------------------------------------------------------------
// Provider classification. These are policy, not protocol DTOs.
// ---------------------------------------------------------------------------

/// Models configures Goose's model services, not external agent runtimes.
pub(crate) fn visible_in_models(provider: &Provider) -> bool {
    provider.visible_in_setup && !provider.deprecated && !provider.acp
}

/// API-key setup requires an editable secret; endpoint-only local services
/// are deliberately omitted until Models supports local configuration.
pub(crate) fn uses_api_key(provider: &Provider) -> bool {
    !needs_sign_in(provider) && editable_keys(provider).any(|key| key.secret)
}

/// Fields a person can fill in. OAuth providers have none.
pub(crate) fn editable_keys(provider: &Provider) -> impl Iterator<Item = &ConfigKey> {
    provider
        .config_keys
        .iter()
        .filter(|key| !key.oauth_flow && !key.device_code_flow)
}

/// Goose signs this provider in through its own provider-owned flow.
pub(crate) fn needs_sign_in(provider: &Provider) -> bool {
    provider
        .config_keys
        .iter()
        .any(|key| key.oauth_flow || key.device_code_flow)
}

#[cfg(test)]
mod tests {
    use super::{
        Provider, Providers, editable_keys, needs_sign_in, uses_api_key, visible_in_models,
    };
    use gpui_kit::AppContext;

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
        assert!(!needs_sign_in(&provider));
        assert_eq!(editable_keys(&provider).count(), 1);
    }

    #[test]
    fn authentication_uses_metadata_not_acp_or_empty_fields() {
        for json in [
            r#"{"providerId":"claude-acp","acp":true}"#,
            r#"{"providerId":"local","configKeys":[]}"#,
        ] {
            let provider = serde_json::from_str::<Provider>(json).unwrap();
            assert!(!needs_sign_in(&provider));
        }
        for flow in ["oauthFlow", "deviceCodeFlow"] {
            let provider = serde_json::from_value::<Provider>(serde_json::json!({
                "providerId": "subscription",
                "configKeys": [{"name":"TOKEN", "secret":true, "required":true, flow:true}]
            }))
            .unwrap();
            assert!(needs_sign_in(&provider));
            assert_eq!(editable_keys(&provider).count(), 0);
        }
    }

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
                assert_eq!(visible_in_models(&provider), expected);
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
        assert!(visible_in_models(&provider));
        assert!(needs_sign_in(&provider));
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
            assert_eq!(uses_api_key(&provider), expected);
        }
    }

    #[gpui_kit::test]
    fn authentication_is_serialized_and_codes_clear_on_failure(cx: &mut gpui_kit::TestAppContext) {
        use crate::agent::acp::{Backend, Command, DeviceCode};

        let (commands, requests) = async_channel::unbounded();
        let state = cx.new(|_| Providers::new(Backend::from_sender(commands)));
        state.update(cx, |state, cx| state.sign_in("copilot".into(), cx));
        cx.run_until_parked();
        let Command::Providers(request) = requests.try_recv().unwrap() else {
            panic!()
        };
        state.update(cx, |state, cx| {
            state.set_device_code(
                Some(DeviceCode {
                    provider: "copilot".into(),
                    code: "ABCD".into(),
                    uri: "https://example.com".into(),
                }),
                cx,
            );
            state.refresh(cx);
            state.remove("copilot".into(), cx);
            assert!(state.device_code().is_some());
        });
        assert!(requests.try_recv().is_err());
        request
            .reply
            .send_blocking(Err("Authentication failed".into()))
            .unwrap();
        cx.run_until_parked();
        state.read_with(cx, |state, _| {
            assert!(!state.is_busy());
            assert!(state.device_code().is_none());
            assert!(state.error().is_some());
        });
    }
}

#[cfg(test)]
mod model_tests {
    use super::{Defaults, ModelConfig, Provider, Providers};
    use gpui_kit::{AppContext, TestAppContext};

    fn openai() -> Provider {
        serde_json::from_value(serde_json::json!({
            "providerId": "openai",
            "providerName": "OpenAI",
            "defaultModel": "gpt-5",
            "models": [{"id": "gpt-5"}, {"id": "gpt-5-mini"}]
        }))
        .unwrap()
    }

    #[gpui_kit::test]
    fn a_provider_entry_becomes_a_model_config(cx: &mut TestAppContext) {
        let (tx, _requests) = async_channel::unbounded();
        let providers = cx.new(|_| Providers::new(super::Backend::from_sender(tx)));
        providers.update(cx, |providers, _| providers.set_providers(vec![openai()]));

        providers.read_with(cx, |providers, _| {
            assert_eq!(
                providers.model_config("openai", "gpt-5-mini"),
                Some(ModelConfig::new("openai", "gpt-5-mini"))
            );
            // An empty model name means the provider's own default.
            assert_eq!(
                providers.model_config("openai", ""),
                Some(ModelConfig::new("openai", "gpt-5"))
            );
            assert_eq!(providers.model_config("nobody", "gpt-5"), None);
        });
    }

    #[gpui_kit::test]
    fn the_default_model_config_comes_from_goose(cx: &mut TestAppContext) {
        let (tx, _requests) = async_channel::unbounded();
        let providers = cx.new(|_| Providers::new(super::Backend::from_sender(tx)));
        providers.update(cx, |providers, _| {
            providers.set_providers(vec![openai()]);
            providers.set_defaults(Defaults {
                provider_id: Some("openai".into()),
                model_id: Some("gpt-5-mini".into()),
            });
        });
        assert_eq!(
            providers.read_with(cx, |providers, _| providers.default_model_config()),
            Some(ModelConfig::new("openai", "gpt-5-mini"))
        );

        // Nothing configured yet: the caller decides, not Providers.
        let (tx, _requests) = async_channel::unbounded();
        let empty = cx.new(|_| Providers::new(super::Backend::from_sender(tx)));
        assert_eq!(
            empty.read_with(cx, |providers, _| providers.default_model_config()),
            None
        );
    }
}
