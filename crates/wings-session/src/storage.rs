//! Versioned Wings snapshots, not Pi JSONL. No implicit autosave or directory discovery.
use crate::{Error, Session};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
};

pub const SCHEMA_VERSION: u64 = 1;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    schema_version: u64,
    session: Session,
}

struct Temporary(PathBuf);
impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Write beside the target, sync, atomically rename, then sync its directory.
/// The parent must exist. Do not save concurrently to the same path: last writer wins.
/// A directory-sync error after rename means the new snapshot is visible but its
/// crash durability is uncertain. Symlink targets are replaced, not followed.
pub fn save(path: impl AsRef<Path>, session: &Session) -> Result<(), Error> {
    session.validate()?;
    let bytes = serde_json::to_vec_pretty(&Document {
        schema_version: SCHEMA_VERSION,
        session: session.clone(),
    })?;
    let path = path.as_ref();
    let parent = path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let temporary = Temporary(parent.join(format!(".wings-session-{}.tmp", uuid::Uuid::new_v4())));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&temporary.0)?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&temporary.0, path)?;
    fs::File::open(parent)?.sync_all()?;
    Ok(())
}

pub fn load(path: impl AsRef<Path>) -> Result<Session, Error> {
    let value: serde_json::Value = serde_json::from_reader(fs::File::open(path)?)?;
    let version = value
        .get("schema_version")
        .and_then(serde_json::Value::as_u64)
        .ok_or(Error::Invalid("missing or invalid schema version"))?;
    if version != SCHEMA_VERSION {
        return Err(Error::UnsupportedSchema(version));
    }
    let document: Document = serde_json::from_value(value)?;
    Ok(document.session)
}
