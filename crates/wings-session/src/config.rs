use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
#[serde(deny_unknown_fields)]
pub struct ModelId {
    pub provider: String,
    pub model: String,
}

impl ModelId {
    pub fn new(provider: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            provider: provider.into(),
            model: model.into(),
        }
    }
}

/// Stored configuration only; this library never resolves paths or launches tools.
/// None means native defaults/discovery; Some([]) explicitly disables a resource family.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
#[serde(deny_unknown_fields)]
pub struct SessionConfig {
    pub cwd: PathBuf,
    pub directories: Vec<PathBuf>,
    pub model: Option<ModelId>,
    pub thinking_level: Option<String>,
    pub tools: Option<Vec<String>>,
    pub skills: Option<Vec<PathBuf>>,
    pub extensions: Option<Vec<PathBuf>>,
}

impl SessionConfig {
    pub fn new(cwd: impl Into<PathBuf>) -> Self {
        Self {
            cwd: cwd.into(),
            directories: Vec::new(),
            model: None,
            thinking_level: None,
            tools: None,
            skills: None,
            extensions: None,
        }
    }
}
