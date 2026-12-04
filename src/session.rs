/// Stable identity within this application instance; never reused after closing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SessionId(u64);

pub(crate) struct Session {
    id: SessionId,
    name: String,
}

impl Session {
    pub(crate) fn new(sequence: u64) -> Self {
        Self {
            id: SessionId(sequence),
            name: format!("Session {sequence}"),
        }
    }

    pub(crate) fn id(&self) -> SessionId {
        self.id
    }

    pub(crate) fn name(&self) -> &str {
        &self.name
    }
}
