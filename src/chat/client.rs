use crate::acp::{Connection, PendingPermission};
use crate::chat::options::AgentOptions;
use crate::chat::permission::{PermissionId, PermissionQueue};
use crate::chat::session::{
    Agent, AgentError, AgentStatus, Request, SessionEntry, SessionState, Transition, TurnResult,
};
use crate::chat::submission::Submission;
use crate::chat::transcript::Transcript;
use crate::chat::update::AgentUpdate;
use agent_client_protocol::util::MatchDispatch;
use agent_client_protocol::v1::schema::*;
use agent_client_protocol::v1::{ActiveSession, SessionMessage};
use agent_client_protocol::{Agent as AgentRole, Error, Responder};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, Weak};
use std::thread::JoinHandle;
use std::time::Duration;
use tokio::sync::{oneshot, watch};

#[derive(Clone, Debug, Default)]
pub struct Launch {
    pub goose_root: Option<PathBuf>,
    pub working_dir: Option<PathBuf>,
}

pub(crate) enum SessionCommand {
    Submit {
        submission: Submission,
        reply: oneshot::Sender<Result<TurnResult, AgentError>>,
    },
    Cancel {
        reply: oneshot::Sender<Result<(), AgentError>>,
    },
    SetConfigOption {
        id: SessionConfigId,
        value: SessionConfigOptionValue,
        reply: oneshot::Sender<Result<(), AgentError>>,
    },
    ResolvePermission {
        id: PermissionId,
        selection: Option<PermissionOptionId>,
        reply: oneshot::Sender<Result<(), AgentError>>,
    },
    Close {
        reply: oneshot::Sender<Result<(), AgentError>>,
    },
    Capabilities {
        caps: Arc<AgentCapabilities>,
        connection: Arc<Connection>,
        reply: oneshot::Sender<()>,
    },
    Release,
    Shutdown {
        reply: oneshot::Sender<()>,
    },
}

pub(crate) async fn ask_session<T>(
    commands: &async_channel::Sender<SessionCommand>,
    make: impl FnOnce(oneshot::Sender<Result<T, AgentError>>) -> SessionCommand,
) -> Result<T, AgentError> {
    let (reply, answer) = oneshot::channel();
    commands
        .send(make(reply))
        .await
        .map_err(|_| AgentError::new("the agent is gone"))?;
    answer
        .await
        .map_err(|_| AgentError::new("the agent is gone"))?
}

pub(crate) type Connect = Arc<
    dyn Fn() -> agent_client_protocol::BoxFuture<'static, Result<Connection, String>> + Send + Sync,
>;

struct SessionRecord {
    generation: u64,
    commands: async_channel::Sender<SessionCommand>,
    updates: watch::Receiver<Arc<AgentUpdate>>,
    lifetime: Weak<crate::chat::session::Lifetime>,
}

impl SessionRecord {
    fn handle(&self) -> Option<Agent> {
        Some(Agent::new(
            self.updates.borrow().agent.session_id().clone(),
            self.updates.clone(),
            self.lifetime.upgrade()?,
        ))
    }

    fn status(&self) -> AgentStatus {
        self.updates.borrow().agent.status()
    }

    fn is_alive(&self) -> bool {
        self.lifetime.strong_count() > 0
    }
}

struct Hub {
    connect: Connect,
    working_dir: PathBuf,
    connection: Option<Arc<Connection>>,
    sessions: HashMap<SessionId, SessionRecord>,
    next_generation: u64,
}

impl Hub {
    async fn ensure_connection(
        &mut self,
        requester: Option<&SessionId>,
    ) -> Result<Arc<Connection>, AgentError> {
        if let Some(connection) = &self.connection
            && connection.is_alive()
        {
            return Ok(connection.clone());
        }
        let connection = Arc::new((self.connect)().await.map_err(AgentError::new)?);
        self.connection = Some(connection.clone());
        let caps = connection.capabilities();
        let targets: Vec<_> = self
            .sessions
            .iter()
            .filter(|(id, record)| {
                Some(*id) != requester
                    && record.is_alive()
                    && record.status() != AgentStatus::Closed
            })
            .map(|(_, record)| record.commands.clone())
            .collect();
        for commands in targets {
            let (reply, done) = oneshot::channel();
            if commands
                .send(SessionCommand::Capabilities {
                    caps: caps.clone(),
                    connection: connection.clone(),
                    reply,
                })
                .await
                .is_ok()
            {
                let _ = tokio::time::timeout(Duration::from_secs(1), done).await;
            }
        }
        Ok(connection)
    }

