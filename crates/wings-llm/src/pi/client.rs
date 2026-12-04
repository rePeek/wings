use super::{Error, jsonl::Jsonl, protocol::*};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    ffi::OsString,
    path::PathBuf,
    process::{ExitStatus, Stdio},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::{Child, ChildStdin},
    sync::{Semaphore, mpsc, oneshot, watch},
    task::JoinHandle,
    time::{Instant, sleep_until, timeout},
};

const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);

/// Bound queued work by count, without imposing a Pi payload size policy.
#[derive(Clone, Debug)]
pub struct Limits {
    pub events: usize,
    pub requests: usize,
    pub writes: usize,
    pub stderr_bytes: usize,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            events: 128,
            requests: 128,
            writes: 32,
            stderr_bytes: 64 * 1024,
        }
    }
}
impl Limits {
    fn validate(&self) -> Result<(), Error> {
        if [self.events, self.requests, self.writes, self.stderr_bytes]
            .iter()
            .any(|&n| n == 0 || n > u32::MAX as usize || n > Semaphore::MAX_PERMITS)
        {
            return Err(Error::Options(
                "limits must be positive and fit the channel/semaphore range",
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct LaunchOptions {
    pub executable: PathBuf,
    pub cwd: PathBuf,
    /// Arguments in addition to --mode rpc. No shell command string is constructed.
    pub args: Vec<OsString>,
    pub env: Vec<(OsString, OsString)>,
    pub clear_env: bool,
    pub startup_timeout: Duration,
    pub limits: Limits,
}
impl LaunchOptions {
    pub fn new(executable: impl Into<PathBuf>, cwd: impl Into<PathBuf>) -> Self {
        Self {
            executable: executable.into(),
            cwd: cwd.into(),
            args: Vec::new(),
            env: Vec::new(),
            clear_env: false,
            startup_timeout: Duration::from_secs(15),
            limits: Limits::default(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct CloseReport {
    /// Present only when the owner observed exit before releasing the Child.
    pub status: Option<ExitStatus>,
    /// Connection failure or failure to complete graceful shutdown.
    pub reason: Option<Error>,
    pub stderr: String,
}
#[derive(Clone, Debug)]
pub enum ConnectionState {
    Starting,
    Ready(Box<SessionState>),
    Closing,
    Closed(CloseReport),
}

struct Pending {
    command: String,
    reply: oneshot::Sender<Result<Response, Error>>,
}
struct Requests {
    accepting: bool,
    pending: HashMap<String, Pending>,
}
struct Shared {
    requests: Mutex<Requests>,
    next_id: AtomicU64,
}
struct Inner {
    shared: Arc<Shared>,
    writes: mpsc::Sender<Write>,
    close: watch::Sender<bool>,
    state: watch::Receiver<ConnectionState>,
    limits: Limits,
}
impl Drop for Inner {
    fn drop(&mut self) {
        let _ = self.close.send(true);
    }
}
/// Clones share the same single process. Dropping the last clone requests close.
#[derive(Clone)]
pub struct Client {
    inner: Arc<Inner>,
}
struct Write {
    bytes: Vec<u8>,
}
/// Consume concurrently with requests: a full queue pauses stdout until drained.
pub struct EventStream {
    receiver: mpsc::Receiver<Event>,
}
impl EventStream {
    pub async fn recv(&mut self) -> Option<Event> {
        self.receiver.recv().await
    }
}
/// A direct bash request exposes its stream identity before awaiting completion.
pub struct BashRequest {
    request: PreparedRequest,
}
impl BashRequest {
    pub fn id(&self) -> &str {
        &self.request.waiting.id
    }
    pub async fn result(self) -> Result<BashResult, Error> {
        Ok(serde_json::from_value(self.request.response().await?.data)?)
    }
}
struct PreparedRequest {
    receive: oneshot::Receiver<Result<Response, Error>>,
    waiting: Waiting,
}
impl PreparedRequest {
    async fn response(self) -> Result<Response, Error> {
        let result = self.receive.await.map_err(|_| Error::Closed)?;
        drop(self.waiting);
        result
    }
}

struct Waiting {
    shared: Arc<Shared>,
    id: String,
}
impl Drop for Waiting {
    fn drop(&mut self) {
        self.shared
            .requests
            .lock()
            .unwrap()
            .pending
            .remove(&self.id);
    }
}

impl Client {
    #[cfg(test)]
    async fn spawn(options: LaunchOptions) -> Result<(Self, EventStream), Error> {
        Self::spawn_owned(options, None).await
    }

    pub(super) async fn spawn_owned(
        options: LaunchOptions,
        permit: Option<tokio::sync::OwnedSemaphorePermit>,
    ) -> Result<(Self, EventStream), Error> {
        options.limits.validate()?;
        if options.startup_timeout.is_zero() {
            return Err(Error::Options("startup timeout must be positive"));
        }
        let deadline = Instant::now() + options.startup_timeout;
        let (writes, writer_rx) = mpsc::channel(options.limits.writes);
        let (close, close_rx) = watch::channel(false);
        let (state_tx, state) = watch::channel(ConnectionState::Starting);
        let (event_tx, receiver) = mpsc::channel(options.limits.events);
        let shared = Arc::new(Shared {
            requests: Mutex::new(Requests {
                accepting: true,
                pending: HashMap::new(),
            }),
            next_id: AtomicU64::new(1),
        });
        let client = Self {
            inner: Arc::new(Inner {
                shared: shared.clone(),
                writes,
                close,
                state,
                limits: options.limits.clone(),
            }),
        };
        client.enqueue(serde_json::to_vec(&json!({"id":"0","type":"get_state"}))?)?;
        // Finish fallible local initialization before a process exists. The private
        // launcher always configures all three pipes, so extraction is infallible.
        let (mut child, tree) = launch(options.clone(), deadline).await?;
        let stdin = child.stdin.take().expect("launcher configured piped stdin");
        let stdout = child
            .stdout
            .take()
            .expect("launcher configured piped stdout");
        let stderr = child
            .stderr
            .take()
            .expect("launcher configured piped stderr");

        let (writer_control, control_rx) = watch::channel(WriterControl::Open);
        let writer_task = tokio::spawn(writer(stdin, writer_rx, control_rx));
        let tail = Arc::new(Mutex::new(Vec::new()));
        let stderr_task = tokio::spawn(drain_stderr(
            stderr,
            tail.clone(),
            options.limits.stderr_bytes,
        ));
        tokio::spawn(
            Owner {
                child,
                _permit: permit,
                tree,
                stdout: Jsonl::new(stdout),
                shared,
                state: state_tx,
                events: event_tx,
                pending_event: None,
                close: close_rx,
                writer_control,
                writer_task,
                stderr_task,
                tail,
                deadline,
            }
            .run(),
        );
        Ok((client, EventStream { receiver }))
    }
    pub fn state(&self) -> ConnectionState {
        self.inner.state.borrow().clone()
    }
    pub fn subscribe(&self) -> watch::Receiver<ConnectionState> {
        self.inner.state.clone()
    }
    pub async fn ready(&self) -> Result<SessionState, Error> {
        let mut state = self.subscribe();
        loop {
            match state.borrow_and_update().clone() {
                ConnectionState::Ready(value) => return Ok(*value),
                ConnectionState::Closed(report) => {
                    return Err(report.reason.unwrap_or(Error::NotReady));
                }
                ConnectionState::Closing => {}
                ConnectionState::Starting => {}
            }
            state.changed().await.map_err(|_| Error::Closed)?;
        }
    }
    pub async fn request(&self, command: Command) -> Result<Response, Error> {
        self.request_raw(serde_json::to_value(command)?).await
    }
    /// Escape hatch for commands not yet typed by this crate. The client owns id.
    pub async fn request_raw(&self, value: Value) -> Result<Response, Error> {
        self.prepare_request(value)?.response().await
    }
    pub fn bash(&self, command: String, exclude_from_context: bool) -> Result<BashRequest, Error> {
        Ok(BashRequest {
            request: self.prepare_request(serde_json::to_value(Command::Bash {
                command,
                exclude_from_context,
            })?)?,
        })
    }
    pub async fn abort_bash(&self) -> Result<Response, Error> {
        self.request(Command::AbortBash).await
    }
    fn prepare_request(&self, mut value: Value) -> Result<PreparedRequest, Error> {
        let name = value
            .get("type")
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty() && *name != "extension_ui_response")
            .ok_or_else(|| {
                Error::Protocol("command must have a string type; UI replies use reply()".into())
            })?
            .to_owned();
        if matches!(
            name.as_str(),
            "switch_session" | "new_session" | "fork" | "clone"
        ) {
            return Err(Error::Options(
                "Pi session replacement and history branching are not supported",
            ));
        }
        let id = self
            .inner
            .shared
            .next_id
            .fetch_add(1, Ordering::Relaxed)
            .to_string();
        value
            .as_object_mut()
            .expect("tagged command")
            .insert("id".into(), Value::String(id.clone()));
        let bytes = serde_json::to_vec(&value)?;
        let (reply, receive) = oneshot::channel();
        let waiting = Waiting {
            shared: self.inner.shared.clone(),
            id: id.clone(),
        };
        {
            let mut requests = self.inner.shared.requests.lock().unwrap();
            if !requests.accepting {
                return Err(Error::Closed);
            }
            if requests.pending.len() >= self.inner.limits.requests {
                return Err(Error::Capacity("pending requests"));
            }
            requests.pending.insert(
                id,
                Pending {
                    command: name,
                    reply,
                },
            );
            self.enqueue(bytes)?;
        }
        Ok(PreparedRequest { receive, waiting })
    }
    pub async fn get_state(&self) -> Result<SessionState, Error> {
        self.data(Command::GetState).await
    }
    pub async fn get_commands(&self) -> Result<Commands, Error> {
        self.data(Command::GetCommands).await
    }
    pub async fn get_entries(&self) -> Result<Entries, Error> {
        self.data(Command::GetEntries).await
    }
    pub async fn get_fork_messages(&self) -> Result<ForkMessages, Error> {
        self.data(Command::GetForkMessages).await
    }
    pub async fn fork(&self, entry_id: String) -> Result<ForkResult, Error> {
        self.data(Command::Fork { entry_id }).await
    }
    pub async fn clone_session(&self) -> Result<ForkResult, Error> {
        self.data(Command::Clone).await
    }
    pub async fn export_html(&self, output_path: String) -> Result<ExportResult, Error> {
        self.data(Command::ExportHtml { output_path }).await
    }
    pub async fn set_session_name(&self, name: String) -> Result<Response, Error> {
        self.request(Command::SetSessionName { name }).await
    }
    pub async fn get_available_models(&self) -> Result<Models, Error> {
        self.data(Command::GetAvailableModels).await
    }
    pub async fn set_model(&self, provider: String, model_id: String) -> Result<Model, Error> {
        self.data(Command::SetModel { provider, model_id }).await
    }
    pub async fn get_available_thinking_levels(&self) -> Result<ThinkingLevels, Error> {
        self.data(Command::GetAvailableThinkingLevels).await
    }
    pub async fn set_thinking_level(&self, level: String) -> Result<Response, Error> {
        self.request(Command::SetThinkingLevel { level }).await
    }
    pub async fn get_session_stats(&self) -> Result<SessionStats, Error> {
        self.data(Command::GetSessionStats).await
    }
    pub async fn clear_queue(&self) -> Result<ClearedQueue, Error> {
        self.data(Command::ClearQueue).await
    }
    pub async fn prompt(&self, prompt: Prompt) -> Result<InputDisposition, Error> {
        Ok(self
            .request(Command::Prompt(prompt))
            .await?
            .input_disposition())
    }
    pub async fn abort(&self) -> Result<Response, Error> {
        self.request(Command::Abort).await
    }
    pub async fn compact(&self) -> Result<Response, Error> {
        self.request(Command::Compact).await
    }
    async fn data<T: DeserializeOwned>(&self, command: Command) -> Result<T, Error> {
        Ok(serde_json::from_value(self.request(command).await?.data)?)
    }
    /// Queues a reply, without treating its extension ID as a command ID.
    pub fn reply(&self, id: &str, reply: UiReply) -> Result<(), Error> {
        let mut value = serde_json::to_value(reply)?;
        let object = value.as_object_mut().expect("reply object");
        object.insert("type".into(), "extension_ui_response".into());
        object.insert("id".into(), id.into());
        let bytes = serde_json::to_vec(&value)?;
        let requests = self.inner.shared.requests.lock().unwrap();
        if !requests.accepting {
            return Err(Error::Closed);
        }
        self.enqueue(bytes)
    }
    fn enqueue(&self, bytes: Vec<u8>) -> Result<(), Error> {
        self.inner
            .writes
            .try_send(Write { bytes })
            .map_err(|e| match e {
                mpsc::error::TrySendError::Full(_) => Error::Capacity("write queue"),
                mpsc::error::TrySendError::Closed(_) => Error::Closed,
            })
    }
    /// Idempotent; cancellation of this wait does not cancel the owner's cleanup.
    pub fn close(&self) -> impl std::future::Future<Output = CloseReport> + Send + 'static {
        self.inner.shared.requests.lock().unwrap().accepting = false;
        let _ = self.inner.close.send(true);
        let mut state = self.subscribe();
        async move {
            loop {
                if let ConnectionState::Closed(report) = state.borrow_and_update().clone() {
                    return report;
                }
                if state.changed().await.is_err() {
                    return CloseReport {
                        status: None,
                        reason: Some(Error::Closed),
                        stderr: String::new(),
                    };
                }
            }
        }
    }
}

/// Resolve with the same child PATH and working directory used by process launch.
fn resolve_executable(options: &LaunchOptions) -> Result<PathBuf, Error> {
    let paths = options
        .env
        .iter()
        .rev()
        .find(|(name, _)| name == "PATH")
        .map(|(_, value)| value.clone())
        .or_else(|| {
            (!options.clear_env)
                .then(|| std::env::var_os("PATH"))
                .flatten()
        });
    which::which_in(&options.executable, paths, &options.cwd)
        .map_err(|error| Error::Io(format!("{}: {error}", options.executable.display())))
}

async fn launch(
    options: LaunchOptions,
    deadline: Instant,
) -> Result<(Child, super::process::Tree), Error> {
    static SLOTS: OnceLock<Arc<Semaphore>> = OnceLock::new();
    let resolving = options.clone();
    let (_slot, executable) = tokio::time::timeout_at(deadline, async move {
        let slot = SLOTS
            .get_or_init(|| Arc::new(Semaphore::new(2)))
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| Error::Closed)?;
        // A timed-out blocking lookup may finish late, but can never create a Child.
        let executable = tokio::task::spawn_blocking(move || resolve_executable(&resolving))
            .await
            .map_err(|error| Error::Io(error.to_string()))??;
        Ok::<_, Error>((slot, executable))
    })
    .await
    .map_err(|_| Error::StartupTimeout)??;
    if Instant::now() >= deadline {
        return Err(Error::StartupTimeout);
    }
    let mut command = tokio::process::Command::new(executable);
    command
        .arg("--mode")
        .arg("rpc")
        .arg("--no-session")
        .args(options.args)
        .current_dir(options.cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if options.clear_env {
        command.env_clear();
    }
    command.envs(options.env);
    // Once created, return the child to its owner without another cancellation point.
    // The owner's startup deadline and close report now cover its exit.
    Ok(super::process::Tree::spawn(&mut command)?)
}

#[derive(Clone, Copy, PartialEq)]
enum WriterControl {
    Open,
    Abort,
    Closed,
}
async fn writer(
    mut stdin: ChildStdin,
    mut writes: mpsc::Receiver<Write>,
    mut control: watch::Receiver<WriterControl>,
) -> Result<(), Error> {
    loop {
        let mode = *control.borrow_and_update();
        match mode {
            WriterControl::Closed => return Ok(()),
            WriterControl::Abort => {
                // Cancels any blocked normal write, and never waits for an RPC response.
                tokio::select! {
                    biased;
                    _ = control.changed() => {},
                    result = stdin.write_all(b"{\"id\":\"close\",\"type\":\"abort\"}\n") => { result?; }
                }
                while *control.borrow_and_update() != WriterControl::Closed {
                    if control.changed().await.is_err() {
                        return Ok(());
                    }
                }
                return Ok(());
            }
            WriterControl::Open => {}
        }
        tokio::select! {
            biased;
            _ = control.changed() => {},
            item = writes.recv() => {
                let Some(item) = item else { return Ok(()); };
                tokio::select! {
                    biased;
                    _ = control.changed() => {},
                    result = async {
                        stdin.write_all(&item.bytes).await?;
                        stdin.write_all(b"\n").await?;
                        stdin.flush().await
                    } => { result?; }
                }
            }
        }
    }
}
async fn drain_stderr(
    mut stderr: tokio::process::ChildStderr,
    tail: Arc<Mutex<Vec<u8>>>,
    limit: usize,
) {
    let mut chunk = [0; 8192];
    while let Ok(n) = stderr.read(&mut chunk).await {
        if n == 0 {
            break;
        }
        let mut tail = tail.lock().unwrap();
        if n >= limit {
            tail.clear();
            tail.extend_from_slice(&chunk[n - limit..n]);
        } else {
            let remove = tail.len().saturating_add(n).saturating_sub(limit);
            tail.drain(..remove);
            tail.extend_from_slice(&chunk[..n]);
        }
    }
}

struct Owner {
    child: Child,
    tree: super::process::Tree,
    _permit: Option<tokio::sync::OwnedSemaphorePermit>,
    stdout: Jsonl<tokio::process::ChildStdout>,
    shared: Arc<Shared>,
    state: watch::Sender<ConnectionState>,
    events: mpsc::Sender<Event>,
    pending_event: Option<Event>,
    close: watch::Receiver<bool>,
    writer_control: watch::Sender<WriterControl>,
    writer_task: JoinHandle<Result<(), Error>>,
    stderr_task: JoinHandle<()>,
    tail: Arc<Mutex<Vec<u8>>>,
    deadline: Instant,
}
impl Owner {
    async fn run(mut self) {
        let mut ready = false;
        let mut status = None;
        let mut drain_deadline = None;
        let mut writer_finished = false;
        let reason = loop {
            tokio::select! {
                biased;
                _ = self.close.changed() => break Some(Error::Closed),
                _ = self.events.closed() => break Some(Error::Closed),
                _ = sleep_until(self.deadline), if !ready => break Some(Error::StartupTimeout),
                // A stalled event consumer must not prevent cleanup after child exit.
                _ = async { sleep_until(drain_deadline.unwrap_or(self.deadline)).await }, if drain_deadline.is_some() => break Some(Error::Closed),
                permit = self.events.reserve(), if self.pending_event.is_some() => {
                    match permit {
                        Ok(permit) => {
                            permit.send(self.pending_event.take().unwrap());
                            if drain_deadline.is_some() {
                                drain_deadline = Some(Instant::now() + SHUTDOWN_TIMEOUT);
                            }
                        },
                        Err(_) => break Some(Error::Closed),
                    }
                }
                line = self.stdout.next(), if self.pending_event.is_none() => {
                    match line {
                        Ok(Some(line)) => match self.dispatch(&line, &mut ready) {
                            Ok(event) => self.pending_event = event, Err(error) => break Some(error),
                        },
                        Ok(None) => break if ready { None } else { Some(Error::NotReady) },
                        Err(error) => break Some(error),
                    }
                }
                result = self.child.wait(), if status.is_none() => {
                    match result {
                        Ok(value) => {
                            status = Some(value);
                            // Drain bytes already written before exit, but do not wait forever
                            // for an extension descendant holding stdout open.
                            drain_deadline = Some(Instant::now() + SHUTDOWN_TIMEOUT);
                        }
                        Err(error) => break Some(error.into()),
                    }
                }
                result = &mut self.writer_task, if !writer_finished => {
                    writer_finished = true;
                    break Some(match result {
                        Ok(Err(error)) => error,
                        Ok(Ok(())) => Error::Closed,
                        Err(error) => Error::Io(error.to_string()),
                    });
                }
            }
        };
        let requested = *self.close.borrow();
        self.settle(reason.clone().unwrap_or(Error::Closed));
        self.state.send_replace(ConnectionState::Closing);
        let mut reason = match (reason, requested) {
            (Some(Error::Closed), true) => None,
            (reason, _) => reason,
        };
        if status.is_none() && reason.is_none() {
            let result = timeout(SHUTDOWN_TIMEOUT, async {
                if requested {
                    self.shutdown(&mut status, &mut writer_finished).await
                } else {
                    // stdout EOF on an otherwise healthy connection: observe exit.
                    status = Some(self.child.wait().await?);
                    Ok(())
                }
            })
            .await;
            reason = match result {
                Ok(Ok(())) => None,
                Ok(Err(error)) => Some(error),
                Err(_) => Some(Error::ShutdownTimeout),
            };
        }
        if reason.is_some() || status.is_none() {
            self.tree.terminate(self.child.id()).await;
            if status.is_none() {
                let _ = self.child.start_kill();
                if let Ok(Ok(exit)) = timeout(SHUTDOWN_TIMEOUT, self.child.wait()).await {
                    status = Some(exit);
                }
            }
        }
        // Tokio JoinHandle drop detaches tasks. Cancel them explicitly so their
        // pipe handles are released.
        if !writer_finished {
            self.writer_task.abort();
            let _ = (&mut self.writer_task).await;
        }
        self.stderr_task.abort();
        let _ = (&mut self.stderr_task).await;
        drop(self.child);
        drop(self.stdout);
        drop(self.events);
        let stderr = String::from_utf8_lossy(&self.tail.lock().unwrap()).into_owned();
        self.state
            .send_replace(ConnectionState::Closed(CloseReport {
                status,
                reason,
                stderr,
            }));
    }
    async fn shutdown(
        &mut self,
        status: &mut Option<ExitStatus>,
        writer_finished: &mut bool,
    ) -> Result<(), Error> {
        let _ = self.writer_control.send(WriterControl::Abort);
        let mut stdout_open = true;
        // Read final events while abort settles. The reserved response confirms
        // that Pi is idle; only then close stdin to run its session_shutdown hooks.
        while stdout_open || status.is_none() {
            tokio::select! {
                permit = self.events.reserve(), if self.pending_event.is_some() => {
                    permit.map_err(|_| Error::Closed)?.send(self.pending_event.take().unwrap());
                }
                line = self.stdout.next(), if stdout_open && self.pending_event.is_none() => {
                    if let Some(line) = line? {
                        let raw: Value = serde_json::from_slice(&line)?;
                        if raw.get("type").and_then(Value::as_str) == Some("response")
                            && raw.get("id").and_then(Value::as_str) == Some("close")
                        {
                            let response: Response = serde_json::from_value(raw)?;
                            if response.command != "abort" {
                                return Err(Error::Protocol("shutdown command mismatch".into()));
                            }
                            if !response.success {
                                return Err(rejection(&response));
                            }
                            let _ = self.writer_control.send(WriterControl::Closed);
                        } else {
                            // A late startup response must not restore Ready while closing.
                            self.pending_event = self.dispatch(&line, &mut true)?;
                        }
                    } else {
                        stdout_open = false;
                    }
                }
                result = self.child.wait(), if status.is_none() => {
                    *status = Some(result?);
                }
                result = &mut self.writer_task, if !*writer_finished => {
                    *writer_finished = true;
                    result.map_err(|error| Error::Io(error.to_string()))??;
                }
            }
        }
        Ok(())
    }
    fn settle(&self, error: Error) {
        let mut requests = self.shared.requests.lock().unwrap();
        requests.accepting = false;
        for (_, pending) in requests.pending.drain() {
            let _ = pending.reply.send(Err(error.clone()));
        }
    }
    fn dispatch(&self, line: &[u8], ready: &mut bool) -> Result<Option<Event>, Error> {
        let raw: Value = serde_json::from_slice(line)?;
        let kind = raw
            .get("type")
            .and_then(Value::as_str)
            .ok_or_else(|| Error::Protocol("missing string type".into()))?;
        if kind == "response" {
            let response: Response = serde_json::from_value(raw)?;
            if !response.success && response.error.is_none() {
                return Err(Error::Protocol("failed response has no error".into()));
            }
            if response.id.as_deref() == Some("0") && !*ready {
                if response.command != "get_state" {
                    return Err(Error::Protocol("startup command mismatch".into()));
                }
                if !response.success {
                    return Err(rejection(&response));
                }
                let state = serde_json::from_value(response.data)?;
                *ready = true;
                self.state
                    .send_replace(ConnectionState::Ready(Box::new(state)));
            } else if let Some(id) = &response.id {
                let pending = self.shared.requests.lock().unwrap().pending.remove(id);
                if let Some(pending) = pending {
                    if pending.command != response.command {
                        let error = Error::Protocol("response command mismatch".into());
                        let _ = pending.reply.send(Err(error.clone()));
                        return Err(error);
                    }
                    let result = if response.success {
                        Ok(response)
                    } else {
                        Err(rejection(&response))
                    };
                    let _ = pending.reply.send(result);
                }
            }
            return Ok(None);
        }
        let event = if kind == "extension_ui_request" {
            Event::ExtensionUi {
                request: serde_json::from_value(raw.clone())?,
                raw,
            }
        } else if kind == "bash_execution_update" {
            Event::BashExecutionUpdate {
                id: raw["id"].as_str().map(str::to_owned),
                delta: raw["delta"]
                    .as_str()
                    .ok_or_else(|| Error::Protocol("bash update missing delta".into()))?
                    .to_owned(),
                raw,
            }
        } else {
            Event::Agent {
                kind: kind.to_owned(),
                raw,
            }
        };
        Ok(Some(event))
    }
}
fn rejection(response: &Response) -> Error {
    Error::Rejected {
        command: response.command.clone(),
        message: response.error.clone().unwrap_or_default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[tokio::test]
    async fn shutdown_timeout_stops_the_rpc_child_in_a_separate_process_group() {
        use std::fs;
        use std::os::unix::fs::PermissionsExt as _;
        use std::process::Command as Process;

        let directory = tempfile::tempdir().unwrap();
        let fixture = directory.path().join("fake-pi");
        fs::write(
            &fixture,
            r#"#!/usr/bin/env bash
set -m
read -r request
sleep 20 &
printf '%s\n' '{"type":"response","id":"0","command":"get_state","success":true,"data":{"sessionId":"test","isStreaming":false,"isCompacting":false}}'
printf '{"type":"test_child","pid":%s}\n' "$!"
# Leave the close RPC unanswered while the child is active.
read -r request
wait
"#,
        )
        .unwrap();
        fs::set_permissions(&fixture, fs::Permissions::from_mode(0o700)).unwrap();
        let (client, mut events) = Client::spawn(LaunchOptions::new(fixture, directory.path()))
            .await
            .unwrap();
        client.ready().await.unwrap();
        let event = events.recv().await.unwrap();
        let pid = event.raw()["pid"].as_u64().unwrap().to_string();
        let report = client.close().await;
        assert!(matches!(report.reason, Some(Error::ShutdownTimeout)));
        assert!(report.status.is_some(), "Pi exit was not confirmed");

        let exited = timeout(Duration::from_secs(1), async {
            loop {
                let state = Process::new("ps")
                    .args(["-p", &pid, "-o", "state="])
                    .output()
                    .unwrap();
                let state = String::from_utf8_lossy(&state.stdout);
                if state.trim().is_empty() || state.trim_start().starts_with('Z') {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        if exited.is_err() {
            let _ = Process::new("kill").args(["-KILL", &pid]).status();
        }
        assert!(
            exited.is_ok(),
            "owned child outlived the RPC shutdown timeout"
        );
    }

    // Older/newer Pi replies must remain accepted without inventing execution facts.
    #[tokio::test]
    async fn prompt_returns_disposition_without_rejecting_unknown_success() {
        let shared = Arc::new(Shared {
            requests: Mutex::new(Requests {
                accepting: true,
                pending: HashMap::new(),
            }),
            next_id: AtomicU64::new(1),
        });
        let (writes, mut receive) = mpsc::channel(4);
        let (close, _) = watch::channel(false);
        let (_, state) = watch::channel(ConnectionState::Starting);
        let client = Client {
            inner: Arc::new(Inner {
                shared: shared.clone(),
                writes,
                close,
                state,
                limits: Limits::default(),
            }),
        };
        for (data, expected) in [
            (json!({"disposition":"handled"}), InputDisposition::Handled),
            (json!({"disposition":"queued"}), InputDisposition::Queued),
            (json!({"disposition":"started"}), InputDisposition::Started),
            (json!({}), InputDisposition::Unknown),
            (
                json!({"disposition":"new-behavior"}),
                InputDisposition::Unknown,
            ),
        ] {
            let sender = client.clone();
            let task =
                tokio::spawn(async move { sender.prompt(Prompt::new("fixture input")).await });
            let command: Value =
                serde_json::from_slice(&receive.recv().await.unwrap().bytes).unwrap();
            let id = command["id"].as_str().unwrap();
            let pending = shared.requests.lock().unwrap().pending.remove(id).unwrap();
            pending
                .reply
                .send(Ok(serde_json::from_value(json!({
                    "id":id,"command":"prompt","success":true,"data":data
                }))
                .unwrap()))
                .unwrap();
            assert_eq!(task.await.unwrap().unwrap(), expected);
        }
    }

    #[tokio::test]
    async fn bash_identity_is_available_before_stream_delivery_and_result_wait() {
        let shared = Arc::new(Shared {
            requests: Mutex::new(Requests {
                accepting: true,
                pending: HashMap::new(),
            }),
            next_id: AtomicU64::new(1),
        });
        let (writes, mut receive) = mpsc::channel(4);
        let (close, _) = watch::channel(false);
        let (_, state) = watch::channel(ConnectionState::Starting);
        let client = Client {
            inner: Arc::new(Inner {
                shared: shared.clone(),
                writes,
                close,
                state,
                limits: Limits::default(),
            }),
        };
        let request = client.bash("printf hello".into(), true).unwrap();
        let id = request.id().to_owned();
        let command: Value = serde_json::from_slice(&receive.recv().await.unwrap().bytes).unwrap();
        assert_eq!(
            command,
            json!({"type":"bash","id":id,"command":"printf hello","excludeFromContext":true})
        );
        let pending = shared.requests.lock().unwrap().pending.remove(&id).unwrap();
        assert_eq!(pending.command, "bash");
        pending.reply.send(Ok(serde_json::from_value(json!({"id":id,"command":"bash","success":true,"data":{"output":"hello","cancelled":false,"truncated":false}})).unwrap())).unwrap();
        let result = request.result().await.unwrap();
        assert_eq!(result.output, "hello");
        assert_eq!(result.exit_code, None);
        let dropped = client.bash("printf again".into(), false).unwrap();
        let dropped_id = dropped.id().to_owned();
        drop(dropped);
        assert!(
            !shared
                .requests
                .lock()
                .unwrap()
                .pending
                .contains_key(&dropped_id)
        );
    }
    /// Uses only fixed printf/sleep commands in a disposable repository-local fixture.
    #[tokio::test]
    #[ignore = "requires installed Pi CLI"]
    async fn installed_pi_bash_stream_abort_and_authoritative_history() {
        struct Fixture(PathBuf);
        impl Drop for Fixture {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let root = Fixture(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!(
                ".shell-test-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            )));
        std::fs::create_dir_all(root.0.join("home")).unwrap();
        let mut options = LaunchOptions::new("pi", &root.0);
        options.clear_env = true;
        options.env = vec![
            ("PATH".into(), std::env::var_os("PATH").unwrap()),
            ("HOME".into(), root.0.join("home").into_os_string()),
            (
                "PI_CODING_AGENT_DIR".into(),
                root.0.join("agent").into_os_string(),
            ),
            ("TMPDIR".into(), root.0.clone().into_os_string()),
        ];
        options.args = [
            "--offline",
            "--no-extensions",
            "--no-skills",
            "--no-prompt-templates",
            "--no-themes",
        ]
        .map(Into::into)
        .into();
        let (client, mut events) = Client::spawn(options).await.unwrap();
        client.ready().await.unwrap();
        let mut previous = None;
        for _ in 0..2 {
            let request = client
                .bash(
                    "printf 'first\\n'; sleep 0.05; printf 'last\\n'".into(),
                    true,
                )
                .unwrap();
            let id = request.id().to_owned();
            let result = request.result();
            tokio::pin!(result);
            let mut output = String::new();
            loop {
                tokio::select! {
                    result = &mut result => {
                        let result = result.unwrap();
                        assert_eq!(result.exit_code, Some(0));
                        assert_eq!(result.output, "first\nlast\n");
                        assert!(!result.cancelled);
                        break;
                    }
                    event = events.recv() => match event.unwrap() {
                        Event::BashExecutionUpdate { id: source, delta, .. } => { assert_eq!(source.as_deref(), Some(id.as_str())); output.push_str(&delta); }
                        event => assert!(!matches!(event.raw()["type"].as_str(), Some("message_start" | "message_end" | "agent_end"))),
                    }
                }
            }
            // The request response alone is sufficient: there is no agent-end dependency.
            assert!(!client.get_state().await.unwrap().is_streaming);
            let entries = client.get_entries().await.unwrap();
            let record = entries.entries.last().unwrap();
            assert_eq!(record.data["message"]["role"], "bashExecution");
            assert_eq!(record.data["message"]["excludeFromContext"], true);
            assert_eq!(record.data["message"]["output"], "first\nlast\n");
            assert_ne!(previous.as_ref(), Some(&record.id));
            previous = Some(record.id.clone());
            while let Ok(event) = events.receiver.try_recv() {
                if let Event::BashExecutionUpdate {
                    id: source, delta, ..
                } = event
                {
                    assert_eq!(source.as_deref(), Some(id.as_str()));
                    output.push_str(&delta);
                }
            }
            assert_eq!(output, "first\nlast\n");
        }
        // Drain any chunks delivered beside a response before starting another request.
        while events.receiver.try_recv().is_ok() {}
        let request = client
            .bash("printf waiting; sleep 5".into(), false)
            .unwrap();
        let id = request.id().to_owned();
        loop {
            if let Event::BashExecutionUpdate { id: source, .. } = events.recv().await.unwrap() {
                assert_eq!(source.as_deref(), Some(id.as_str()));
                break;
            }
        }
        client.abort_bash().await.unwrap();
        let result = request.result().await.unwrap();
        assert!(result.cancelled);
        assert_eq!(result.exit_code, None);
        assert_eq!(result.output, "waiting");
        assert_eq!(
            client
                .get_entries()
                .await
                .unwrap()
                .entries
                .last()
                .unwrap()
                .data["message"]["cancelled"],
            true
        );
        while events.receiver.try_recv().is_ok() {}
        client
            .enqueue(
                serde_json::to_vec(&json!({"type":"bash","command":"printf unowned"})).unwrap(),
            )
            .unwrap();
        timeout(Duration::from_secs(5), async {
            loop {
                if let Event::BashExecutionUpdate { id, delta, .. } = events.recv().await.unwrap() {
                    assert_eq!(id, None);
                    assert_eq!(delta, "unowned");
                    break;
                }
            }
        })
        .await
        .unwrap();
        assert!(matches!(client.state(), ConnectionState::Ready(_)));
        client.close().await;
    }
}
