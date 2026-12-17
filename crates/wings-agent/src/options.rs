use crate::model::ModelConfig;
use agent_client_protocol::schema::v1 as acp;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AgentOptions {
    pub model: ModelConfig,
    pub working_dir: Option<PathBuf>,
    pub mcp_servers: Vec<McpServerConfig>,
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

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "transport", rename_all = "snake_case")]
pub enum McpServerConfig {
    Stdio {
        name: String,
        command: PathBuf,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        env: Vec<(String, String)>,
    },
    Http {
        name: String,
        url: String,
        #[serde(default)]
        headers: Vec<(String, String)>,
    },
    Sse {
        name: String,
        url: String,
        #[serde(default)]
        headers: Vec<(String, String)>,
    },
}

impl McpServerConfig {
    pub(crate) fn to_acp(&self) -> acp::McpServer {
        match self {
            Self::Stdio {
                name,
                command,
                args,
                env,
            } => acp::McpServer::Stdio(
                acp::McpServerStdio::new(name.clone(), command.clone())
                    .args(args.clone())
                    .env(
                        env.iter()
                            .map(|(name, value)| acp::EnvVariable::new(name.clone(), value.clone()))
                            .collect(),
                    ),
            ),
            Self::Http { name, url, headers } => acp::McpServer::Http(
                acp::McpServerHttp::new(name.clone(), url.clone()).headers(
                    headers
                        .iter()
                        .map(|(name, value)| acp::HttpHeader::new(name.clone(), value.clone()))
                        .collect(),
                ),
            ),
            Self::Sse { name, url, headers } => acp::McpServer::Sse(
                acp::McpServerSse::new(name.clone(), url.clone()).headers(
                    headers
                        .iter()
                        .map(|(name, value)| acp::HttpHeader::new(name.clone(), value.clone()))
                        .collect(),
                ),
            ),
        }
    }

    #[cfg(any(test, feature = "testing"))]
    pub(crate) fn from_acp(server: acp::McpServer) -> Option<Self> {
        Some(match server {
            acp::McpServer::Stdio(stdio) => Self::Stdio {
                name: stdio.name,
                command: stdio.command,
                args: stdio.args,
                env: stdio
                    .env
                    .into_iter()
                    .map(|variable| (variable.name, variable.value))
                    .collect(),
            },
            acp::McpServer::Http(http) => Self::Http {
                name: http.name,
                url: http.url,
                headers: http
                    .headers
                    .into_iter()
                    .map(|header| (header.name, header.value))
                    .collect(),
            },
            acp::McpServer::Sse(sse) => Self::Sse {
                name: sse.name,
                url: sse.url,
                headers: sse
                    .headers
                    .into_iter()
                    .map(|header| (header.name, header.value))
                    .collect(),
            },
            _ => return None,
        })
    }
}
