//! The agent service an application starts once.
//!
//! [`AgentClient`] owns the ACP connection, the agents it has created, the
//! sessions those agents are bound to, the provider catalog and the permission
//! queue. It runs on its own thread with one Tokio runtime, shared with the ACP
//! connection: every agent state is advanced there and published as a snapshot,
//! so a caller never locks and never awaits a lock.
//!
//! There is one command channel — the business one. Once a connection exists the
//! runtime sends ACP requests through the SDK's `ConnectionTo<Agent>` directly;
//! the results come back as [`Outcome`]s tagged with the agent or session they
//! belong to, so the protocol's own request ids never leave this file.
//!
//! Callers hold handles: [`crate::Agent`], [`crate::Providers`],
//! [`crate::Permissions`] and the client's own event stream. The runtime lives
//! until the client is shut down, or until the last [`AgentClient`] is dropped.

use crate::acp::{Connection, PermissionId, TurnId};
use crate::agent::{
    Agent, AgentEntry, AgentError, AgentId, AgentStatus, Request, Transition, TurnOutcome,
};
use crate::model::ModelConfig;
use crate::permission::{PermissionQueue, Permissions};
use crate::provider::Providers;
use crate::submission::Submission;
use crate::transcript::Transcript;
use agent_client_protocol::Error;
use agent_client_protocol::schema::v1::{
    AgentCapabilities, AvailableCommand, CancelNotification, CloseSessionRequest,
    ListSessionsRequest, ListSessionsResponse, LoadSessionRequest, LoadSessionResponse,
    NewSessionRequest, NewSessionResponse, PromptRequest, PromptResponse, SessionId, SessionInfo,
    SessionNotification, SessionUpdate, SetSessionConfigOptionRequest,
    SetSessionConfigOptionResponse,
};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;
use tokio::sync::{broadcast, oneshot};

/// What the client reports about the application's sessions rather than about
/// one agent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClientEvent {
    /// The sessions Goose has stored, as it reported them.
    Listed(Vec<SessionInfo>),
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

