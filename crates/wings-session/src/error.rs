#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid session data: {0}")]
    Invalid(&'static str),
    #[error("unknown entry: {0}")]
    UnknownEntry(String),
    #[error("duplicate entry: {0}")]
    DuplicateEntry(String),
    #[error("unsupported Wings session schema: {0}")]
    UnsupportedSchema(u64),
    #[error("session I/O failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid session JSON: {0}")]
    Json(#[from] serde_json::Error),
}
