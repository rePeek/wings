use agent_client_protocol::schema::v1 as acp;
use std::fmt;
use std::path::PathBuf;

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SessionId(String);

impl SessionId {
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub(crate) fn from_acp(id: &acp::SessionId) -> Self {
        Self(id.0.to_string())
    }

    #[cfg(any(test, feature = "testing"))]
    pub(crate) fn to_acp(&self) -> acp::SessionId {
        acp::SessionId::new(self.0.clone())
    }
}

impl fmt::Display for SessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<String> for SessionId {
    fn from(id: String) -> Self {
        Self(id)
    }
}

impl From<&str> for SessionId {
    fn from(id: &str) -> Self {
        Self(id.to_owned())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionInfo {
    pub session_id: SessionId,
    pub cwd: PathBuf,
    pub title: Option<String>,
    pub additional_directories: Vec<PathBuf>,
}

impl SessionInfo {
    pub fn new(session_id: SessionId, cwd: PathBuf) -> Self {
        Self {
            session_id,
            cwd,
            title: None,
            additional_directories: Vec::new(),
        }
    }

    pub(crate) fn from_acp(info: acp::SessionInfo) -> Self {
        Self {
            session_id: SessionId::from_acp(&info.session_id),
            cwd: info.cwd,
            title: info.title,
            additional_directories: info.additional_directories,
        }
    }

    #[cfg(any(test, feature = "testing"))]
    pub(crate) fn to_acp(&self) -> acp::SessionInfo {
        acp::SessionInfo::new(self.session_id.to_acp(), self.cwd.clone())
            .title(self.title.clone())
            .additional_directories(self.additional_directories.clone())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionQuery {
    pub cwd: Option<PathBuf>,
    pub cursor: Option<String>,
}

impl SessionQuery {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cwd(mut self, cwd: PathBuf) -> Self {
        self.cwd = Some(cwd);
        self
    }

    pub fn cursor(mut self, cursor: Option<String>) -> Self {
        self.cursor = cursor;
        self
    }

    pub(crate) fn to_acp(&self) -> acp::ListSessionsRequest {
        acp::ListSessionsRequest::new()
            .cwd(self.cwd.clone())
            .cursor(self.cursor.clone())
    }

    #[cfg(any(test, feature = "testing"))]
    pub(crate) fn from_acp(request: acp::ListSessionsRequest) -> Self {
        Self {
            cwd: request.cwd,
            cursor: request.cursor,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionPage {
    pub sessions: Vec<SessionInfo>,
    pub next_cursor: Option<String>,
}

impl SessionPage {
    pub(crate) fn from_acp(page: acp::ListSessionsResponse) -> Self {
        Self {
            sessions: page
                .sessions
                .into_iter()
                .map(SessionInfo::from_acp)
                .collect(),
            next_cursor: page.next_cursor,
        }
    }

    #[cfg(any(test, feature = "testing"))]
    pub(crate) fn to_acp(&self) -> acp::ListSessionsResponse {
        acp::ListSessionsResponse::new(self.sessions.iter().map(SessionInfo::to_acp).collect())
            .next_cursor(self.next_cursor.clone())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Capabilities {
    pub load_session: bool,
    pub prompt: PromptCapabilities,
    pub sessions: SessionCapabilities,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PromptCapabilities {
    pub image: bool,
    pub audio: bool,
    pub embedded_context: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SessionCapabilities {
    pub list: bool,
    pub close: bool,
}

impl Capabilities {
    pub(crate) fn from_acp(caps: &acp::AgentCapabilities) -> Self {
        Self {
            load_session: caps.load_session,
            prompt: PromptCapabilities {
                image: caps.prompt_capabilities.image,
                audio: caps.prompt_capabilities.audio,
                embedded_context: caps.prompt_capabilities.embedded_context,
            },
            sessions: SessionCapabilities {
                list: caps.session_capabilities.list.is_some(),
                close: caps.session_capabilities.close.is_some(),
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigOption {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub kind: ConfigOptionKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConfigOptionKind {
    Select {
        current: String,
        choices: Vec<ConfigChoice>,
    },
    Boolean {
        current: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigChoice {
    pub value: String,
    pub label: String,
}

impl ConfigOption {
    pub fn current_value(&self) -> Option<String> {
        match &self.kind {
            ConfigOptionKind::Select { current, .. } => Some(current.clone()),
            ConfigOptionKind::Boolean { current } => Some(current.to_string()),
        }
    }

    pub fn choices(&self) -> Vec<(String, String)> {
        match &self.kind {
            ConfigOptionKind::Select { choices, .. } => choices
                .iter()
                .map(|choice| (choice.value.clone(), choice.label.clone()))
                .collect(),
            ConfigOptionKind::Boolean { .. } => vec![
                ("true".to_owned(), "On".to_owned()),
                ("false".to_owned(), "Off".to_owned()),
            ],
        }
    }

    pub(crate) fn from_acp(option: &acp::SessionConfigOption) -> Self {
        let kind = match &option.kind {
            acp::SessionConfigKind::Select(select) => {
                let options = match &select.options {
                    acp::SessionConfigSelectOptions::Ungrouped(options) => options.clone(),
                    acp::SessionConfigSelectOptions::Grouped(groups) => groups
                        .iter()
                        .flat_map(|group| group.options.iter().cloned())
                        .collect(),
                    _ => Vec::new(),
                };
                ConfigOptionKind::Select {
                    current: select.current_value.to_string(),
                    choices: options
                        .into_iter()
                        .map(|choice| ConfigChoice {
                            value: choice.value.to_string(),
                            label: choice.name,
                        })
                        .collect(),
                }
            }
            acp::SessionConfigKind::Boolean(boolean) => ConfigOptionKind::Boolean {
                current: boolean.current_value,
            },
            _ => ConfigOptionKind::Boolean { current: false },
        };
        Self {
            id: option.id.to_string(),
            name: option.name.clone(),
            description: option.description.clone(),
            kind,
        }
    }

    #[cfg(any(test, feature = "testing"))]
    pub(crate) fn to_acp(&self) -> acp::SessionConfigOption {
        match &self.kind {
            ConfigOptionKind::Select { current, choices } => acp::SessionConfigOption::select(
                self.id.clone(),
                self.name.clone(),
                current.clone(),
                choices
                    .iter()
                    .map(|choice| {
                        acp::SessionConfigSelectOption::new(
                            choice.value.clone(),
                            choice.label.clone(),
                        )
                    })
                    .collect::<Vec<acp::SessionConfigSelectOption>>(),
            ),
            ConfigOptionKind::Boolean { current } => {
                acp::SessionConfigOption::boolean(self.id.clone(), self.name.clone(), *current)
            }
        }
        .description(self.description.clone())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Command {
    pub name: String,
    pub description: String,
    pub input_hint: Option<String>,
}

impl Command {
    pub(crate) fn from_acp(command: acp::AvailableCommand) -> Self {
        let input_hint = command.input.and_then(|input| match input {
            acp::AvailableCommandInput::Unstructured(input) => Some(input.hint),
            _ => None,
        });
        Self {
            name: command.name,
            description: command.description,
            input_hint,
        }
    }
}
