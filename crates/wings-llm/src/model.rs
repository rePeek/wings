use crate::{CompletionRequest, CompletionResponse, CompletionStream, Error};
use rig_core::{
    DynModel,
    operation::Completion,
    providers::{anthropic::AnthropicConfig, openai::OpenAIConfig},
    wire::Secret,
};

/// Provider protocol and endpoint, not an Agent backend.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Provider {
    OpenAiChat,
    OpenAiResponses,
    Anthropic,
}

/// Model selection and connection settings. Credentials are never serialized.
/// Without an explicit key, Rig reads the provider's environment configuration.
#[derive(Clone, Debug)]
pub struct ModelConfig {
    provider: Provider,
    model: String,
    api_key: Option<Secret>,
    base_url: Option<String>,
}

impl ModelConfig {
    pub fn new(provider: Provider, model: impl Into<String>) -> Self {
        Self {
            provider,
            model: model.into(),
            api_key: None,
            base_url: None,
        }
    }

    pub fn with_api_key(mut self, key: impl Into<String>) -> Self {
        self.api_key = Some(Secret::from(key.into()));
        self
    }

    /// Full provider API root (for example `https://api.openai.com/v1`).
    pub fn with_base_url(mut self, url: impl Into<String>) -> Self {
        self.base_url = Some(url.into());
        self
    }

    pub fn provider(&self) -> Provider {
        self.provider
    }
    pub fn model(&self) -> &str {
        &self.model
    }
    pub fn base_url(&self) -> Option<&str> {
        self.base_url.as_deref()
    }

    /// Build a reusable Rig connection. No network request is sent here.
    /// Explicit credentials do not read environment configuration.
    pub fn connect(&self) -> Result<Model, Error> {
        if self.model.trim().is_empty() {
            return Err(Error::InvalidConfig("model is empty"));
        }
        let inner = match self.provider {
            Provider::OpenAiChat | Provider::OpenAiResponses => {
                let mut config = match &self.api_key {
                    Some(key) => OpenAIConfig::new(key.clone()),
                    None => OpenAIConfig::from_env()?,
                };
                if let Some(url) = &self.base_url {
                    config = config.with_base_url(url);
                }
                let client = config.client();
                match self.provider {
                    Provider::OpenAiChat => client.chat(&self.model).erase(),
                    _ => client.responses(&self.model).erase(),
                }
            }
            Provider::Anthropic => {
                let mut config = match &self.api_key {
                    Some(key) => AnthropicConfig::new(key.clone()),
                    None => AnthropicConfig::from_env()?,
                };
                if let Some(url) = &self.base_url {
                    config = config.with_base_url(url);
                }
                config.client().completion(&self.model).erase()
            }
        };
        Ok(Model {
            provider: self.provider,
            inner,
        })
    }
}

/// A selected Rig completion model. Clones share the underlying connection.
/// This is single-call completion, not an Agent Loop or Session owner.
#[derive(Clone, Debug)]
pub struct Model {
    provider: Provider,
    inner: DynModel<Completion>,
}

impl Model {
    pub fn provider(&self) -> Provider {
        self.provider
    }
    pub fn id(&self) -> &str {
        self.inner.id().expect("completion model has an id")
    }

    pub async fn complete(&self, request: CompletionRequest) -> Result<CompletionResponse, Error> {
        Ok(self.inner.call(request).await?)
    }

    /// Poll for Rig events; call `finish()` to obtain the complete structured response.
    /// Errors after opening remain native Rig ProviderError values. Dropping cancels.
    pub fn stream(&self, request: CompletionRequest) -> Result<CompletionStream, Error> {
        Ok(self.inner.stream(request)?)
    }
}