    fn next_generation(&mut self) -> u64 {
        self.next_generation += 1;
        self.next_generation
    }
}

struct ClientInner {
    hub: tokio::sync::Mutex<Hub>,
    runtime: tokio::runtime::Handle,
    shut: async_channel::Sender<()>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl Drop for ClientInner {
    fn drop(&mut self) {
        let _ = self.shut.try_send(());
    }
}

impl ClientInner {
    async fn connection(
        self: &Arc<Self>,
        requester: Option<&SessionId>,
    ) -> Result<Arc<Connection>, AgentError> {
        self.hub.lock().await.ensure_connection(requester).await
    }
}

#[derive(Clone)]
pub struct AgentClient {
    inner: Arc<ClientInner>,
}

impl AgentClient {
    pub fn start_with(launch: Launch) -> Result<Self, AgentError> {
        let working_dir = launch
            .working_dir
            .clone()
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
        let goose_root = launch.goose_root.clone();
        let connect: Connect = Arc::new(move || {
            let goose_root = goose_root.clone();
            Box::pin(async move { Connection::open(goose_root).await })
        });
        Self::start_connect(connect, working_dir)
    }

    #[cfg(test)]
    pub(crate) fn start_with_connect(connect: Connect) -> Result<Self, AgentError> {
        Self::start_connect(
            connect,
            std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
        )
    }

    fn start_connect(connect: Connect, working_dir: PathBuf) -> Result<Self, AgentError> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .map_err(AgentError::from_any)?;
        let handle = runtime.handle().clone();
        let (shut, shut_rx) = async_channel::bounded(1);
        let inner = Arc::new(ClientInner {
            hub: tokio::sync::Mutex::new(Hub {
                connect,
                working_dir,
                connection: None,
                sessions: HashMap::new(),
                next_generation: 0,
            }),
            runtime: handle.clone(),
            shut,
            thread: Mutex::new(None),
        });
        let thread = std::thread::Builder::new()
            .name("wings".into())
            .spawn(move || {
                runtime.block_on(async {
                    let _ = shut_rx.recv().await;
                });
                runtime.shutdown_timeout(Duration::from_secs(2));
            })
            .map_err(AgentError::from_any)?;
        *inner.thread.lock().expect("client thread") = Some(thread);
        Ok(Self { inner })
    }

    #[cfg(test)]
    pub(crate) fn from_parts(runtime: tokio::runtime::Handle, connect: Connect) -> Self {
        let (shut, _) = async_channel::bounded(1);
        Self {
            inner: Arc::new(ClientInner {
                hub: tokio::sync::Mutex::new(Hub {
                    connect,
                    working_dir: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
                    connection: None,
                    sessions: HashMap::new(),
                    next_generation: 0,
                }),
                runtime,
                shut,
                thread: Mutex::new(None),
            }),
        }
    }

    #[cfg(test)]
    pub async fn create(&self) -> Result<Agent, AgentError> {
        self.create_with(AgentOptions::default()).await
    }

    pub async fn create_with(&self, options: impl Into<AgentOptions>) -> Result<Agent, AgentError> {
        let options = options.into();
        let inner = self.inner.clone();
        match self
            .inner
            .runtime
            .spawn(async move { AgentClient { inner }.create_with_inner(options).await })
            .await
        {
            Ok(result) => result,
            Err(error) => Err(AgentError::from_any(error)),
        }
    }

