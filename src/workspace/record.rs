use crate::chat::ChatId;
use agent_client_protocol::v1::schema::SessionId;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Component, Path, PathBuf};

const CONFIG_FILE: &str = ".wings.config";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WorkspaceError(String);

impl WorkspaceError {
    pub(crate) fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl fmt::Display for WorkspaceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for WorkspaceError {}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct WorkspaceConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub main_chat: Option<ChatId>,
}

#[derive(Debug, Clone)]
pub(crate) struct WorkspaceRecord {
    path: PathBuf,
    config: WorkspaceConfig,
}

impl WorkspaceRecord {
    pub fn root() -> Result<PathBuf, WorkspaceError> {
        let home = dirs::home_dir()
            .ok_or_else(|| WorkspaceError::new("Could not determine the home directory."))?;
        root_from_home(&home)
    }

    pub fn list() -> Result<Vec<PathBuf>, WorkspaceError> {
        let root = Self::root()?;
        Self::list_in(&root)
    }

    pub fn create(name: &str) -> Result<Self, WorkspaceError> {
        let root = Self::root()?;
        Self::create_in(&root, name)
    }

    pub fn open(path: PathBuf) -> Result<Self, WorkspaceError> {
        if !path.is_dir() {
            return Err(WorkspaceError::new(format!(
                "Workspace directory does not exist: {}",
                path.display()
            )));
        }

        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| WorkspaceError::new("Workspace has an invalid name."))?;
        validate_name(name)?;

        let config_path = path.join(CONFIG_FILE);
        let contents = fs::read_to_string(&config_path).map_err(|error| {
            WorkspaceError::new(format!(
                "Could not read workspace config {}: {error}",
                config_path.display()
            ))
        })?;
        let config = if contents.trim().is_empty() {
            WorkspaceConfig::default()
        } else {
            toml::from_str(&contents).map_err(|error| {
                WorkspaceError::new(format!(
                    "Invalid workspace config {}: {error}",
                    config_path.display()
                ))
            })?
        };

        let mut record = Self { path, config };
        record.ensure_main_chat()?;
        Ok(record)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn session_id(&self) -> Option<&SessionId> {
        self.config.session_id.as_ref()
    }

    pub(crate) fn main_chat(&self) -> Option<ChatId> {
        self.config.main_chat.clone()
    }

    pub fn set_session_id(&mut self, id: SessionId) -> Result<(), WorkspaceError> {
        let mut config = self.config.clone();
        config.session_id = Some(id);
        write_config(&self.path.join(CONFIG_FILE), &config)?;
        self.config = config;
        Ok(())
    }

    fn ensure_main_chat(&mut self) -> Result<ChatId, WorkspaceError> {
        let dir = self.path.join("conversations");
        fs::create_dir_all(&dir).map_err(|error| {
            WorkspaceError::new(format!(
                "Could not create conversations directory {}: {error}",
                dir.display()
            ))
        })?;
        if let Some(id) = self.config.main_chat.clone() {
            return Ok(id);
        }

        let id = ChatId::new();
        self.config.main_chat = Some(id);
        write_config(&self.path.join(CONFIG_FILE), &self.config)?;
        Ok(id)
    }

    fn list_in(root: &Path) -> Result<Vec<PathBuf>, WorkspaceError> {
        let entries = fs::read_dir(root).map_err(|error| {
            WorkspaceError::new(format!(
                "Could not read workspace directory {}: {error}",
                root.display()
            ))
        })?;
        let mut workspaces = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|error| {
                WorkspaceError::new(format!(
                    "Could not read workspace directory {}: {error}",
                    root.display()
                ))
            })?;
            let file_type = entry.file_type().map_err(|error| {
                WorkspaceError::new(format!(
                    "Could not inspect workspace entry {}: {error}",
                    entry.path().display()
                ))
            })?;
            let path = entry.path();
            if file_type.is_dir() && path.join(CONFIG_FILE).is_file() {
                workspaces.push(path);
            }
        }
        workspaces.sort_by(|left, right| left.file_name().cmp(&right.file_name()));
        Ok(workspaces)
    }

    fn create_in(root: &Path, name: &str) -> Result<Self, WorkspaceError> {
        validate_name(name)?;
        fs::create_dir_all(root).map_err(|error| {
            WorkspaceError::new(format!(
                "Could not create workspace directory {}: {error}",
                root.display()
            ))
        })?;
        let path = root.join(name);
        if path.exists() {
            return Err(WorkspaceError::new(format!(
                "Workspace \"{name}\" already exists."
            )));
        }
        fs::create_dir(&path).map_err(|error| {
            WorkspaceError::new(format!("Could not create workspace \"{name}\": {error}"))
        })?;

        let workspace = Self {
            path,
            config: WorkspaceConfig {
                session_id: None,
                main_chat: Some(ChatId::new()),
            },
        };
        if let Err(error) = write_config(&workspace.path.join(CONFIG_FILE), &workspace.config) {
            let _ = fs::remove_dir(&workspace.path);
            return Err(error);
        }
        Ok(workspace)
    }
}

fn root_from_home(home: &Path) -> Result<PathBuf, WorkspaceError> {
    let root = home.join(".wings").join("workspace");
    fs::create_dir_all(&root).map_err(|error| {
        WorkspaceError::new(format!(
            "Could not create workspace directory {}: {error}",
            root.display()
        ))
    })?;
    Ok(root)
}

fn validate_name(name: &str) -> Result<(), WorkspaceError> {
    if name.trim().is_empty() {
        return Err(WorkspaceError::new("Workspace name cannot be empty."));
    }
    if name != name.trim() {
        return Err(WorkspaceError::new(
            "Workspace name cannot start or end with whitespace.",
        ));
    }
    let mut components = Path::new(name).components();
    let valid = matches!(components.next(), Some(Component::Normal(_)))
        && components.next().is_none()
        && !name.contains(['/', '\\', '\0']);
    if !valid {
        return Err(WorkspaceError::new(
            "Workspace name must be a single valid directory name.",
        ));
    }
    Ok(())
}

fn write_config(path: &Path, config: &WorkspaceConfig) -> Result<(), WorkspaceError> {
    let contents = toml::to_string(config).map_err(|error| {
        WorkspaceError::new(format!("Could not encode workspace config: {error}"))
    })?;
    let temp_path = path.with_file_name(format!("{CONFIG_FILE}.tmp.{}", std::process::id()));

    let write_result = (|| -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(&temp_path)?;
        file.write_all(contents.as_bytes())?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp_path, path)
    })();

    if let Err(error) = write_result {
        let _ = fs::remove_file(&temp_path);
        return Err(WorkspaceError::new(format!(
            "Could not save workspace config {}: {error}",
            path.display()
        )));
    }
    Ok(())
}
