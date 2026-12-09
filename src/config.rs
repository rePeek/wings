use serde::Deserialize;
use std::{collections::HashMap, path::PathBuf};

#[derive(Deserialize)]
pub struct Config {
    pub endpoint: String,
    pub auth_env: String,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            endpoint: "http://127.0.0.1:3284/acp".into(),
            auth_env: "GOOSE_SERVER__SECRET_KEY".into(),
        }
    }
}
impl Config {
    pub fn load() -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        #[derive(Deserialize)]
        struct File {
            agents: HashMap<String, Config>,
        }
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".config")))
            .ok_or("HOME or XDG_CONFIG_HOME must be set")?;
        let path = base.join("wings/config.toml");
        let mut config = if path.exists() {
            let mut file: File = toml::from_str(&std::fs::read_to_string(path)?)?;
            file.agents
                .remove("goose-local")
                .ok_or("missing agents.goose-local")?
        } else {
            Self::default()
        };
        if let Ok(endpoint) = std::env::var("WINGS_AGENT_ENDPOINT") {
            config.endpoint = endpoint;
        }
        if !config.endpoint.starts_with("http://") && !config.endpoint.starts_with("https://") {
            return Err("SDK 2.2.0 cannot authenticate WebSocket connections; use HTTP(S)".into());
        }
        Ok(config)
    }
}