    async fn create_with_inner(&self, options: AgentOptions) -> Result<Agent, AgentError> {
        let working_dir = self.inner.hub.lock().await.working_dir.clone();
        let options = options.resolved(&working_dir);
        let mut hub = self.inner.hub.lock().await;
        let connection = hub.ensure_connection(None).await?;
        let request = NewSessionRequest::new(
            options
                .working_dir
                .clone()
                .unwrap_or_else(|| hub.working_dir.clone()),
        )
        .mcp_servers(options.mcp_servers.clone());
        let setup = connection
            .to()
            .build_session_from(request)
            .block_task()
            .start_session()
            .await
            .map_err(AgentError::from_any)?;
        let response = setup.response;
        let caps = connection.capabilities();
        let mut state = SessionState::created(response.session_id.clone(), options, Some(caps));
        let transition = state.activate(response.config_options.unwrap_or_default(), Vec::new());
        let generation = hub.next_generation();
        Ok(self.spawn_session(
            &mut hub,
            generation,
            SessionStart {
                state,
                session: setup.session,
                connection,
                initial: transition,
                drain_replay: false,
            },
        ))
    }

    pub async fn open(&self, session: impl Into<SessionId>) -> Result<Agent, AgentError> {
        let session = session.into();
        let inner = self.inner.clone();
        match self
            .inner
            .runtime
            .spawn(async move { AgentClient { inner }.open_inner(session).await })
            .await
        {
            Ok(result) => result,
            Err(error) => Err(AgentError::from_any(error)),
        }
    }

    async fn open_inner(&self, session: SessionId) -> Result<Agent, AgentError> {
        let mut hub = self.inner.hub.lock().await;
        if let Some(record) = hub.sessions.get(&session)
            && record.is_alive()
            && !matches!(
                record.status(),
                AgentStatus::Closed | AgentStatus::Disconnected
            )
            && let Some(handle) = record.handle()
        {
            return Ok(handle);
        }
        let connection = hub.ensure_connection(None).await?;
        if !connection.supports_load() {
            return Err(AgentError::new(
                "the backend does not advertise session loading",
            ));
        }
        let working_dir = hub.working_dir.clone();
        let setup = connection
            .to()
            .load_session(session.clone(), working_dir)
            .block_task()
            .start_session()
            .await
            .map_err(AgentError::from_any)?;
        let caps = connection.capabilities();
        let mut state = SessionState::loading(
            session.clone(),
            AgentOptions {
                working_dir: Some(hub.working_dir.clone()),
                ..AgentOptions::default()
            },
        );
        state.set_capabilities(Some(caps));
        state.begin_restore(
            setup.response.config_options.unwrap_or_default(),
            Transcript::new(),
        );
        let transition = state.finish_restore();
        let generation = hub.next_generation();
        hub.sessions.remove(&session);
        Ok(self.spawn_session(
            &mut hub,
            generation,
            SessionStart {
                state,
                session: setup.session,
                connection,
                initial: transition,
                drain_replay: true,
            },
        ))
    }

    pub async fn list_sessions(
        &self,
        request: ListSessionsRequest,
    ) -> Result<ListSessionsResponse, AgentError> {
        if request.cwd.as_ref().is_some_and(|cwd| !cwd.is_absolute()) {
            return Err(AgentError::new(
                "the session listing directory must be absolute",
            ));
        }
        let request_for_run = request.clone();
        let inner = self.inner.clone();
        match self
            .inner
            .runtime
            .spawn(async move {
                AgentClient { inner }
                    .list_sessions_inner(request_for_run)
                    .await
            })
            .await
        {
            Ok(result) => result,
            Err(error) => Err(AgentError::from_any(error)),
        }
    }

    async fn list_sessions_inner(
        &self,
        request: ListSessionsRequest,
    ) -> Result<ListSessionsResponse, AgentError> {
        let connection = {
            let mut hub = self.inner.hub.lock().await;
            hub.ensure_connection(None).await?
        };
        if !connection.supports_list() {
            return Err(AgentError::new(
                "the backend does not advertise session listing",
            ));
        }
        connection
            .to()
            .send_request(request)
            .block_task()
            .await
            .map_err(AgentError::from_any)
    }

