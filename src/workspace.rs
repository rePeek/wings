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
    fn new(message: impl Into<String>) -> Self {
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
pub(crate) struct WorkspaceConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
}

#[derive(Debug, Clone)]
pub(crate) struct Workspace {
    path: PathBuf,
    config: WorkspaceConfig,
}

impl Workspace {
    pub fn root() -> Result<PathBuf, WorkspaceError> {
        let home = dirs::home_dir()
            .ok_or_else(|| WorkspaceError::new("Could not determine the home directory."))?;
        root_from_home(&home)
    }

    pub fn list() -> Result<Vec<Self>, WorkspaceError> {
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

        Ok(Self { path, config })
    }

    pub fn name(&self) -> &str {
        self.path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default()
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn session_id(&self) -> Option<&SessionId> {
        self.config.session_id.as_ref()
    }

    pub fn set_session_id(&mut self, id: SessionId) -> Result<(), WorkspaceError> {
        let config = WorkspaceConfig {
            session_id: Some(id),
        };
        write_config(&self.path.join(CONFIG_FILE), &config)?;
        self.config = config;
        Ok(())
    }

    fn list_in(root: &Path) -> Result<Vec<Self>, WorkspaceError> {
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
            if !file_type.is_dir() || !entry.path().join(CONFIG_FILE).is_file() {
                continue;
            }
            workspaces.push(Self::open(entry.path())?);
        }
        workspaces.sort_by(|left, right| left.name().cmp(right.name()));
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
            config: WorkspaceConfig::default(),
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "wings-workspace-test-{}-{}",
                std::process::id(),
                NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn root_creates_nested_workspace_directory() {
        let temp = TempDir::new();
        let root = root_from_home(&temp.0).unwrap();
        assert_eq!(root, temp.0.join(".wings").join("workspace"));
        assert!(root.is_dir());
    }

    #[test]
    fn create_makes_directory_and_empty_config() {
        let temp = TempDir::new();
        let root = temp.0.join("workspace");
        let workspace = Workspace::create_in(&root, "LLVM").unwrap();
        assert_eq!(workspace.name(), "LLVM");
        assert_eq!(workspace.path(), root.join("LLVM"));
        assert!(workspace.session_id().is_none());
        assert_eq!(
            fs::read_to_string(root.join("LLVM").join(CONFIG_FILE)).unwrap(),
            ""
        );
    }

    #[test]
    fn create_rejects_duplicate_names() {
        let temp = TempDir::new();
        let root = temp.0.join("workspace");
        Workspace::create_in(&root, "Wings").unwrap();
        let error = Workspace::create_in(&root, "Wings").unwrap_err();
        assert!(error.to_string().contains("already exists"));
    }

    #[test]
    fn create_rejects_invalid_names() {
        let temp = TempDir::new();
        let root = temp.0.join("workspace");
        for name in ["", "   ", " Wings", "Wings ", "a/b", "a\\b", ".", ".."] {
            assert!(Workspace::create_in(&root, name).is_err(), "{name:?}");
        }
    }

    #[test]
    fn open_reads_empty_config_and_persists_session_id() {
        let temp = TempDir::new();
        let root = temp.0.join("workspace");
        Workspace::create_in(&root, "Rust").unwrap();
        let path = root.join("Rust");

        let mut workspace = Workspace::open(path.clone()).unwrap();
        assert!(workspace.session_id().is_none());

        let id = SessionId::new("20261226_1");
        workspace.set_session_id(id.clone()).unwrap();
        assert_eq!(workspace.session_id(), Some(&id));
        assert_eq!(
            Workspace::open(path.clone()).unwrap().session_id(),
            Some(&id)
        );
        assert!(
            !fs::read_dir(path)
                .unwrap()
                .filter_map(Result::ok)
                .any(|entry| entry.file_name().to_string_lossy().contains(".tmp."))
        );
    }

    #[test]
    fn open_reports_corrupt_config_without_overwriting_it() {
        let temp = TempDir::new();
        let root = temp.0.join("workspace");
        let workspace = Workspace::create_in(&root, "Broken").unwrap();
        let config_path = workspace.path().join(CONFIG_FILE);
        fs::write(&config_path, "session_id = [").unwrap();

        let error = Workspace::open(workspace.path().to_path_buf()).unwrap_err();
        assert!(error.to_string().contains("Invalid workspace config"));
        assert_eq!(fs::read_to_string(config_path).unwrap(), "session_id = [");
    }

    #[test]
    fn list_scans_only_direct_configured_directories_sorted_by_name() {
        let temp = TempDir::new();
        let root = temp.0.join("workspace");
        Workspace::create_in(&root, "Rust").unwrap();
        Workspace::create_in(&root, "LLVM").unwrap();
        fs::create_dir_all(root.join("Unconfigured")).unwrap();
        fs::create_dir_all(root.join("LLVM").join("Nested")).unwrap();
        fs::write(root.join("LLVM").join("Nested").join(CONFIG_FILE), "").unwrap();
        fs::write(root.join("README.md"), "").unwrap();

        let names: Vec<_> = Workspace::list_in(&root)
            .unwrap()
            .into_iter()
            .map(|workspace| workspace.name().to_owned())
            .collect();
        assert_eq!(names, ["LLVM", "Rust"]);
    }

    #[test]
    fn list_surfaces_corrupt_workspace_config() {
        let temp = TempDir::new();
        let root = temp.0.join("workspace");
        let workspace = Workspace::create_in(&root, "Broken").unwrap();
        let config_path = workspace.path().join(CONFIG_FILE);
        fs::write(&config_path, "not = [valid").unwrap();

        assert!(Workspace::list_in(&root).is_err());
        assert_eq!(fs::read_to_string(config_path).unwrap(), "not = [valid");
    }
}
