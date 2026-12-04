use std::sync::{Arc, OnceLock};
use tokio::sync::Semaphore;

use super::{Client, ConnectionState, Error, EventStream, LaunchOptions};

static PROCESS: OnceLock<Arc<Semaphore>> = OnceLock::new();

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuntimeState {
    Stopped,
    Starting,
    Ready,
    Stopping,
    Failed,
}

/// One process per host application, including across independently constructed runtimes.
/// Keep the Tokio runtime alive until stop() completes so descendants can be reaped.
#[derive(Default)]
pub struct PiRuntime {
    client: Option<Client>,
    failed: bool,
}

impl PiRuntime {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn state(&self) -> RuntimeState {
        match self.client.as_ref().map(Client::state) {
            Some(ConnectionState::Starting) => RuntimeState::Starting,
            Some(ConnectionState::Ready(_)) => RuntimeState::Ready,
            Some(ConnectionState::Closing) => RuntimeState::Stopping,
            Some(ConnectionState::Closed(_)) => RuntimeState::Failed,
            None if self.failed => RuntimeState::Failed,
            None => RuntimeState::Stopped,
        }
    }

    pub fn client(&self) -> Option<&Client> {
        self.client.as_ref()
    }

    /// Returns before protocol readiness so startup events can be consumed immediately.
    /// Spawn a consumer first, then await client().unwrap().ready().
    pub async fn start(&mut self, options: LaunchOptions) -> Result<EventStream, Error> {
        if self.client.is_some() {
            return Err(Error::Options("runtime already started; call stop first"));
        }
        for arg in &options.args {
            let arg = arg.to_string_lossy();
            let flag = arg.split('=').next().unwrap_or_default();
            if matches!(
                flag,
                "--session" | "--session-dir" | "--resume" | "--continue" | "-r" | "-c" | "--mode"
            ) {
                return Err(Error::Options(
                    "session persistence and mode overrides are not supported",
                ));
            }
        }
        let permit = PROCESS
            .get_or_init(|| Arc::new(Semaphore::new(1)))
            .clone()
            .try_acquire_owned()
            .map_err(|_| Error::Options("another Pi process is active or cleaning up"))?;
        match Client::spawn_owned(options, Some(permit)).await {
            Ok((client, events)) => {
                self.client = Some(client);
                self.failed = false;
                Ok(events)
            }
            Err(error) => {
                self.failed = true;
                Err(error)
            }
        }
    }

    /// Cancellation-safe: the client remains owned until cleanup has completed.
    /// Cloned clients cannot keep an explicitly stopped child running.
    pub async fn stop(&mut self) -> Result<(), Error> {
        let Some(client) = &self.client else {
            return Ok(());
        };
        let report = client.close().await;
        self.client = None;
        self.failed = report.reason.is_some();
        match report.reason {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
}

impl Drop for PiRuntime {
    fn drop(&mut self) {
        if let Some(client) = &self.client {
            drop(client.close());
        }
    }
}