    #[cfg(test)]
    pub async fn capabilities(&self) -> Result<AgentCapabilities, AgentError> {
        let inner = self.inner.clone();
        match self
            .inner
            .runtime
            .spawn(async move { AgentClient { inner }.capabilities_inner().await })
            .await
        {
            Ok(result) => result,
            Err(error) => Err(AgentError::from_any(error)),
        }
    }

    #[cfg(test)]
    async fn capabilities_inner(&self) -> Result<AgentCapabilities, AgentError> {
        let mut hub = self.inner.hub.lock().await;
        let connection = hub.ensure_connection(None).await?;
        Ok((*connection.capabilities()).clone())
    }

    pub async fn shutdown(&self) -> Result<(), AgentError> {
        let inner = self.inner.clone();
        let result = match self
            .inner
            .runtime
            .spawn(async move { AgentClient { inner }.shutdown_inner().await })
            .await
        {
            Ok(result) => result,
            Err(error) => Err(AgentError::from_any(error)),
        };
        if result.is_ok() {
            let _ = self.inner.shut.send(()).await;
            if let Some(thread) = self.inner.thread.lock().expect("client thread").take() {
                let _ = thread.join();
            }
        }
        result
    }

    async fn shutdown_inner(&self) -> Result<(), AgentError> {
        let mut hub = self.inner.hub.lock().await;
        let records: Vec<_> = hub.sessions.drain().map(|(_, record)| record).collect();
        for record in records {
            let (reply, done) = oneshot::channel();
            if record
                .commands
                .send(SessionCommand::Shutdown { reply })
                .await
                .is_ok()
            {
                let _ = done.await;
            }
        }
        if let Some(connection) = hub.connection.take() {
            connection.end().await;
        }
        drop(hub);
        Ok(())
    }

    fn spawn_session(&self, hub: &mut Hub, generation: u64, start: SessionStart) -> Agent {
        let SessionStart {
            state,
            session,
            connection,
            mut initial,
            drain_replay,
        } = start;
        let session_id = state.session_id().clone();
        let (commands, receiver) = async_channel::unbounded();
        let (entry, handle) = SessionEntry::new(state, generation, commands.clone());
        let initial_request = initial.request.take();
        entry.publish(initial);
        hub.sessions.insert(
            session_id,
            SessionRecord {
                generation,
                commands,
                updates: entry.updates.subscribe(),
                lifetime: entry.lifetime.clone(),
            },
        );
        let client = Arc::downgrade(&self.inner);
        tokio::spawn(async move {
            let mut task = SessionTask {
                client,
                entry,
                session,
                connection,
                commands: receiver,
                queue: PermissionQueue::new(),
                session_active: true,
            };
            task.run(initial_request, drain_replay).await;
            if let Some(client) = task.client.upgrade() {
                let mut hub = client.hub.lock().await;
                if hub
                    .sessions
                    .get(task.entry.state.session_id())
                    .is_some_and(|record| record.generation == task.entry.generation)
                {
                    hub.sessions.remove(task.entry.state.session_id());
                }
            }
        });
        handle
    }
}

struct SessionStart {
    state: SessionState,
    session: ActiveSession<'static, AgentRole>,
    connection: Arc<Connection>,
    initial: Transition,
    drain_replay: bool,
}

struct SessionTask {
    client: Weak<ClientInner>,
    entry: SessionEntry,
    session: ActiveSession<'static, AgentRole>,
    connection: Arc<Connection>,
    commands: async_channel::Receiver<SessionCommand>,
    queue: PermissionQueue,
    session_active: bool,
}

enum TaskEvent {
    Message(Box<Result<SessionMessage, Error>>),
    Command(Option<SessionCommand>),
    Terminated(Arc<Connection>),
}

