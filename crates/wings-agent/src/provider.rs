//! Provider catalog and the flows that change it.
//!
//! Goose owns providers, credentials and defaults; this module only tracks what
//! Goose has reported and asks it to change something. It is a handle over the
//! same backend the agents use, not a second source of truth.
//!
//! [`Providers::model_config`] and [`Providers::default_model_config`] are the
//! whole connection between this catalog and an agent: they produce a
//! [`ModelConfig`], and the catalog stays unaware of how many agents exist.

use crate::acp::{ConfigKey, Defaults, DeviceCode, Provider, ProviderAction, ProviderSetup};
use crate::client::ClientCommand;
use crate::model::ModelConfig;
use std::sync::{Arc, Mutex};
use tokio::sync::watch;

/// What a provider request is doing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum RequestState {
    #[default]
    Idle,
    Loading,
    Authenticating(String),
}

impl RequestState {
    pub fn is_busy(&self) -> bool {
        !matches!(self, Self::Idle)
    }

    pub fn is_authenticating(&self, provider: &str) -> bool {
        matches!(self, Self::Authenticating(id) if id == provider)
    }
}

/// The catalog as it stands, for a page that renders it.
#[derive(Clone, Debug, Default)]
pub struct ProvidersSnapshot {
    pub providers: Vec<Provider>,
    pub defaults: Defaults,
    pub state: RequestState,
    pub device_code: Option<DeviceCode>,
    pub error: Option<String>,
}

impl ProvidersSnapshot {
    pub fn providers(&self) -> &[Provider] {
        &self.providers
    }

    pub fn defaults(&self) -> &Defaults {
        &self.defaults
    }

