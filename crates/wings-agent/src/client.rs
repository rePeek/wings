//! The agent service an application starts once.
//!
//! [`AgentClient`] owns the ACP connection, the agents it has created, the
//! requests that create or load their sessions, the provider catalog and the
//! permission queue. It runs on its own thread with one Tokio runtime, shared
//! with the ACP connection: every agent state is advanced there and published as
//! a snapshot, so a caller never locks and never awaits a lock.
//!
//! Callers hold handles: [`crate::Agent`], [`crate::Providers`],
//! [`crate::Permissions`] and the client's own event stream. The runtime lives
//! until the client is shut down, or until the last [`AgentClient`] is dropped.

use crate::acp::{
    Backend, BackendEvent, ConnectionEvent, PermissionId, ProviderEvent, RequestId, SessionEvent,
};
use crate::agent::{Action, Agent, AgentEntry, AgentError, AgentId, Transition};
use crate::model::ModelConfig;
use crate::permission::{PermissionQueue, Permissions};
use crate::prompt::Prompt;
use crate::provider::Providers;
use crate::transcript::Transcript;
use agent_client_protocol::schema::v1::{SessionId, SessionNotification};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;
use tokio::sync::{broadcast, oneshot};

/// A stored session as a picker shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionSummary {
    pub id: String,
    pub title: Option<String>,
}

/// What the client reports about the application's sessions rather than about
/// one agent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClientEvent {
    /// The sessions Goose has stored.
    Listed(Vec<SessionSummary>),
    /// A listing failed. The connection is unaffected.
    ListFailed(String),
}

/// The client's events. Dropping the receiver is how a subscriber stops.
pub struct ClientEventReceiver {
    events: broadcast::Receiver<ClientEvent>,
}