/// What a handle asks the runtime to do. This is the only command channel: once
/// connected, the runtime speaks ACP itself.
pub(crate) enum ClientCommand {
    Create {
        model: ModelConfig,
        reply: oneshot::Sender<Result<Agent, AgentError>>,
    },
    Open {
        session: SessionId,
        reply: oneshot::Sender<Result<Agent, AgentError>>,
    },
    CloseSession {
        agent: AgentId,
        reply: oneshot::Sender<Result<(), AgentError>>,
    },
    Capabilities {
        reply: oneshot::Sender<Result<Arc<AgentCapabilities>, AgentError>>,
    },
    Submit {
        agent: AgentId,
        submission: Submission,
        reply: oneshot::Sender<Result<(TurnId, oneshot::Receiver<TurnOutcome>), AgentError>>,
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
    ListSessionsPage {
        request: ListSessionsRequest,
        reply: oneshot::Sender<Result<ListSessionsResponse, AgentError>>,
    },
    ListAvailableCommands {
        reply: oneshot::Sender<Result<Vec<AvailableCommand>, AgentError>>,
    },
    /// One provider flow: Goose's own catalog and credential extension methods.
    Providers {
        action: crate::acp::ProviderAction,
        reply: oneshot::Sender<crate::acp::ProviderResult>,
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
    /// A notice the SDK would have delivered, for tests that drive the runtime
    /// without an agent process.
    #[cfg(any(test, feature = "testing"))]
    TestNotice {
        mail: Mail,
        reply: oneshot::Sender<()>,
    },
}

/// Sends one command and awaits the answer it asks for. Every reply is a
/// `Result<T, AgentError>`, and a reply that never comes means the runtime is
/// gone — the handle may have outlived it.
pub(crate) async fn ask<T>(
    commands: &async_channel::Sender<ClientCommand>,
    make: impl FnOnce(oneshot::Sender<Result<T, AgentError>>) -> ClientCommand,
) -> Result<T, AgentError> {
    let (reply, answer) = oneshot::channel();
    commands
        .send(make(reply))
        .await
        .map_err(|_| AgentError::new("the agent runtime is gone"))?;
    answer
        .await
        .map_err(|_| AgentError::new("the agent runtime is gone"))?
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
        let providers = Providers::new(commands.clone());
        let queue = PermissionQueue::new();
        let permissions = queue.handle(commands.clone());
        let (events, _) = broadcast::channel(32);

        let goose_root = launch.goose_root.clone();
        let connect: Connect = Arc::new(move |mail| {
            let goose_root = goose_root.clone();
            Box::pin(async move { Connection::open(goose_root, mail).await })
        });
        let actor = AgentRuntime {
            connect,
            working_dir,
            commands: commands.clone(),
            providers: providers.clone(),
            queue,
            events: events.clone(),
            agents: HashMap::new(),
            sessions: HashMap::new(),
            loading: HashMap::new(),
            creating: 0,
            early_commands: HashMap::new(),
            dirs: HashMap::new(),
            connection: None,
            mail: None,
            inbox: None,
            next_agent: 0,
        };

        let (closed_tx, closed) = async_channel::bounded(1);
        let inner = Arc::new(ClientInner {
            commands,
            closed,
            providers,
            permissions,
            events,
            runtime: handle.clone(),
            thread: Mutex::new(None),
        });

        let thread = std::thread::Builder::new()
            .name("wings-agent".into())
            .spawn(move || {
                runtime.block_on(actor.run(mailbox));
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
        ask(&self.inner.commands, move |reply| ClientCommand::Create {
            model,
            reply,
        })
        .await
    }

    /// The agent for a stored session. It runs on the stored model and directory.
    /// Asking for it twice returns one agent. If the handle is still loading,
    /// observe [`Agent::watch`] for `Idle` or for an error before submitting.
    pub async fn open(&self, session: impl Into<String>) -> Result<Agent, AgentError> {
        let session = SessionId::new(session.into());
        ask(&self.inner.commands, move |reply| ClientCommand::Open {
            session,
            reply,
        })
        .await
    }

    /// Asks Goose for the sessions it has stored; the answer is a [`ClientEvent`].
    pub async fn list_sessions(&self) -> Result<(), AgentError> {
        ask(&self.inner.commands, |reply| ClientCommand::ListSessions {
            reply,
        })
        .await
    }

    /// Fetches one page directly, without subscribing to client events. Pass the
    /// returned `next_cursor` unchanged to fetch another page with the same filter.
    /// Returns an error if the backend does not advertise `session/list`.
    pub async fn list_sessions_page(
        &self,
        request: ListSessionsRequest,
    ) -> Result<ListSessionsResponse, AgentError> {
        if request.cwd.as_ref().is_some_and(|cwd| !cwd.is_absolute()) {
            return Err(AgentError::new(
                "the session listing directory must be absolute",
            ));
        }
        ask(&self.inner.commands, move |reply| {
            ClientCommand::ListSessionsPage { request, reply }
        })
        .await
    }

    /// Initializes the backend without creating a session and returns its native
    /// ACP capabilities. Existing agent snapshots receive the same capabilities.
    pub async fn capabilities(&self) -> Result<Arc<AgentCapabilities>, AgentError> {
        ask(&self.inner.commands, |reply| ClientCommand::Capabilities {
            reply,
        })
        .await
    }

    /// Discovers commands for the client's working directory without creating a
    /// session. Use the agent snapshot once a session reports its own commands.
    /// A backend without Goose's discovery extension returns an empty list.
    pub async fn list_available_commands(&self) -> Result<Vec<AvailableCommand>, AgentError> {
        ask(&self.inner.commands, |reply| {
            ClientCommand::ListAvailableCommands { reply }
        })
        .await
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

/// How the runtime gets a connection: a `goose acp` process, or a test's own
/// counterpart. Nothing is spawned until something asks.
pub(crate) type Connect = Arc<
    dyn Fn(
            async_channel::Sender<Mail>,
        ) -> agent_client_protocol::BoxFuture<'static, Result<Connection, String>>
        + Send
        + Sync,
>;

/// Everything that can arrive from the agent, in one channel.
///
/// A notification and the response to a request are ordered by ACP: a turn's
/// last chunk arrives before the response that ends it. Keeping them in one
/// channel — and filling it from the SDK's ordered response callback — is what
/// preserves that order, so a transcript is complete before its turn is reported
/// finished.
pub(crate) enum Mail {
    /// Streamed content, or history while a session is being loaded.
    Session(Box<SessionNotification>),
    /// The agent wants a person to approve something.
    Permission(Box<crate::acp::PendingPermission>),
    /// Goose's provider sign-in code.
    DeviceCode(crate::acp::DeviceCode),
    /// What a request came back with.
    Outcome(Outcome),
}

/// What a request issued on the connection came back with.
///
/// The ACP responses are kept whole: the runtime reads the fields it needs from
/// the response instead of unpacking it into a second set of success/failure
/// variants.
pub(crate) enum Outcome {
    Created {
        agent: AgentId,
        result: Result<NewSessionResponse, Error>,
    },
    Loaded {
        agent: AgentId,
        session: SessionId,
        result: Result<LoadSessionResponse, Error>,
    },
    TurnFinished {
        session: SessionId,
        turn: TurnId,
        result: Result<PromptResponse, Error>,
    },
    Options {
        session: SessionId,
        result: Result<SetSessionConfigOptionResponse, Error>,
    },
    Listed {
        result: Result<ListSessionsResponse, Error>,
        reply: Option<oneshot::Sender<Result<ListSessionsResponse, AgentError>>>,
    },
}

/// A session whose history is still being streamed, and the transcript the stream
/// is collected into.
struct Loading {
    /// The agent that asked for this history, if it still exists.
    agent: Option<AgentId>,
    /// The agent waiting to load the same session once this load ends.
    waiting: Option<AgentId>,
    transcript: Transcript,
    available_commands: Vec<AvailableCommand>,
}

/// The runtime's state. It is owned by the runtime task, never shared.
pub(crate) struct AgentRuntime {
    connect: Connect,
    working_dir: PathBuf,
    /// The mailbox, so a new agent can be given a sender by its own handles.
    commands: async_channel::Sender<ClientCommand>,
    providers: Providers,
    queue: PermissionQueue,
    events: broadcast::Sender<ClientEvent>,
    agents: HashMap<AgentId, AgentEntry>,
    /// Goose's session id for each live agent. An index, not a second copy of the
    /// agent state: at most one agent exists per stored session.
    sessions: HashMap<SessionId, AgentId>,
    /// Sessions whose history is being loaded. A second request for the same one
    /// joins the first instead of loading it twice.
    loading: HashMap<SessionId, Loading>,
    creating: usize,
    /// A new session's id is only known once its create response arrives.
    early_commands: HashMap<SessionId, Vec<AvailableCommand>>,
    /// Where each stored session works, so resuming one uses its own directory
    /// rather than whatever the application happens to be in now.
    dirs: HashMap<SessionId, PathBuf>,
    /// Both ends of the conversation with the agent, once something needs one.
    connection: Option<Connection>,
    /// The live connection's mailbox: one channel per connection, so a message
    /// from a connection that was replaced cannot be read by the one after it.
    mail: Option<async_channel::Sender<Mail>>,
    inbox: Option<async_channel::Receiver<Mail>>,
    next_agent: u64,
}

enum DispatchError {
    /// This dispatch did not hand a new prompt to the SDK.
    NotSent(AgentError),
    PromptUnobservable(AgentError),
}

impl From<AgentError> for DispatchError {
    fn from(error: AgentError) -> Self {
        Self::NotSent(error)
    }
}

impl AgentRuntime {
    pub(crate) async fn run(mut self, mailbox: async_channel::Receiver<ClientCommand>) {
        loop {
            // One channel per connection carries both the notifications and the
            // responses, so a turn's last chunk and the response that ends it keep
            // the order the SDK delivered them in. A channel that belonged to a
            // connection this runtime has replaced has no reader, which is what
            // keeps its late messages from touching the new one.
            let inbox = self.inbox.clone();
            // A handle to the live connection, so the `select!` below can await its
            // end without borrowing the runtime's own state.
            let closing = self.connection.as_ref().map(Connection::closing);
            tokio::select! {
                command = mailbox.recv() => match command {
                    Ok(command) => {
                        if !self.handle(command).await {
                            return;
                        }
                    }
                    Err(_) => break,
                },
                mail = recv(inbox) => match mail {
                    Some(mail) => self.on_mail(mail).await,
                    None => break,
                },
                _ = closed(closing) => {
                    // What the connection already delivered still counts: let its
                    // task finish, then read everything it queued before deciding
                    // the connection is lost. A turn answered just before the pipe
                    // closed is finished, not interrupted.
                    self.settle_connection().await;
                    self.connection_lost(None, false);
                }
            }
        }

        self.shutdown().await;
    }

    async fn shutdown(&mut self) {
        self.commands.close();
        self.settle_connection().await;
        self.connection_lost(None, true);
    }

    /// Returns false when the client should stop.
    async fn handle(&mut self, command: ClientCommand) -> bool {
        match command {
            ClientCommand::Shutdown { reply } => {
                self.shutdown().await;
                let _ = reply.send(());
                return false;
            }
            ClientCommand::Create { model, reply } => {
                let id = self.next_agent();
                let (mut entry, handle) = AgentEntry::new(id, model, self.commands.clone());
                if let Some(connection) = &self.connection {
                    entry
                        .state
                        .set_capabilities(Some(connection.capabilities()));
                    entry.publish(Transition::default());
                }
                self.agents.insert(id, entry);
                let _ = reply.send(Ok(handle));
            }
            ClientCommand::Release { agent } => self.release(agent).await,
            ClientCommand::CloseSession { agent, reply } => {
                let _ = reply.send(self.unbind_session(agent));
            }
            ClientCommand::Capabilities { reply } => {
                let result = self
                    .connected()
                    .await
                    .map(|()| self.connection.as_ref().expect("connected").capabilities());
                let _ = reply.send(result);
            }
            ClientCommand::ShowError { agent, message } => {
                if let Some(entry) = self.agents.get_mut(&agent) {
                    let transition = entry.state.show_error(message);
                    entry.publish(transition);
                }
            }
            ClientCommand::ResolvePermission {
                id,
                selection,
                reply,
            } => {
                self.queue.resolve(id, selection);
                let _ = reply.send(Ok(()));
            }
            ClientCommand::ListSessions { reply } => {
                if let Err(error) = self.connected().await {
                    let _ = reply.send(Err(error));
                    return true;
                }
                let Some(live) = self.connection.as_ref() else {
                    let _ = reply.send(Err(AgentError::new("the connection is gone")));
                    return true;
                };
                let supported = live.supports_list();
                let to = live.to().clone();
                let Some(mail) = self.mail.clone() else {
                    let _ = reply.send(Err(AgentError::new("the connection is gone")));
                    return true;
                };
                let sent = supported.then(|| to.send_request(ListSessionsRequest::new()));
                let registered =
                    Self::await_outcome::<ListSessionsResponse>(sent, mail.clone(), |result| {
                        Outcome::Listed {
                            result,
                            reply: None,
                        }
                    });
                if registered.is_err() {
                    // Nothing can be delivered any more; the connection is going.
                    let _ = reply.send(Err(AgentError::new("the connection is gone")));
                    return true;
                }
                let _ = reply.send(Ok(()));
            }
            ClientCommand::ListSessionsPage { request, reply } => {
                if let Err(error) = self.connected().await {
                    let _ = reply.send(Err(error));
                    return true;
                }
                let live = self.connection.as_ref().expect("connected");
                if !live.supports_list() {
                    let _ = reply.send(Err(AgentError::new(
                        "the backend does not advertise session listing",
                    )));
                    return true;
                }
                let mail = self.mail.clone().expect("connected mailbox");
                let sent = live.to().send_request(request);
                let _ = Self::await_outcome(Some(sent), mail, |result| Outcome::Listed {
                    result,
                    reply: Some(reply),
                });
            }
            ClientCommand::ListAvailableCommands { reply } => {
                if let Err(error) = self.connected().await {
                    let _ = reply.send(Err(error));
                    return true;
                }
                let Some(live) = self.connection.as_ref() else {
                    let _ = reply.send(Err(AgentError::new("the connection is gone")));
                    return true;
                };
                let to = live.to().clone();
                let cwd = self.working_dir.clone();
                tokio::spawn(async move {
                    let result = crate::acp::list_available_commands(&to, cwd)
                        .await
                        .map_err(AgentError::from_any);
                    let _ = reply.send(result);
                });
            }
            ClientCommand::Providers { action, reply } => {
                if let Err(error) = self.connected().await {
                    let _ = reply.send(Err(error.message().to_owned()));
                    return true;
                }
                let Some(live) = self.connection.as_ref() else {
                    let _ = reply.send(Err("the connection is gone".to_owned()));
                    return true;
                };
                let to = live.to().clone();
                tokio::spawn(async move {
                    let _ = reply.send(crate::acp::apply_providers(&to, action).await);
                });
            }
            ClientCommand::Open { session, reply } => match self.connected().await {
                Ok(()) => {
                    let agent = self.open(session).await;
                    let _ = reply.send(agent);
                }
                Err(error) => {
                    let _ = reply.send(Err(error));
                }
            },
            ClientCommand::Submit {
                agent,
                submission,
                reply,
            } => {
                if let Err(error) = self.connected().await {
                    let _ = reply.send(Err(error));
                    return true;
                }
                let Some(entry) = self.agents.get_mut(&agent) else {
                    let _ = reply.send(Err(AgentError::new("the agent is gone")));
                    return true;
                };
                match entry.state.submit(submission) {
                    Ok((turn, outcome, transition)) => {
                        let _ = reply.send(Ok((turn, outcome)));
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
                let session = entry.state.session_id().cloned();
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
                if let Err(error) = self.connected().await {
                    let _ = reply.send(Err(error));
                    return true;
                }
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
            #[cfg(any(test, feature = "testing"))]
            ClientCommand::TestNotice { mail: item, reply } => {
                self.on_mail(item).await;
                let _ = reply.send(());
            }
        }
        true
    }

    /// Opens a connection if this runtime has none. Nothing is spawned until
    /// something needs the agent, which is what makes start-up immediate.
    async fn connected(&mut self) -> Result<(), AgentError> {
        if self.connection.is_some() {
            return Ok(());
        }
        let (mail, inbox) = async_channel::unbounded::<Mail>();
        match (self.connect)(mail.clone()).await {
            Ok(connection) => {
                let capabilities = connection.capabilities();
                for entry in self.agents.values_mut() {
                    entry.state.set_capabilities(Some(capabilities.clone()));
                    entry.publish(Transition::default());
                }
                self.connection = Some(connection);
                self.mail = Some(mail);
                self.inbox = Some(inbox);
                Ok(())
            }
            Err(error) => {
                self.providers.on_failed(Some(error.clone()));
                let error = AgentError::new(error);
                self.connection_lost(Some(error.clone()), false);
                Err(error)
            }
        }
    }

    /// The agent for a stored session, loading it when it is not loaded yet.
    ///
    /// At most one agent exists per session, and at most one load is in flight:
    /// a second caller joins the load that is running, and a caller whose
    /// predecessor was released waits for that load to end instead of starting a
    /// second stream into the same session.
    async fn open(&mut self, session: SessionId) -> Result<Agent, AgentError> {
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
        if let Some(loading) = self.loading.get(&session) {
            for agent in [loading.waiting, loading.agent].into_iter().flatten() {
                if let Some(handle) = self.agents.get(&agent).and_then(AgentEntry::handle) {
                    return Ok(handle);
                }
            }
        }
        let id = self.next_agent();
        let (mut entry, handle) = AgentEntry::loading(id, self.commands.clone());
        entry.state.set_session_id(session.clone());
        entry
            .state
            .set_capabilities(self.connection.as_ref().map(Connection::capabilities));
        entry.publish(Transition::default());
        self.agents.insert(id, entry);
        // A load that is still running cannot be replaced: its history is still
        // arriving, and it belongs to the session, not to the agent that asked
        // for it. This one starts when that load ends.
        if let Some(loading) = self.loading.get_mut(&session) {
            loading.waiting = Some(id);
            return Ok(handle);
        }
        self.loading.insert(
            session.clone(),
            Loading {
                agent: Some(id),
                waiting: None,
                transcript: Transcript::new(),
                available_commands: Vec::new(),
            },
        );
        let transition = Transition::default().request(Request::LoadSession { session });
        self.advance(id, transition).await;
        Ok(handle)
    }

    /// Frees an agent whose last handle is gone. Its session index goes too, and
    /// the agent is asked to close the session if it supports that.
    async fn release(&mut self, agent: AgentId) {
        let Some(entry) = self.agents.remove(&agent) else {
            return;
        };
        let session = entry.state.session_id().cloned();
        let Some(session) = session else {
            return;
        };
        if self.sessions.get(&session) != Some(&agent) {
            return;
        }
        self.sessions.remove(&session);
        self.queue.cancel_for_session(&session);
        if entry.state.status() != AgentStatus::Loading {
            self.close_session(session);
        }
    }

    fn unbind_session(&mut self, agent: AgentId) -> Result<(), AgentError> {
        let entry = self
            .agents
            .get_mut(&agent)
            .ok_or_else(|| AgentError::new("the agent is gone"))?;
        let status = entry.state.status();
        if !status.is_ready() {
            return Err(AgentError::new(
                "the agent must be idle before closing its session",
            ));
        }
        let Some(session) = entry.state.session_id().cloned() else {
            return Ok(());
        };
        let transition = entry.state.unbind();
        entry.publish(transition);
        if self.sessions.get(&session) == Some(&agent) {
            self.sessions.remove(&session);
            self.queue.cancel_for_session(&session);
            self.close_session(session);
        }
        Ok(())
    }

    /// Collects history for a session that is still loading; the current
    /// transcript keeps rendering until the load succeeds.
    async fn apply(&mut self, notification: SessionNotification) {
        let session = notification.session_id.clone();
        if let Some(loading) = self.loading.get_mut(&session) {
            match notification.update {
                SessionUpdate::AvailableCommandsUpdate(update) => {
                    loading.available_commands = update.available_commands;
                }
                update => {
                    loading.transcript.apply(update);
                }
            }
            return;
        }
        if let Some(agent) = self.sessions.get(&session).copied() {
            let transition = match self.agents.get_mut(&agent) {
                Some(entry) => entry.state.apply(notification.update),
                None => return,
            };
            self.advance(agent, transition).await;
        } else if self.creating != 0
            && let SessionUpdate::AvailableCommandsUpdate(update) = notification.update
        {
            self.early_commands
                .insert(session, update.available_commands);
        }
    }

    /// One message from the live connection, in the order the SDK delivered it.
    async fn on_mail(&mut self, mail: Mail) {
        match mail {
            Mail::Session(notification) => self.apply(*notification).await,
            Mail::Permission(permission) => {
                let permission = *permission;
                let session = permission.session().clone();
                if self.sessions.contains_key(&session) || self.loading.contains_key(&session) {
                    self.queue.request(permission);
                } else {
                    permission.select(None);
                }
            }
            Mail::DeviceCode(code) => self.providers.on_device_code(code),
            Mail::Outcome(outcome) => self.on_outcome(outcome).await,
        }
    }

    async fn on_outcome(&mut self, outcome: Outcome) {
        match outcome {
            Outcome::Created { agent, result } => {
                self.creating -= 1;
                let commands = result
                    .as_ref()
                    .ok()
                    .and_then(|response| self.early_commands.remove(&response.session_id));
                if self.creating == 0 {
                    self.early_commands.clear();
                }
                // The agent may have been released while its session was being
                // made: the session it asked for is then nobody's, so it is
                // closed rather than left behind as an index entry.
                if !self.agents.contains_key(&agent) {
                    if let Ok(response) = result {
                        self.close_session(response.session_id);
                    }
                    return;
                }
                match result {
                    Ok(response) => {
                        let session = response.session_id;
                        self.sessions.insert(session.clone(), agent);
                        self.dirs.insert(session.clone(), self.working_dir.clone());
                        let transition = self.agents.get_mut(&agent).map(|entry| {
                            entry
                                .state
                                .replace_available_commands(commands.unwrap_or_default());
                            entry
                                .state
                                .bind(session, response.config_options.unwrap_or_default())
                        });
                        if let Some(transition) = transition {
                            self.advance(agent, transition).await;
                        }
                    }
                    Err(error) => {
                        let transition = self
                            .agents
                            .get_mut(&agent)
                            .map(|entry| entry.state.abandon(AgentError::from_any(error)));
                        if let Some(transition) = transition {
                            self.advance(agent, transition).await;
                        }
                    }
                }
            }
            Outcome::Loaded {
                agent,
                session,
                result,
            } => {
                // Only the load whose agent asked for this history may apply it.
                let owner = self.loading.get(&session).and_then(|loading| loading.agent);
                if owner != Some(agent) {
                    return;
                }
                let Some(loading) = self.loading.remove(&session) else {
                    return;
                };
                let waiting = loading.waiting;
                match result {
                    Ok(response) if self.agents.contains_key(&agent) => {
                        self.sessions.insert(session.clone(), agent);
                        let transition = self.agents.get_mut(&agent).map(|entry| {
                            entry
                                .state
                                .replace_available_commands(loading.available_commands);
                            entry.state.restore(
                                session.clone(),
                                loading.transcript,
                                response.config_options.unwrap_or_default(),
                            )
                        });
                        if let Some(transition) = transition {
                            self.advance(agent, transition).await;
                        }
                    }
                    // The agent is gone or the load failed: its history is
                    // dropped, and whoever waited for the same session starts a
                    // load of its own — after this one has ended, so the two
                    // streams cannot mix.
                    Ok(_) => {
                        if waiting.is_some_and(|id| self.agents.contains_key(&id)) {
                            self.load_again(session, waiting).await;
                        } else {
                            self.close_session(session);
                        }
                    }
                    Err(error) => {
                        if self.agents.contains_key(&agent) {
                            let transition = self
                                .agents
                                .get_mut(&agent)
                                .map(|entry| entry.state.abandon(AgentError::from_any(error)));
                            if let Some(transition) = transition {
                                self.advance(agent, transition).await;
                            }
                        }
                        self.load_again(session, waiting).await;
                    }
                }
            }
            Outcome::TurnFinished {
                session,
                turn,
                result,
            } => {
                let Some(agent) = self.sessions.get(&session).copied() else {
                    return;
                };
                // A request that failed because the transport closed is a dropped
                // connection, not something the agent reported.
                let interrupted = result
                    .as_ref()
                    .err()
                    .is_some_and(agent_client_protocol::is_incoming_transport_closed);
                let transition = match self.agents.get_mut(&agent) {
                    Some(entry) if interrupted => entry.state.interrupt(turn),
                    Some(entry) => entry.state.finish(turn, result),
                    None => return,
                };
                self.advance(agent, transition).await;
            }
            Outcome::Options { session, result } => {
                let Some(agent) = self.sessions.get(&session).copied() else {
                    return;
                };
                let transition = match (self.agents.get_mut(&agent), result) {
                    (Some(entry), Ok(response)) => {
                        entry.state.set_config_options(response.config_options)
                    }
                    (Some(entry), Err(error)) => entry.state.config_failed(error.to_string()),
                    (None, _) => return,
                };
                self.advance(agent, transition).await;
            }
            Outcome::Listed { result, reply } => {
                if let Ok(response) = &result {
                    for session in &response.sessions {
                        self.dirs
                            .insert(session.session_id.clone(), session.cwd.clone());
                    }
                }
                if let Some(reply) = reply {
                    let _ = reply.send(result.map_err(AgentError::from_any));
                } else {
                    let event = match result {
                        Ok(response) => ClientEvent::Listed(response.sessions),
                        Err(error) => ClientEvent::ListFailed(error.to_string()),
                    };
                    let _ = self.events.send(event);
                }
            }
        }
    }

    /// Starts the load a released agent's successor is waiting for, now that the
    /// previous load of the same session has ended.
    async fn load_again(&mut self, session: SessionId, waiting: Option<AgentId>) {
        let Some(agent) = waiting else {
            return;
        };
        if !self.agents.contains_key(&agent) {
            return;
        }
        let transition = Transition::default().request(Request::LoadSession { session });
        self.advance(agent, transition).await;
    }

    /// Closes a session the runtime will not keep, when the agent supports it.
    fn close_session(&self, session: SessionId) {
        let Some(live) = self.connection.as_ref() else {
            return;
        };
        if !live.supports_close() {
            return;
        }
        // Queue the close before any later load on this connection. Local
        // release does not wait for a backend acknowledgement.
        live.to()
            .send_request(CloseSessionRequest::new(session))
            .detach();
    }

    /// Waits for the connection task to end and folds in what it queued. After it
    /// returns the mailbox is final: no callback can add to it any more.
    async fn settle_connection(&mut self) {
        if let Some(live) = self.connection.take() {
            // Stopping it is what unblocks its main task on this side; the SDK only
            // returns once its dispatch loop — the thing that runs the response
            // callbacks — has finished, so everything it delivered is queued.
            live.end().await;
        }
        let Some(inbox) = self.inbox.clone() else {
            return;
        };
        while let Ok(mail) = inbox.try_recv() {
            self.on_mail(mail).await;
        }
    }

    /// The connection is gone: every agent loses its turn, and a prompt that never
    /// left goes back to the business that sent it. Session ids stay, so the next
    /// prompt resumes the session it had.
    fn connection_lost(&mut self, failure: Option<AgentError>, shutdown: bool) {
        debug_assert!(self.connection.is_none());
        self.mail = None;
        self.inbox = None;
        self.creating = 0;
        self.early_commands.clear();
        self.loading.clear();
        if failure.is_none() {
            self.providers.on_disconnected();
        }
        self.queue.clear();

        for entry in self.agents.values_mut() {
            entry.state.set_capabilities(None);
            let status = entry.state.status();
            let transition = if shutdown {
                let reason =
                    (!status.is_ready()).then(|| AgentError::new("the agent runtime shut down"));
                entry.state.disconnect(reason)
            } else {
                match status {
                    AgentStatus::Ready => Transition::default(),
                    AgentStatus::Creating | AgentStatus::Loading => entry.state.abandon(
                        failure
                            .clone()
                            .unwrap_or_else(|| AgentError::new("the connection dropped")),
                    ),
                    _ => entry.state.disconnect(failure.clone()),
                }
            };
            entry.publish(transition);
        }
    }

    /// Publishes what a transition produced and sends the request after it, so a
    /// subscriber reacting to an event already sees the new state. A transition
    /// carries at most one request, and what that request causes is another
    /// transition — so this is a loop, not a queue.
    async fn advance(&mut self, agent: AgentId, mut transition: Transition) {
        loop {
            let request = transition.request.take();
            if let Some(entry) = self.agents.get(&agent) {
                entry.publish(transition);
            }
            // Preserve the state and events in responses drained from a stopped
            // connection, but don't dispatch follow-up requests. Teardown will
            // settle any remaining turns once all queued responses are read.
            let Some(request) = request.filter(|_| self.connection.is_some()) else {
                return;
            };
            let result = self.perform(agent, &request);
            let Some(entry) = self.agents.get_mut(&agent) else {
                return;
            };
            transition = match result {
                Ok(()) => entry.state.request_sent(&request),
                Err(DispatchError::NotSent(error)) => entry.state.send_failed(&request, error),
                Err(DispatchError::PromptUnobservable(error)) => {
                    let mut sent = entry.state.request_sent(&request);
                    sent.merge(entry.state.disconnect(Some(error)));
                    sent
                }
            };
        }
    }

    /// Hands a request to the SDK here on the runtime task, so a cancel cannot
    /// overtake its prompt. Only awaiting the result is delegated to the SDK's
    /// ordered callback. Handing it off is not proof of delivery to the backend.
    fn perform(&mut self, agent: AgentId, request: &Request) -> Result<(), DispatchError> {
        let Some(mail) = self.mail.clone() else {
            return Err(AgentError::new("the connection is gone").into());
        };
        let Some(live) = self.connection.as_ref() else {
            return Err(AgentError::new("the connection is gone").into());
        };
        let to = live.to().clone();
        if to.is_incoming_closed() {
            return Err(AgentError::new("the connection is gone").into());
        }
        match request {
            Request::CreateSession { provider } => {
                // One create per agent: a second prompt while the first session is
                // still being made waits for it instead of starting another.
                if self
                    .loading
                    .values()
                    .any(|loading| loading.agent == Some(agent))
                {
                    return Err(AgentError::new("the agent is starting a session").into());
                }
                let request = NewSessionRequest::new(self.working_dir.clone())
                    .meta(crate::acp::session_meta(provider.as_deref()));
                Self::await_outcome::<NewSessionResponse>(
                    Some(to.send_request(request)),
                    mail.clone(),
                    move |result| Outcome::Created { agent, result },
                )?;
                self.creating += 1;
                Ok(())
            }
            Request::LoadSession { session } => {
                let supported = live.supports_load();
                let dir = self
                    .dirs
                    .get(session)
                    .cloned()
                    .unwrap_or_else(|| self.working_dir.clone());
                let session = session.clone();
                // One load per session: this request owns the session's entry now,
                // and collects its history from scratch. The entry also exists when a
                // disconnected agent resumes, not just for a picked session.
                let loading = self
                    .loading
                    .entry(session.clone())
                    .or_insert_with(|| Loading {
                        agent: Some(agent),
                        waiting: None,
                        transcript: Transcript::new(),
                        available_commands: Vec::new(),
                    });
                loading.agent = Some(agent);
                loading.transcript = Transcript::new();
                loading.available_commands.clear();
                let sent = supported
                    .then(|| to.send_request(LoadSessionRequest::new(session.clone(), dir)));
                let awaited = Self::await_outcome::<LoadSessionResponse>(sent, mail.clone(), {
                    let session = session.clone();
                    move |result| Outcome::Loaded {
                        agent,
                        session,
                        result,
                    }
                });
                if awaited.is_err() {
                    // No load response can be observed on this connection.
                    self.loading.remove(&session);
                }
                awaited?;
                Ok(())
            }
            Request::Prompt {
                session,
                turn,
                content,
            } => {
                let (session, turn) = (session.clone(), *turn);
                let request = PromptRequest::new(session.clone(), content.clone());
                let sent = to.send_request(request);
                Self::await_outcome::<PromptResponse>(Some(sent), mail.clone(), move |result| {
                    Outcome::TurnFinished {
                        session,
                        turn,
                        result,
                    }
                })
                // send_request may already have handed work to the peer.
                .map_err(DispatchError::PromptUnobservable)
            }
            Request::SetConfigOption {
                session,
                config_id,
                value,
            } => {
                let (session, value) = (session.clone(), value.clone());
                let request =
                    SetSessionConfigOptionRequest::new(session.clone(), config_id.clone(), value);
                let sent = to.send_request(request);
                Self::await_outcome::<SetSessionConfigOptionResponse>(
                    Some(sent),
                    mail.clone(),
                    move |result| Outcome::Options { session, result },
                )?;
                Ok(())
            }
            Request::Cancel { session } => {
                to.send_notification(CancelNotification::new(session.clone()))
                    .map_err(AgentError::from_any)?;
                Ok(())
            }
        }
    }

    /// Registers the SDK's ordered response callback, which fills the same channel
    /// as the notifications. The callback acknowledges the response before the
    /// dispatch loop continues, so the outcome cannot overtake the chunks that
    /// came before it. Registration failure does not prove non-delivery.
    fn await_outcome<Response: Send + 'static>(
        sent: Option<agent_client_protocol::SentRequest<Response>>,
        mail: async_channel::Sender<Mail>,
        map: impl FnOnce(Result<Response, Error>) -> Outcome + Send + 'static,
    ) -> Result<(), AgentError> {
        let Some(sent) = sent else {
            // The agent cannot serve this; the caller learns from the outcome.
            let _ = mail.try_send(Mail::Outcome(map(Err(Error::method_not_found()))));
            return Ok(());
        };
        sent.on_receiving_result(move |result| async move {
            let _ = mail.try_send(Mail::Outcome(map(result)));
            Ok(())
        })
        .map_err(AgentError::from_any)
    }

    fn next_agent(&mut self) -> AgentId {
        self.next_agent += 1;
        AgentId::new(self.next_agent)
    }
}

/// The next message from a connection, or never without one.
async fn recv(inbox: Option<async_channel::Receiver<Mail>>) -> Option<Mail> {
    match inbox {
        Some(inbox) => inbox.recv().await.ok(),
        None => std::future::pending().await,
    }
}

/// Resolves when the connection's transport is gone; never, without one.
async fn closed(connection: Option<crate::acp::Closing>) {
    match connection {
        Some(connection) => connection.wait().await,
        None => std::future::pending().await,
    }
}

/// A runtime driven by a test instead of by an agent process.
#[cfg(any(test, feature = "testing"))]
impl AgentRuntime {
    pub(crate) fn for_testing(
        connect: Connect,
        commands: async_channel::Sender<ClientCommand>,
        providers: Providers,
        queue: PermissionQueue,
        events: broadcast::Sender<ClientEvent>,
    ) -> Self {
        Self {
            connect,
            working_dir: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            commands,
            providers,
            queue,
            events,
            agents: HashMap::new(),
            sessions: HashMap::new(),
            loading: HashMap::new(),
            creating: 0,
            early_commands: HashMap::new(),
            dirs: HashMap::new(),
            connection: None,
            mail: None,
            inbox: None,
            next_agent: 0,
        }
    }
}

#[cfg(test)]
mod command_discovery_tests {
    use crate::testing::{Command, TestClient};

    #[tokio::test]
    async fn unsupported_discovery_keeps_sessions_lazy_and_chat_usable() {
        let agents = TestClient::start();
        let agent = agents.create().await;
        let commands = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            agents.client().list_available_commands(),
        )
        .await
        .expect("discovery responds")
        .expect("an unsupported extension is not an error");
        assert!(commands.is_empty());
        assert!(agent.snapshot().session_id().is_none());
        assert!(agents.commands().is_empty());

        agents.prompt(&agent, "hello").await;
        assert!(matches!(agents.next().await, Command::New { .. }));
    }
}

#[cfg(test)]
mod shutdown_tests {
    use super::*;
    use crate::testing::{BackendEvent, Command, TestClient, fixtures};
    use agent_client_protocol::schema::v1::StopReason;
    use tokio::time::timeout;

    const DEADLINE: Duration = Duration::from_secs(5);

    #[tokio::test]
    async fn shutdown_settles_pending_turns_and_permissions() {
        let agents = TestClient::start();
        let sending = agents.open_session("running").await;
        let sent = sending.submit(Submission::text("running")).await.unwrap();
        assert!(matches!(agents.next().await, Command::Prompt { .. }));
        let (permission, mut decision) = fixtures::permission("running");
        agents
            .feed(BackendEvent::Permission(Box::new(permission)))
            .await;
        decision.assert_pending();

        let preparing = agents.create().await;
        let submission = Submission::text("not sent");
        let held = preparing.submit(submission.clone()).await.unwrap();
        agents.create_request().await;

        timeout(DEADLINE, agents.client().shutdown())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            timeout(DEADLINE, sent.result()).await.unwrap().unwrap(),
            TurnOutcome::Interrupted
        );
        let TurnOutcome::Rejected(rejection) =
            timeout(DEADLINE, held.result()).await.unwrap().unwrap()
        else {
            panic!("an unsent submission must be returned");
        };
        assert_eq!(rejection.submission, submission);
        assert_eq!(sending.status(), AgentStatus::Disconnected);
        assert_eq!(preparing.status(), AgentStatus::Disconnected);
        assert!(sending.snapshot().rejection().is_none());
        decision.assert_cancelled();
        assert!(agents.client().permissions().active().is_none());
    }

    #[tokio::test]
    async fn shutdown_drains_queued_success_without_dispatching_a_new_prompt() {
        let (commands, _mailbox) = async_channel::unbounded();
        let mut runtime = AgentRuntime::for_testing(
            Arc::new(|_| panic!("shutdown must not open a connection")),
            commands.clone(),
            Providers::new(commands.clone()),
            PermissionQueue::new(),
            broadcast::channel(16).0,
        );
        let ready_id = runtime.next_agent();
        let (mut ready, ready_handle) =
            AgentEntry::new(ready_id, ModelConfig::default(), commands.clone());
        let session = SessionId::new("ready");
        ready.state.bind(session.clone(), Vec::new());
        let (turn, mut result, dispatched) =
            ready.state.submit(Submission::text("running")).unwrap();
        ready.state.request_sent(&dispatched.request.unwrap());
        runtime.sessions.insert(session.clone(), ready_id);
        runtime.agents.insert(ready_id, ready);

        let pending_id = runtime.next_agent();
        let (mut pending, pending_handle) =
            AgentEntry::new(pending_id, ModelConfig::default(), commands);
        let (_, mut pending_result, _) = pending
            .state
            .submit(Submission::text("held for creation"))
            .unwrap();
        runtime.agents.insert(pending_id, pending);
        runtime.creating = 1;

        let (mail, inbox) = async_channel::unbounded();
        runtime.inbox = Some(inbox);
        mail.try_send(Mail::Outcome(Outcome::Created {
            agent: pending_id,
            result: Ok(NewSessionResponse::new(SessionId::new("created"))),
        }))
        .unwrap();
        mail.try_send(Mail::Outcome(Outcome::TurnFinished {
            session,
            turn,
            result: Ok(PromptResponse::new(StopReason::EndTurn)),
        }))
        .unwrap();

        let (reply, mut stopped) = oneshot::channel();
        assert!(!runtime.handle(ClientCommand::Shutdown { reply }).await);
        stopped.try_recv().unwrap();
        assert_eq!(result.try_recv().unwrap(), TurnOutcome::Completed);
        let TurnOutcome::Rejected(rejection) = pending_result.try_recv().unwrap() else {
            panic!("session creation must not dispatch the held prompt during shutdown");
        };
        assert_eq!(rejection.submission.input_text(), "held for creation");
        assert!(pending_handle.snapshot().messages().is_empty());
        assert_eq!(ready_handle.snapshot().completed_turns(), 1);
        assert_eq!(
            ready_handle.snapshot().outcome(),
            Some(&TurnOutcome::Completed)
        );
    }
}