    pub fn device_code(&self) -> Option<&DeviceCode> {
        self.device_code.as_ref()
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn is_busy(&self) -> bool {
        self.state.is_busy()
    }

    pub fn is_authenticating(&self, provider: &str) -> bool {
        self.state.is_authenticating(provider)
    }

    /// The model configuration for one of this provider's models. An empty model
    /// name means the provider's own default.
    pub fn model_config(&self, provider: &str, model: &str) -> Option<ModelConfig> {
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
    pub fn default_model_config(&self) -> Option<ModelConfig> {
        let provider = self.defaults.provider_id.as_deref()?;
        let model = self.defaults.model_id.as_deref().unwrap_or_default();
        self.model_config(provider, model)
    }
}

#[derive(Default)]
struct State {
    providers: Vec<Provider>,
    defaults: Defaults,
    request: RequestState,
    device_code: Option<DeviceCode>,
    error: Option<String>,
    /// Which request owns the answer that is still in flight. A disconnect or a
    /// newer request moves it on, so a late answer from an older one is dropped.
    ticket: u64,
}

impl State {
    fn snapshot(&self) -> ProvidersSnapshot {
        ProvidersSnapshot {
            providers: self.providers.clone(),
            defaults: self.defaults.clone(),
            state: self.request.clone(),
            device_code: self.device_code.clone(),
            error: self.error.clone(),
        }
    }
}

/// A cloneable handle to the provider catalog. Methods that talk to Goose are
/// async; the result is published to everyone watching the snapshot.
#[derive(Clone)]
pub struct Providers {
    commands: async_channel::Sender<ClientCommand>,
    state: Arc<Mutex<State>>,
    snapshot: Arc<watch::Sender<ProvidersSnapshot>>,
}

impl Providers {
    pub(crate) fn new(commands: async_channel::Sender<ClientCommand>) -> Self {
        let (snapshot, _) = watch::channel(ProvidersSnapshot::default());
        Self {
            commands,
            state: Arc::default(),
            snapshot: Arc::new(snapshot),
        }
    }

    pub fn snapshot(&self) -> ProvidersSnapshot {
        self.lock().snapshot()
    }

    pub fn subscribe(&self) -> watch::Receiver<ProvidersSnapshot> {
        self.snapshot.subscribe()
    }

    /// The model configuration for one of this provider's models.
    pub fn model_config(&self, provider: &str, model: &str) -> Option<ModelConfig> {
        self.snapshot().model_config(provider, model)
    }

    /// The model Goose itself considers the default.
    ///
    /// This reads what the catalog last reported and never talks to Goose, so it
    /// is safe to call while drawing. Use [`Self::load_default_model`] when the
    /// answer has to be current.
    pub fn default_model_config(&self) -> Option<ModelConfig> {
        self.snapshot().default_model_config()
    }

    /// The default model, asking Goose first if the catalog has never been read.
    pub async fn load_default_model(&self) -> Option<ModelConfig> {
        if self.snapshot().providers.is_empty() {
            self.refresh().await;
        }
        self.default_model_config()
    }

    pub async fn refresh(&self) {
        self.run(ProviderAction::List).await;
    }

    pub async fn sign_in(&self, provider: String) {
        self.run(ProviderAction::SignIn { provider }).await;
    }

    pub async fn save(&self, provider: String, fields: Vec<(String, String)>) {
        self.run(ProviderAction::Save { provider, fields }).await;
    }

    pub async fn remove(&self, provider: String) {
        self.run(ProviderAction::Remove { provider }).await;
    }

    pub async fn set_default(&self, provider: String, model: Option<String>) {
        self.run(ProviderAction::SetDefault { provider, model })
            .await;
    }

    /// Goose's provider sign-in code arrives as an extension notification.
    pub(crate) fn on_device_code(&self, code: DeviceCode) {
        {
            let mut state = self.lock();
            if !state.request.is_authenticating(&code.provider) {
                return;
            }
            state.device_code = Some(code);
        }
        self.publish();
    }

    pub(crate) fn on_disconnected(&self) {
        self.on_failed(None);
    }

    /// A connection failure ends whatever the page was waiting for; `None` is a
    /// drop without a message.
    pub(crate) fn on_failed(&self, message: Option<String>) {
        {
            let mut state = self.lock();
            if let Some(message) = message {
                state.error = Some(message);
            }
            state.abandon_request();
        }
        self.publish();
    }

    /// Sends one action and replaces the list with Goose's answer, so a page
    /// never has to guess whether a change took effect.
    async fn run(&self, action: ProviderAction) {
        let ticket;
        {
            let mut state = self.lock();
            if state.request.is_busy() {
                return;
            }
            state.device_code = None;
            state.request = match &action {
                ProviderAction::SignIn { provider } => {
                    RequestState::Authenticating(provider.clone())
                }
                _ => RequestState::Loading,
            };
            state.error = None;
            // This request owns the answer that is coming; anything that invalidates
            // it (a disconnect, a newer request) takes the ticket away.
            state.ticket += 1;
            ticket = state.ticket;
        }
        self.publish();

        let result = self.ask(action).await;

        {
            let mut state = self.lock();
            if state.ticket != ticket {
                return;
            }
            state.request = RequestState::Idle;
            state.device_code = None;
            match result {
                Ok(setup) => {
                    state.providers = setup.providers;
                    state.defaults = setup.defaults;
                }
                Err(error) => state.error = Some(error),
            }
        }
        self.publish();
    }

    /// Asks the agent thread to run one provider flow; it owns the connection.
    async fn ask(&self, action: ProviderAction) -> Result<ProviderSetup, String> {
        let (reply, answer) = tokio::sync::oneshot::channel();
        self.commands
            .send(ClientCommand::Providers { action, reply })
            .await
            .map_err(|_| "the agent runtime is gone".to_owned())?;
        answer
            .await
            .map_err(|_| "the agent runtime is gone".to_owned())?
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().expect("provider state")
    }

    fn publish(&self) {
        // `send_replace`, not `send`: with no subscriber a `send` would drop the
        // value and the next reader would see the state before this change.
        self.snapshot.send_replace(self.lock().snapshot());
    }

    #[cfg(test)]
    pub(crate) fn set_providers(&self, providers: Vec<Provider>) {
        self.lock().providers = providers;
        self.publish();
    }

    #[cfg(test)]
    pub(crate) fn set_defaults(&self, defaults: Defaults) {
        self.lock().defaults = defaults;
        self.publish();
    }
}

impl State {
    fn abandon_request(&mut self) {
        if self.request.is_busy() {
            self.request = RequestState::Idle;
            self.device_code = None;
        }
        // Whatever was in flight no longer owns the answer it will eventually get.
        self.ticket += 1;
    }
}

// ---------------------------------------------------------------------------
// Provider classification. These are policy, not protocol DTOs.
// ---------------------------------------------------------------------------

/// Models configures Goose's model services, not external agent runtimes.
pub fn visible_in_models(provider: &Provider) -> bool {
    provider.visible_in_setup && !provider.deprecated && !provider.acp
}

/// API-key setup requires an editable secret; endpoint-only local services
/// are deliberately omitted until Models supports local configuration.
pub fn uses_api_key(provider: &Provider) -> bool {
    !needs_sign_in(provider) && editable_keys(provider).any(|key| key.secret)
}

/// Fields a person can fill in. OAuth providers have none.
pub fn editable_keys(provider: &Provider) -> impl Iterator<Item = &ConfigKey> {
    provider
        .config_keys
        .iter()
        .filter(|key| !key.oauth_flow && !key.device_code_flow)
}

/// Goose signs this provider in through its own provider-owned flow.
pub fn needs_sign_in(provider: &Provider) -> bool {
    provider
        .config_keys
        .iter()
        .any(|key| key.oauth_flow || key.device_code_flow)
}

#[cfg(test)]
mod tests {
    use super::{
        Defaults, ModelConfig, Provider, Providers, editable_keys, needs_sign_in, uses_api_key,
        visible_in_models,
    };
    use crate::acp::{DeviceCode, ProviderSetup};
    use crate::client::ClientCommand;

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
            let provider: Provider = serde_json::from_value(serde_json::json!({
                "providerId": "arbitrary-provider",
                "visibleInSetup": visible,
                "deprecated": deprecated,
                "acp": acp,
                "configured": true,
            }))
            .unwrap();
            assert_eq!(visible_in_models(&provider), expected);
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

    fn openai() -> Provider {
        serde_json::from_value(serde_json::json!({
            "providerId": "openai",
            "providerName": "OpenAI",
            "defaultModel": "gpt-5",
            "models": [{"id": "gpt-5"}, {"id": "gpt-5-mini"}]
        }))
        .unwrap()
    }

    fn providers() -> (Providers, async_channel::Receiver<ClientCommand>) {
        let (commands, requests) = async_channel::unbounded();
        (Providers::new(commands), requests)
    }

    #[test]
    fn a_provider_entry_becomes_a_model_config() {
        let (providers, _requests) = providers();
        providers.set_providers(vec![openai()]);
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
    }

    #[test]
    fn the_default_model_config_comes_from_goose() {
        let (providers, _requests) = providers();
        providers.set_providers(vec![openai()]);
        providers.set_defaults(Defaults {
            provider_id: Some("openai".into()),
            model_id: Some("gpt-5-mini".into()),
        });
        assert_eq!(
            providers.default_model_config(),
            Some(ModelConfig::new("openai", "gpt-5-mini"))
        );

        // Nothing configured yet: the caller decides, not Providers.
        let (empty, _requests) = super::tests::providers();
        assert_eq!(empty.default_model_config(), None);
    }

    #[tokio::test]
    async fn authentication_is_serialized_and_codes_clear_on_failure() {
        let (providers, requests) = super::tests::providers();

        let sign_in = providers.sign_in("copilot".into());
        tokio::pin!(sign_in);
        // The sign-in request is in flight; a second request is not sent.
        tokio::select! {
            _ = &mut sign_in => panic!("sign-in should wait for the answer"),
            command = requests.recv() => {
                let ClientCommand::Providers { action, reply } = command.unwrap() else {
                    panic!("expected a provider request")
                };
                let _ = action;
                providers.on_device_code(DeviceCode {
                    provider: "copilot".into(),
                    code: "ABCD".into(),
                    uri: "https://example.com".into(),
                });
                providers.refresh().await;
                providers.remove("copilot".into()).await;
                assert!(providers.snapshot().device_code().is_some());
                assert!(requests.try_recv().is_err(), "requests are serialized");
                reply
                    .send(Err("Authentication failed".into()))
                    .expect("the flow is waiting");
            }
        }
        sign_in.await;

        let snapshot = providers.snapshot();
        assert!(!snapshot.is_busy());
        assert!(snapshot.device_code().is_none());
        assert!(snapshot.error().is_some());
    }

    /// A request that started before a disconnect must not overwrite the state
    /// after it: its answer belongs to a connection that is gone.
    #[tokio::test]
    async fn an_answer_from_before_a_disconnect_is_dropped() {
        let (providers, requests) = super::tests::providers();
        providers.set_providers(vec![openai()]);

        let refresh = providers.refresh();
        tokio::pin!(refresh);
        tokio::select! {
            _ = &mut refresh => panic!("refresh should wait for the answer"),
            command = requests.recv() => {
                let ClientCommand::Providers { reply, .. } = command.unwrap() else {
                    panic!("expected a provider request")
                };
                // The connection drops while the request is in flight.
                providers.on_disconnected();
                reply
                    .send(Ok(ProviderSetup {
                        providers: Vec::new(),
                        defaults: Defaults::default(),
                    }))
                    .expect("the flow is waiting");
            }
        }
        refresh.await;

        let snapshot = providers.snapshot();
        assert_eq!(
            snapshot.providers().len(),
            1,
            "the stale answer was dropped"
        );
        assert!(!snapshot.is_busy());
    }
}
