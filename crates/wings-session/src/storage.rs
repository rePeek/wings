//! Disk operations and native-format convenience wrappers. No implicit autosave.
use crate::{Error, Session, SessionFormat};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
};

/// Compatibility constant; schema interpretation belongs to the Wings adapter.
pub const SCHEMA_VERSION: u64 = crate::format::wings::SCHEMA_VERSION;

struct Temporary(PathBuf);
impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Save using the Wings format. The parent directory must exist.
pub fn save(path: impl AsRef<Path>, session: &Session) -> Result<(), Error> {
    let bytes = crate::format::wings::encode(session)?;
    write_atomic(path.as_ref(), &bytes)
}

pub fn load(path: impl AsRef<Path>) -> Result<Session, Error> {
    crate::import(path, SessionFormat::Wings)
}

/// Write beside the target, sync, atomically rename, then sync its directory.
/// Do not save concurrently: last writer wins. Symlink targets are replaced.
/// A directory-sync error after rename means crash durability is uncertain,
/// even though the new snapshot may already be visible.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), Error> {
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
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&temporary.0, path)?;
    fs::File::open(parent)?.sync_all()?;
    Ok(())
}