impl ClientEventReceiver {
    /// The next event, or `None` once the client runtime is gone.
    pub async fn recv(&mut self) -> Option<ClientEvent> {
        loop {
            match self.events.recv().await {
                Ok(event) => return Some(event),
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    }
}

/// What a handle asks the runtime to do.
pub(crate) enum ClientCommand {
    Create {
        model: ModelConfig,
        reply: oneshot::Sender<Result<Agent, AgentError>>,
    },
    Open {
        session: String,
        reply: oneshot::Sender<Result<Agent, AgentError>>,
    },
    Prompt {
        agent: AgentId,
        prompt: Prompt,
        /// Answered when the agent accepts the prompt. A prompt that cannot be
        /// delivered comes back through the agent snapshot.
        reply: oneshot::Sender<Result<(), AgentError>>,
    },
    Cancel {
        agent: AgentId,
        reply: oneshot::Sender<Result<(), AgentError>>,
    },
    SetConfigChoice {
        agent: AgentId,
        config_id: String,
        value: String,
        reply: oneshot::Sender<Result<(), AgentError>>,
    },
    ShowError {
        agent: AgentId,
        message: String,
    },
    ListSessions {
        reply: oneshot::Sender<Result<(), AgentError>>,
    },
    ResolvePermission {
        id: PermissionId,
        selection: Option<String>,
        reply: oneshot::Sender<Result<(), AgentError>>,
    },
    /// The last handle to an agent was dropped. Sent by the handle itself, so
    /// releasing an agent needs no cooperation from its owner.
    Release {
        agent: AgentId,
    },
    Shutdown {
        reply: oneshot::Sender<()>,
    },
    /// Delivers one backend event and answers when it has been handled, so a
    /// test can assert right after feeding it.
    #[cfg(any(test, feature = "testing"))]
    TestEvent {
        event: BackendEvent,
        reply: oneshot::Sender<()>,
    },
}

struct ClientInner {
    commands: async_channel::Sender<ClientCommand>,
    closed: async_channel::Receiver<()>,
    providers: Providers,
    permissions: Permissions,
    events: broadcast::Sender<ClientEvent>,
    /// The runtime the agent service runs on, so a caller without an executor
    /// can still use the async API.
    runtime: tokio::runtime::Handle,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl Drop for ClientInner {
    /// The last client is gone, so the runtime has nobody left to serve. Nothing
    /// is joined here: the thread finishes on its own, which is what makes
    /// dropping a client in the middle of a turn safe.
    fn drop(&mut self) {
        let (reply, _) = oneshot::channel();
        let _ = self.commands.try_send(ClientCommand::Shutdown { reply });
    }
}

/// The service every business shares. Cheap to clone; the runtime is one.
#[derive(Clone)]
pub struct AgentClient {
    inner: Arc<ClientInner>,
}

impl AgentClient {
    /// Starts the runtime. Nothing is spawned until the first request, so this is
    /// the only thing an application does at start-up.
    pub fn start() -> Result<Self, AgentError> {
        Self::start_with(crate::acp::Launch::default())
    }

    /// Starts the runtime with the caller's launch configuration.
    pub fn start_with(launch: crate::acp::Launch) -> Result<Self, AgentError> {
        let working_dir = launch
            .working_dir
            .clone()
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .map_err(AgentError::from_any)?;
        let handle = runtime.handle().clone();

        let (commands, mailbox) = async_channel::unbounded();
        let (backend, events) = Backend::start(&handle, launch.goose_root.clone());
        let providers = Providers::new(backend.clone());
        let queue = PermissionQueue::new();
        let permissions = queue.handle(commands.clone());
        let (events_tx, _) = broadcast::channel(32);

        let actor = AgentRuntime {
            backend,
            working_dir,
            commands: commands.clone(),
            providers: providers.clone(),
            queue,
            events: events_tx.clone(),
            agents: HashMap::new(),
            sessions: HashMap::new(),
            loading: HashMap::new(),
            dirs: HashMap::new(),
            pending: HashMap::new(),
            listing: None,
            next_agent: 0,
            next_request: 0,
        };

        let (closed_tx, closed) = async_channel::bounded(1);
        let inner = Arc::new(ClientInner {
            commands,
            closed,
            providers,
            permissions,
            events: events_tx,
            runtime: handle.clone(),
            thread: Mutex::new(None),
        });

        let thread = std::thread::Builder::new()
            .name("wings-agent".into())
            .spawn(move || {
                runtime.block_on(async move { actor.run(mailbox, events).await });
                // Never hang an application on a lingering task or child process.
                runtime.shutdown_timeout(Duration::from_secs(2));
                closed_tx.close();
            })
            .map_err(AgentError::from_any)?;
        *inner.thread.lock().expect("client thread") = Some(thread);

        Ok(Self { inner })
    }

    /// A client over channels the caller owns, for tests.
    #[cfg(any(test, feature = "testing"))]
    pub(crate) fn from_parts(
        commands: async_channel::Sender<ClientCommand>,
        providers: Providers,
        permissions: Permissions,
        events: broadcast::Sender<ClientEvent>,
        runtime: tokio::runtime::Handle,
    ) -> Self {
        let (_, closed) = async_channel::bounded(1);
        Self {
            inner: Arc::new(ClientInner {
                commands,
                closed,
                providers,
                permissions,
                events,
                runtime,
                thread: Mutex::new(None),
            }),
        }
    }

    /// Runs a future on the agent runtime and waits for it. A caller without an
    /// executor uses this; a window should spawn instead, so it never blocks the
    /// thread that draws.
    pub fn block_on<F: std::future::Future>(&self, future: F) -> F::Output {
        self.inner.runtime.block_on(future)
    }

    #[cfg(any(test, feature = "testing"))]
    pub(crate) fn commands_for_tests(&self) -> async_channel::Sender<ClientCommand> {
        self.inner.commands.clone()
    }

    /// The provider catalog. A provider entry produces a [`ModelConfig`].
    pub fn providers(&self) -> Providers {
        self.inner.providers.clone()
    }

    /// The permission queue: what is on screen and how to answer it.
    pub fn permissions(&self) -> Permissions {
        self.inner.permissions.clone()
    }

    /// Session listings and their failures.
    pub fn subscribe(&self) -> ClientEventReceiver {
        ClientEventReceiver {
            events: self.inner.events.subscribe(),
        }
    }

    /// A new agent on a model. Its session is created by the first prompt, so
    /// nothing is spawned until a business needs it.
    pub async fn create(&self, model: ModelConfig) -> Result<Agent, AgentError> {
        let (reply, answer) = oneshot::channel();
        self.inner
            .commands
            .send(ClientCommand::Create { model, reply })
            .await
            .map_err(|_| AgentError::new("the agent runtime is gone"))?;
        answer
            .await
            .map_err(|_| AgentError::new("the agent runtime is gone"))?
    }

    /// The agent for a stored session. It runs on the model and directory Goose
    /// saved with that session, and asking for it twice returns one agent.
    pub async fn open(&self, session: impl Into<String>) -> Result<Agent, AgentError> {
        let (reply, answer) = oneshot::channel();
        self.inner
            .commands
            .send(ClientCommand::Open {
                session: session.into(),
                reply,
            })
            .await
            .map_err(|_| AgentError::new("the agent runtime is gone"))?;
        answer
            .await
            .map_err(|_| AgentError::new("the agent runtime is gone"))?
    }

    /// Asks Goose for the sessions it has stored; the answer is a [`ClientEvent`].
    pub async fn list_sessions(&self) -> Result<(), AgentError> {
        let (reply, answer) = oneshot::channel();
        self.inner
            .commands
            .send(ClientCommand::ListSessions { reply })
            .await
            .map_err(|_| AgentError::new("the agent runtime is gone"))?;
        answer
            .await
            .map_err(|_| AgentError::new("the agent runtime is gone"))?
    }

    /// Stops the runtime and waits for the agent process to be gone.
    pub async fn shutdown(&self) -> Result<(), AgentError> {
        let (reply, done) = oneshot::channel();
        if self
            .inner
            .commands
            .send(ClientCommand::Shutdown { reply })
            .await
            .is_ok()
        {
            let _ = done.await;
        }
        let _ = self.inner.closed.recv().await;
        let thread = self.inner.thread.lock().expect("client thread").take();
        if let Some(thread) = thread {
            let _ = thread.join();
        }
        Ok(())
    }
}

/// A create or load request Goose has not answered yet.
struct PendingRequest {
    agent: AgentId,
    kind: PendingKind,
    /// History streamed while loading, committed only if the load succeeds.
    transcript: Transcript,
}

enum PendingKind {
    New,
    Load(String),
}

impl PendingKind {
    fn is_new(&self) -> bool {
        matches!(self, Self::New)
    }

    fn is_loading(&self, id: &str) -> bool {
        matches!(self, Self::Load(loading) if loading == id)
    }
}

/// The runtime's state. It is owned by the runtime task, never shared.
pub(crate) struct AgentRuntime {
    backend: Backend,
    working_dir: PathBuf,
    /// The mailbox, so a new agent can be given a sender by its own handles.
    commands: async_channel::Sender<ClientCommand>,
    providers: Providers,
    queue: PermissionQueue,
    events: broadcast::Sender<ClientEvent>,
    agents: HashMap<AgentId, AgentEntry>,
    /// Goose's session id for each live agent. An index, not a second copy of the
    /// agent state: at most one agent exists per stored session.
    sessions: HashMap<String, AgentId>,
    /// Sessions whose history is being loaded. A second request for the same one
    /// joins the first instead of loading it twice.
    loading: HashMap<String, AgentId>,
    /// Where each stored session works, so resuming one uses its own directory
    /// rather than whatever the application happens to be in now.
    dirs: HashMap<String, PathBuf>,
    pending: HashMap<RequestId, PendingRequest>,
    /// The listing request whose answer is still wanted.
    listing: Option<RequestId>,
    next_agent: u64,
    next_request: u64,
}

impl AgentRuntime {
    pub(crate) async fn run(
        mut self,
        mailbox: async_channel::Receiver<ClientCommand>,
        events: crate::acp::BackendEvents,
    ) {
        loop {
            tokio::select! {
                command = mailbox.recv() => match command {
                    Ok(command) => {
                        if !self.handle(command).await {
                            break;
                        }
                    }
                    Err(_) => break,
                },
                event = events.events.recv() => match event {
                    Ok(event) => self.receive(event).await,
                    // The ACP runtime is gone without saying so: treat it as a drop.
                    Err(_) => {
                        self.connection_lost(None).await;
                        break;
                    }
                },
            }
        }
        let _ = self.backend.shutdown().await;
    }

    /// Returns false when the client should stop.
    async fn handle(&mut self, command: ClientCommand) -> bool {
        match command {
            ClientCommand::Create { model, reply } => {
                let id = self.next_agent();
                let (entry, handle) = AgentEntry::new(id, model, self.commands.clone());
                self.agents.insert(id, entry);
                let _ = reply.send(Ok(handle));
            }
            ClientCommand::Open { session, reply } => {
                let agent = self.open(session).await;
                let _ = reply.send(agent);
            }
            ClientCommand::Prompt {
                agent,
                prompt,
                reply,
            } => {
                let Some(entry) = self.agents.get_mut(&agent) else {
                    let _ = reply.send(Err(AgentError::new("the agent is gone")));
                    return true;
                };
                match entry.state.prompt(prompt) {
                    Ok(transition) => {
                        let _ = reply.send(Ok(()));
                        self.advance(agent, transition).await;
                    }
                    Err(error) => {
                        let _ = reply.send(Err(error));
                    }
                }
            }
            ClientCommand::Cancel { agent, reply } => {
                let Some(entry) = self.agents.get_mut(&agent) else {
                    let _ = reply.send(Err(AgentError::new("the agent is gone")));
                    return true;
                };
                let session = entry.state.session_id().map(str::to_owned);
                match entry.state.cancel() {
                    Ok(transition) => {
                        if let Some(session) = session {
                            self.queue.cancel_for_session(&session);
                        }
                        let _ = reply.send(Ok(()));
                        self.advance(agent, transition).await;
                    }
                    Err(error) => {
                        let _ = reply.send(Err(error));
                    }
                }
            }
            ClientCommand::SetConfigChoice {
                agent,
                config_id,
                value,
                reply,
            } => {
                let Some(entry) = self.agents.get_mut(&agent) else {
                    let _ = reply.send(Err(AgentError::new("the agent is gone")));
                    return true;
                };
                match entry.state.set_config_choice(config_id, value) {
                    Ok(transition) => {
                        let _ = reply.send(Ok(()));
                        self.advance(agent, transition).await;
                    }
                    Err(error) => {
                        let _ = reply.send(Err(error));
                    }
                }
            }
            ClientCommand::ShowError { agent, message } => {
                if let Some(entry) = self.agents.get_mut(&agent) {
                    let transition = entry.state.show_error(message);
                    entry.publish(&transition);
                }
            }
            ClientCommand::ListSessions { reply } => {
                let result = self.list_sessions().await;
                let _ = reply.send(result);
            }
            ClientCommand::ResolvePermission {
                id,
                selection,
                reply,
            } => {
                self.queue.resolve(id, selection);
                let _ = reply.send(Ok(()));
            }
            ClientCommand::Release { agent } => {
                self.release(agent).await;
            }
            ClientCommand::Shutdown { reply } => {
                let _ = reply.send(());
                return false;
            }
            #[cfg(any(test, feature = "testing"))]
            ClientCommand::TestEvent { event, reply } => {
                self.receive(event).await;
                let _ = reply.send(());
            }
        }
        true
    }

    /// The agent for a stored session, loading it when it is not loaded yet.
    ///
    /// At most one agent exists per session: asking twice while the history is
    /// still loading returns the agent that is already loading it.
    async fn open(&mut self, session: String) -> Result<Agent, AgentError> {
        if let Some(agent) = self.sessions.get(&session).copied() {
            if let Some(handle) = self.agents.get(&agent).and_then(AgentEntry::handle) {
                // A session that lost its connection is loaded again so it can
                // answer; one that is still live is shown as it is.
                let transition = match self.agents.get_mut(&agent) {
                    Some(entry) => entry.state.resume(),
                    None => Transition::default(),
                };
                self.advance(agent, transition).await;
                return Ok(handle);
            }
            // The last handle was dropped while its release is still queued.
            self.release(agent).await;
        }
        if let Some(agent) = self.loading.get(&session).copied() {
            if let Some(handle) = self.agents.get(&agent).and_then(AgentEntry::handle) {
                return Ok(handle);
            }
            self.release(agent).await;
        }

        let id = self.next_agent();
        let (entry, handle) = AgentEntry::loading(id, self.commands.clone());
        self.agents.insert(id, entry);
        if let Some(entry) = self.agents.get_mut(&id) {
            entry.state.set_session_id(session.clone());
        }
        self.loading.insert(session.clone(), id);
        let transition = Transition::default().action(Action::LoadSession { session });
        self.advance(id, transition).await;
        Ok(handle)
    }

    /// Frees an agent whose last handle is gone. Its session index goes too, and
    /// the backend is asked to close the session if it supports that.
    async fn release(&mut self, agent: AgentId) {
        let Some(entry) = self.agents.remove(&agent) else {
            return;
        };
        self.loading.retain(|_, loading| *loading != agent);
        self.pending.retain(|_, pending| pending.agent != agent);
        let session = entry.state.session_id().map(str::to_owned);
        let Some(session) = session else {
            return;
        };
        if self.sessions.get(&session) != Some(&agent) {
            return;
        }
        self.sessions.remove(&session);
        self.dirs.remove(&session);
        self.queue.cancel_for_session(&session);
        // Closing is best effort: an agent that cannot close sessions simply
        // forgets this one.
        let _ = self.backend.close_session(SessionId::new(session)).await;
    }

    /// Asks Goose for its stored sessions.
    async fn list_sessions(&mut self) -> Result<(), AgentError> {
        let request = self.next_request();
        self.listing = Some(request);
        if let Err(error) = self.backend.list_sessions(request).await {
            self.listing = None;
            return Err(AgentError::new(error));
        }
        Ok(())
    }

    async fn receive(&mut self, event: BackendEvent) {
        match event {
            BackendEvent::Session(event) => self.receive_session(event).await,
            BackendEvent::Permission(permission) => {
                let permission = *permission;
                let session = permission.session().to_owned();
                if self.sessions.contains_key(&session) || self.loading.contains_key(&session) {
                    self.queue.request(permission);
                } else {
                    permission.select(None);
                }
            }
            BackendEvent::Connection(ConnectionEvent::Disconnected) => {
                self.connection_lost(None).await;
            }
            BackendEvent::Connection(ConnectionEvent::Failed(message)) => {
                self.providers.on_failed(message.clone());
                self.connection_lost(Some(message)).await;
            }
            BackendEvent::Provider(ProviderEvent::DeviceCode(code)) => {
                self.providers.on_device_code(code);
            }
        }
    }

    async fn receive_session(&mut self, event: SessionEvent) {
        match event {
            SessionEvent::Created {
                request,
                id,
                options,
            } => {
                let Some(pending) = self.take_pending(request, |kind| kind.is_new()) else {
                    return;
                };
                let session = id.to_string();
                self.sessions.insert(session.clone(), pending.agent);
                self.dirs.insert(session.clone(), self.working_dir.clone());
                let transition = match self.agents.get_mut(&pending.agent) {
                    Some(entry) => entry.state.bind(session, options),
                    None => return,
                };
                self.advance(pending.agent, transition).await;
            }
            SessionEvent::Loaded {
                request,
                id,
                options,
            } => {
                let session = id.to_string();
                let Some(pending) = self.take_pending(request, |kind| kind.is_loading(&session))
                else {
                    return;
                };
                if self.loading.get(&session) == Some(&pending.agent) {
                    self.loading.remove(&session);
                }
                self.sessions.insert(session.clone(), pending.agent);
                let transition = match self.agents.get_mut(&pending.agent) {
                    Some(entry) => entry.state.restore(session, pending.transcript, options),
                    None => return,
                };
                self.advance(pending.agent, transition).await;
            }
            SessionEvent::Update(notification) => self.apply(*notification).await,
            SessionEvent::Finished { turn, id, result } => {
                if let Some(agent) = self.sessions.get(&id.to_string()).copied() {
                    let transition = match self.agents.get_mut(&agent) {
                        Some(entry) => entry.state.finish(turn, result),
                        None => return,
                    };
                    self.advance(agent, transition).await;
                }
            }
            SessionEvent::CreateFailed { request, message } => {
                self.abandon(request, |kind| kind.is_new(), message);
            }
            SessionEvent::LoadFailed {
                request,
                id,
                message,
            } => {
                let session = id.to_string();
                self.abandon(request, |kind| kind.is_loading(&session), message);
            }
            SessionEvent::ListFailed { request, message } => {
                if self.listing != Some(request) {
                    return;
                }
                self.listing = None;
                let _ = self.events.send(ClientEvent::ListFailed(message));
            }
            SessionEvent::Listed { request, sessions } => {
                if self.listing != Some(request) {
                    return;
                }
                self.listing = None;
                let listed = sessions
                    .into_iter()
                    .map(|session| {
                        // Remember where each stored session works, so resuming
                        // it later does not use the current directory instead.
                        self.dirs
                            .insert(session.session_id.to_string(), session.cwd);
                        SessionSummary {
                            id: session.session_id.to_string(),
                            title: session.title,
                        }
                    })
                    .collect();
                let _ = self.events.send(ClientEvent::Listed(listed));
            }
            SessionEvent::ConfigOptions { id, options } => {
                if let Some(agent) = self.sessions.get(&id.to_string()).copied() {
                    let transition = match self.agents.get_mut(&agent) {
                        Some(entry) => entry.state.set_config_options(options),
                        None => return,
                    };
                    self.advance(agent, transition).await;
                }
            }
            SessionEvent::ConfigFailed { id, message } => {
                if let Some(agent) = self.sessions.get(&id.to_string()).copied() {
                    let transition = match self.agents.get_mut(&agent) {
                        Some(entry) => entry.state.config_failed(message),
                        None => return,
                    };
                    self.advance(agent, transition).await;
                }
            }
        }
    }

    /// Collects history for a session that is still loading; the current
    /// transcript keeps rendering until the load succeeds.
    async fn apply(&mut self, notification: SessionNotification) {
        let session = notification.session_id.to_string();
        if let Some(pending) = self
            .pending
            .values_mut()
            .find(|pending| pending.kind.is_loading(&session))
        {
            pending.transcript.apply(notification.update);
            return;
        }
        if let Some(agent) = self.sessions.get(&session).copied() {
            let transition = match self.agents.get_mut(&agent) {
                Some(entry) => entry.state.apply(notification.update),
                None => return,
            };
            self.advance(agent, transition).await;
        }
    }

    /// The runtime is gone: every agent loses its turn, and a prompt that never
    /// left goes back to the business that sent it.
    async fn connection_lost(&mut self, failure: Option<String>) {
        if failure.is_none() {
            self.providers.on_disconnected();
        }
        // Nothing can be approved over a connection that is gone.
        self.queue.clear();
        self.loading.clear();

        let pending: Vec<_> = self.pending.drain().map(|(_, pending)| pending).collect();
        let agents: Vec<_> = self.agents.keys().copied().collect();
        for agent in agents {
            let error = failure.clone().map(AgentError::new);
            if let Some(entry) = self.agents.get_mut(&agent) {
                let transition = entry.state.disconnect(error);
                entry.publish(&transition);
            }
        }
        for pending in pending {
            let Some(entry) = self.agents.get_mut(&pending.agent) else {
                continue;
            };
            let error = match &failure {
                Some(message) => AgentError::new(message.clone()),
                None => AgentError::new("the connection dropped"),
            };
            let transition = entry.state.abandon(error);
            entry.publish(&transition);
        }
    }

    /// Publishes what a transition produced and sends the actions after it, so a
    /// subscriber reacting to an event already sees the new state.
    async fn advance(&mut self, agent: AgentId, mut transition: Transition) {
        loop {
            if let Some(entry) = self.agents.get(&agent) {
                entry.publish(&transition);
            }
            if transition.actions.is_empty() {
                return;
            }
            let mut follow = Transition::default();
            for action in std::mem::take(&mut transition.actions) {
                let result = self.perform(agent, &action).await;
                let Some(entry) = self.agents.get_mut(&agent) else {
                    return;
                };
                match result {
                    Ok(()) => {
                        follow.merge(entry.state.action_sent(&action));
                    }
                    Err(error) => {
                        follow.merge(entry.state.send_failed(&action, error));
                    }
                }
            }
            if follow.events.is_empty() && follow.actions.is_empty() && follow.rejection.is_none() {
                return;
            }
            transition = follow;
        }
    }

    async fn perform(&mut self, agent: AgentId, action: &Action) -> Result<(), AgentError> {
        match action {
            Action::CreateSession { provider } => {
                let request = self.next_request();
                self.pending.insert(
                    request,
                    PendingRequest {
                        agent,
                        kind: PendingKind::New,
                        transcript: Transcript::new(),
                    },
                );
                let sent = self
                    .backend
                    .new_session(request, self.working_dir.clone(), provider.clone())
                    .await;
                match sent {
                    Ok(()) => Ok(()),
                    Err(error) => {
                        self.pending.remove(&request);
                        Err(AgentError::new(error))
                    }
                }
            }
            Action::LoadSession { session } => {
                // One load per session: a second request replaces the first
                // instead of streaming the same history twice.
                self.pending
                    .retain(|_, pending| !pending.kind.is_loading(session));
                let request = self.next_request();
                let dir = self
                    .dirs
                    .get(session)
                    .cloned()
                    .unwrap_or_else(|| self.working_dir.clone());
                self.pending.insert(
                    request,
                    PendingRequest {
                        agent,
                        kind: PendingKind::Load(session.clone()),
                        transcript: Transcript::new(),
                    },
                );
                let sent = self
                    .backend
                    .load_session(request, SessionId::new(session.clone()), dir)
                    .await;
                match sent {
                    Ok(()) => Ok(()),
                    Err(error) => {
                        self.pending.remove(&request);
                        Err(AgentError::new(error))
                    }
                }
            }
            Action::Prompt {
                session,
                turn,
                content,
            } => {
                let sent = self
                    .backend
                    .prompt(SessionId::new(session.clone()), *turn, content.clone())
                    .await;
                sent.map_err(AgentError::new)
            }
            Action::SetConfigOption {
                session,
                config_id,
                value,
            } => {
                let sent = self
                    .backend
                    .set_config_option(
                        SessionId::new(session.clone()),
                        config_id.clone(),
                        value.clone(),
                    )
                    .await;
                sent.map_err(AgentError::new)
            }
            Action::Cancel { session } => {
                let sent = self.backend.cancel(SessionId::new(session.clone())).await;
                sent.map_err(AgentError::new)
            }
        }
    }

    fn take_pending(
        &mut self,
        request: RequestId,
        matches: impl Fn(&PendingKind) -> bool,
    ) -> Option<PendingRequest> {
        if !self
            .pending
            .get(&request)
            .is_some_and(|pending| matches(&pending.kind))
        {
            return None;
        }
        self.pending.remove(&request)
    }

    fn abandon(
        &mut self,
        request: RequestId,
        matches: impl Fn(&PendingKind) -> bool,
        message: String,
    ) {
        let Some(pending) = self.take_pending(request, matches) else {
            return;
        };
        self.loading.retain(|_, agent| *agent != pending.agent);
        let Some(entry) = self.agents.get_mut(&pending.agent) else {
            return;
        };
        let transition = entry.state.abandon(AgentError::new(message));
        entry.publish(&transition);
    }

    fn next_agent(&mut self) -> AgentId {
        self.next_agent += 1;
        AgentId::new(self.next_agent)
    }

    fn next_request(&mut self) -> RequestId {
        self.next_request += 1;
        RequestId::new(self.next_request)
    }
}

/// A runtime with a caller-supplied backend, for tests.
#[cfg(any(test, feature = "testing"))]
impl AgentRuntime {
    pub(crate) fn for_testing(
        backend: Backend,
        commands: async_channel::Sender<ClientCommand>,
        providers: Providers,
        queue: PermissionQueue,
        events: broadcast::Sender<ClientEvent>,
    ) -> Self {
        Self {
            backend,
            working_dir: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            commands,
            providers,
            queue,
            events,
            agents: HashMap::new(),
            sessions: HashMap::new(),
            loading: HashMap::new(),
            dirs: HashMap::new(),
            pending: HashMap::new(),
            listing: None,
            next_agent: 0,
            next_request: 0,
        }
    }
}
