/// Configuration and provider failures. Provider errors retain their original source.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    #[error("invalid model configuration: {0}")]
    InvalidConfig(&'static str),
    #[error(transparent)]
    Environment(#[from] rig_core::client::EnvError),
    #[error(transparent)]
    Provider(#[from] Box<rig_core::error::ProviderError>),
}

impl From<rig_core::error::ProviderError> for Error {
    fn from(error: rig_core::error::ProviderError) -> Self {
        Self::Provider(Box::new(error))
    }
}