impl SessionTask {
    async fn run(&mut self, mut initial: Option<Request>, mut drain_replay: bool) {
        loop {
            if drain_replay {
                drain_replay = false;
                if self.drain_replay().await.is_err() {
                    self.disconnect();
                    continue;
                }
                continue;
            }
            if let Some(request) = initial.take() {
                let (transition, _) = self.dispatch_request(request).await;
                self.apply_transition(transition).await;
                continue;
            }
            let event = if self.session_active {
                let connection = self.connection.clone();
                {
                    let read = self.session.read_update();
                    tokio::pin!(read);
                    tokio::select! {
                        message = &mut read => TaskEvent::Message(Box::new(message)),
                        command = self.commands.recv() => TaskEvent::Command(command.ok()),
                        _ = connection.terminated() => TaskEvent::Terminated(connection),
                    }
                }
            } else {
                tokio::select! {
                    command = self.commands.recv() => TaskEvent::Command(command.ok()),
                }
            };
            match event {
                TaskEvent::Message(result) => match *result {
                    Ok(SessionMessage::PromptResponse(result)) => {
                        if let Some(turn) = self.entry.state.active_turn_id() {
                            let transition = self.entry.state.finish(turn, result);
                            self.entry.publish(transition);
                        }
                    }
                    Ok(SessionMessage::Message(dispatch)) => {
                        if self.on_dispatch(dispatch).await.is_err() {
                            self.disconnect();
                        }
                    }
                    Err(_) => {
                        self.disconnect();
                    }
                    Ok(_) => {}
                },
                TaskEvent::Terminated(connection) => {
                    if Arc::ptr_eq(&self.connection, &connection) {
                        self.disconnect();
                    }
                }
                TaskEvent::Command(Some(command)) => {
                    if !self.on_command(command).await {
                        break;
                    }
                }
                TaskEvent::Command(None) => break,
            }
        }
        self.queue.cancel();
    }

    async fn apply_transition(&mut self, mut transition: Transition) -> Option<AgentError> {
        let mut failure = None;
        loop {
            let request = transition.request.take();
            self.entry.publish(transition);
            let Some(request) = request else {
                return failure;
            };
            let (next, error) = self.dispatch_request(request).await;
            if failure.is_none() {
                failure = error;
            }
            transition = next;
        }
    }

    async fn dispatch_request(&mut self, request: Request) -> (Transition, Option<AgentError>) {
        match request {
            Request::Prompt { turn, content, .. } => {
                let request = Request::Prompt {
                    session: self.entry.state.session_id().clone(),
                    turn,
                    content: content.clone(),
                };
                (
                    match self.session.send_prompt_blocks(content) {
                        Ok(()) => self.entry.state.record_prompt_handoff(&request),
                        Err(error) => self
                            .entry
                            .state
                            .on_dispatch_failure(&request, AgentError::from_any(error)),
                    },
                    None,
                )
            }
            Request::SetConfigOption {
                session,
                config_id,
                value,
            } => {
                let request = SetSessionConfigOptionRequest::new(session, config_id, value);
                match self
                    .session
                    .connection()
                    .send_request(request)
                    .block_task()
                    .await
                {
                    Ok(response) => (
                        self.entry.state.on_config_response(response.config_options),
                        None,
                    ),
                    Err(error) => {
                        let message = error.to_string();
                        let failure = AgentError::from_any(error);
                        (self.entry.state.on_config_failure(message), Some(failure))
                    }
                }
            }
            Request::Cancel { session } => {
                let request = Request::Cancel {
                    session: session.clone(),
                };
                (
                    match self
                        .session
                        .connection()
                        .send_notification(CancelNotification::new(session))
                    {
                        Ok(()) => Transition::default(),
                        Err(error) => self
                            .entry
                            .state
                            .on_dispatch_failure(&request, AgentError::from_any(error)),
                    },
                    None,
                )
            }
            Request::LoadSession { session } => (self.reload(session).await, None),
        }
    }

