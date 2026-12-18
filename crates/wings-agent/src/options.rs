use crate::model::ModelConfig;
use agent_client_protocol::schema::v1 as acp;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AgentOptions {
    pub model: ModelConfig,
    pub working_dir: Option<PathBuf>,
    pub mcp_servers: Vec<acp::McpServer>,
}

impl From<ModelConfig> for AgentOptions {
    fn from(model: ModelConfig) -> Self {
        Self {
            model,
            ..Self::default()
        }
    }
}

impl AgentOptions {
    pub(crate) fn resolved(mut self, default_working_dir: &std::path::Path) -> Self {
        if self.working_dir.is_none() {
            self.working_dir = Some(default_working_dir.to_path_buf());
        }
        self
    }
}
