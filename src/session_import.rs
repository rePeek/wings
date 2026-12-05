use std::path::Path;
use wings_llm::pi::session::{Error as PiError, PiSession};
use wings_session::{Session, storage};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SessionFormat {
    Wings,
    Pi,
}

#[derive(Debug)]
pub enum Error {
    Wings(wings_session::Error),
    Pi(PiError),
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Wings(e) => e.fmt(f),
            Self::Pi(e) => e.fmt(f),
        }
    }
}
impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Wings(e) => Some(e),
            Self::Pi(e) => Some(e),
        }
    }
}
/// Pi import creates a raw message tree, not an archive or executable Context.
pub fn import(path: impl AsRef<Path>, format: SessionFormat) -> Result<Session, Error> {
    match format {
        SessionFormat::Wings => storage::load(path).map_err(Error::Wings),
        SessionFormat::Pi => PiSession::load(path)
            .and_then(PiSession::into_session)
            .map_err(Error::Pi),
    }
}