    async fn reload(&mut self, session: SessionId) -> Transition {
        let Some(client) = self.client.upgrade() else {
            return self
                .entry
                .state
                .abandon_load(AgentError::new("the agent runtime is gone"));
        };
        let connection = match client.connection(Some(&session)).await {
            Ok(connection) => connection,
            Err(error) => return self.entry.state.abandon_load(error),
        };
        let resume = connection.supports_resume();
        if !resume && !connection.supports_load() {
            return self.entry.state.abandon_load(AgentError::new(
                "the backend does not advertise session loading",
            ));
        }
        let working_dir = self.entry.state.working_dir().to_path_buf();
        let mcp_servers = self.entry.state.mcp_servers().to_vec();
        let (session_handle, config_options) = if resume {
            match connection
                .to()
                .resume_session_from(
                    ResumeSessionRequest::new(session.clone(), working_dir)
                        .mcp_servers(mcp_servers),
                )
                .block_task()
                .start_session()
                .await
            {
                Ok(setup) => (
                    setup.session,
                    setup.response.config_options.unwrap_or_default(),
                ),
                Err(error) => {
                    self.session_active = false;
                    return self.entry.state.abandon_load(AgentError::from_any(error));
                }
            }
        } else {
            match connection
                .to()
                .load_session_from(
                    LoadSessionRequest::new(session.clone(), working_dir).mcp_servers(mcp_servers),
                )
                .block_task()
                .start_session()
                .await
            {
                Ok(setup) => (
                    setup.session,
                    setup.response.config_options.unwrap_or_default(),
                ),
                Err(error) => {
                    self.session_active = false;
                    return self.entry.state.abandon_load(AgentError::from_any(error));
                }
            }
        };
        self.session = session_handle;
        self.connection = connection.clone();
        self.session_active = true;
        self.entry
            .state
            .set_capabilities(Some(connection.capabilities()));
        if resume {
            let transcript = self.entry.state.transcript().clone();
            self.entry.state.begin_restore(config_options, transcript);
        } else {
            self.entry
                .state
                .begin_restore(config_options, Transcript::new());
            if let Err(error) = self.drain_replay().await {
                self.session_active = false;
                return self.entry.state.abandon_load(AgentError::from_any(error));
            }
        }
        self.entry.state.finish_restore()
    }

    async fn drain_replay(&mut self) -> Result<(), Error> {
        loop {
            let next = tokio::select! {
                biased;
                message = self.session.read_update() => Some(message),
                _ = tokio::task::yield_now() => None,
            };
            let Some(message) = next else {
                return Ok(());
            };
            match message? {
                SessionMessage::Message(dispatch) => self.on_dispatch(dispatch).await?,
                SessionMessage::PromptResponse(_) => {}
                _ => {}
            }
        }
    }

    async fn on_command(&mut self, command: SessionCommand) -> bool {
        match command {
            SessionCommand::Submit { submission, reply } => {
                if let Ok(transition) = self.entry.state.submit(submission, reply) {
                    self.apply_transition(transition).await;
                }
            }
            SessionCommand::Cancel { reply } => match self.entry.state.cancel() {
                Ok(transition) => {
                    self.apply_transition(transition).await;
                    let _ = reply.send(Ok(()));
                }
                Err(error) => {
                    let _ = reply.send(Err(error));
                }
            },
            SessionCommand::SetConfigOption { id, value, reply } => {
                match self.entry.state.set_config_option(id, value) {
                    Ok(transition) => {
                        let failure = self.apply_transition(transition).await;
                        let error = failure.or_else(|| self.entry.state.error().cloned());
                        let _ = reply.send(match error {
                            Some(error) => Err(error),
                            None => Ok(()),
                        });
                    }
                    Err(error) => {
                        let _ = reply.send(Err(error));
                    }
                }
            }
            SessionCommand::ResolvePermission {
                id,
                selection,
                reply,
            } => {
                let resolved = self.queue.resolve(id, selection);
                if resolved {
                    self.sync_permission();
                    let _ = reply.send(Ok(()));
                } else {
                    let _ = reply.send(Err(AgentError::new(
                        "the permission request is not active for this session",
                    )));
                }
            }
            SessionCommand::Close { reply } => {
                let result = self.close_session().await;
                let _ = reply.send(result);
            }
            SessionCommand::Capabilities {
                caps,
                connection,
                reply,
            } => {
                if !Arc::ptr_eq(&self.connection, &connection) {
                    self.connection = connection;
                    self.session_active = false;
                }
                self.entry.state.set_capabilities(Some(caps));
                self.entry.publish(Transition::default().state_changed());
                let _ = reply.send(());
            }
            SessionCommand::Release => {
                self.queue.cancel();
                if self.entry.state.status() != AgentStatus::Closed
                    && self.entry.state.status() != AgentStatus::Loading
                    && self.connection.supports_close()
                {
                    self.session
                        .connection()
                        .send_request(CloseSessionRequest::new(
                            self.entry.state.session_id().clone(),
                        ))
                        .detach();
                }
                return false;
            }
            SessionCommand::Shutdown { reply } => {
                self.queue.cancel();
                self.entry.state.set_capabilities(None);
                let status = self.entry.state.status();
                if status != AgentStatus::Closed {
                    let error = AgentError::new("the agent runtime shut down");
                    let mut transition = if status == AgentStatus::Loading {
                        self.entry.state.abandon_load(error)
                    } else if status == AgentStatus::Disconnected {
                        self.entry.state.disconnect(None)
                    } else {
                        self.entry.state.disconnect(Some(error))
                    };
                    transition.changes.state_changed = true;
                    self.entry.publish(transition);
                } else {
                    self.entry.publish(Transition::default().state_changed());
                }
                let _ = reply.send(());
                return false;
            }
        }
        true
    }

    async fn close_session(&mut self) -> Result<(), AgentError> {
        let status = self.entry.state.status();
        if status == AgentStatus::Closed {
            return Ok(());
        }
        if !status.is_ready() {
            return Err(AgentError::new(
                "the agent must be idle before closing its session",
            ));
        }
        if status != AgentStatus::Disconnected && self.connection.supports_close() {
            self.entry.state.set_pending_close(true);
            self.entry.publish(Transition::default().state_changed());
            let request = CloseSessionRequest::new(self.entry.state.session_id().clone());
            if let Err(error) = self
                .session
                .connection()
                .send_request(request)
                .block_task()
                .await
            {
                self.entry.state.set_pending_close(false);
                self.entry.publish(Transition::default().state_changed());
                return Err(AgentError::from_any(error));
            }
        }
        self.queue.cancel();
        let transition = self.entry.state.close_local();
        self.entry.publish(transition);
        Ok(())
    }

    fn disconnect(&mut self) {
        self.session_active = false;
        self.queue.cancel();
        self.entry.state.set_capabilities(None);
        let status = self.entry.state.status();
        let transition = if status == AgentStatus::Loading {
            self.entry
                .state
                .abandon_load(AgentError::new("the connection dropped"))
        } else if matches!(status, AgentStatus::Idle | AgentStatus::Disconnected) {
            self.entry.state.set_permission(None);
            self.entry.state.disconnect(None)
        } else {
            self.entry.state.set_permission(None);
            self.entry
                .state
                .disconnect(Some(AgentError::new("the connection dropped")))
        };
        let mut transition = transition;
        transition.changes.state_changed = true;
        self.entry.publish(transition);
    }

    async fn on_dispatch(
        &mut self,
        dispatch: agent_client_protocol::v1::Dispatch,
    ) -> Result<(), Error> {
        let mut updates = Vec::new();
        let mut permission = None;
        let matcher = MatchDispatch::new(dispatch.into_raw())
            .if_notification(async |notification: SessionNotification| {
                updates.push(notification.update);
                Ok::<_, Error>(())
            })
            .await
            .if_request(
                async |request: RequestPermissionRequest,
                       responder: Responder<RequestPermissionResponse>| {
                    permission = Some((request, responder));
                    Ok::<_, Error>(())
                },
            )
            .await;
        matcher.otherwise_ignore()?;

        for update in updates {
            let transition = self.entry.state.apply(update);
            self.entry.publish(transition);
        }
        if let Some((request, responder)) = permission {
            self.queue
                .request(PendingPermission::new(request, responder));
            self.sync_permission();
        }
        Ok(())
    }

    fn sync_permission(&mut self) {
        let view = self.queue.view();
        if self.entry.state.snapshot().permission() != view.as_ref() {
            self.entry.state.set_permission(view);
            self.entry.publish(Transition::default().state_changed());
        }
    }
}
