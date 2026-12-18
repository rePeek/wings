use crate::acp::Connection;
use crate::agent::{
    Agent, AgentError, AgentStatus, Request, SessionEntry, SessionState, Transition, TurnId,
    TurnResult,
};
use crate::options::AgentOptions;
use crate::permission::{PermissionId, PermissionQueue};
use crate::submission::Submission;
use crate::transcript::Transcript;
use agent_client_protocol::Error;
use agent_client_protocol::schema::v1::*;
use std::collections::HashMap;
use std::ops::ControlFlow;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;
use tokio::sync::oneshot;

#[derive(Clone, Debug, Default)]
pub struct Launch {
    pub goose_root: Option<PathBuf>,
    pub working_dir: Option<PathBuf>,
}

pub(crate) enum ClientCommand {
    Create {
        options: AgentOptions,
        reply: oneshot::Sender<Result<Agent, AgentError>>,
    },
    Open {
        session: SessionId,
        reply: oneshot::Sender<Result<Agent, AgentError>>,
    },
    CloseSession {
        session_id: SessionId,
        generation: u64,
        reply: oneshot::Sender<Result<(), AgentError>>,
    },
    Capabilities {
        reply: oneshot::Sender<Result<AgentCapabilities, AgentError>>,
    },
    Submit {
        session_id: SessionId,
        generation: u64,
        submission: Submission,
        reply: oneshot::Sender<Result<TurnResult, AgentError>>,
    },
    Cancel {
        session_id: SessionId,
        generation: u64,
        reply: oneshot::Sender<Result<(), AgentError>>,
    },
    SetConfigOption {
        session_id: SessionId,
        generation: u64,
        id: SessionConfigId,
        value: SessionConfigOptionValue,
        reply: oneshot::Sender<Result<(), AgentError>>,
    },
    ResolvePermission {
        session_id: SessionId,
        generation: u64,
        id: PermissionId,
        selection: Option<PermissionOptionId>,
        reply: oneshot::Sender<Result<(), AgentError>>,
    },
    ListSessions {
        request: ListSessionsRequest,
        reply: oneshot::Sender<Result<ListSessionsResponse, AgentError>>,
    },
    Release {
        session_id: SessionId,
        generation: u64,
    },
    Shutdown {
        reply: oneshot::Sender<()>,
    },
    #[cfg(any(test, feature = "testing"))]
    TestNotice {
        mail: Mail,
        reply: oneshot::Sender<()>,
    },
}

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
    runtime: tokio::runtime::Handle,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl Drop for ClientInner {
    fn drop(&mut self) {
        let (reply, _) = oneshot::channel();
        let _ = self.commands.try_send(ClientCommand::Shutdown { reply });
    }
}

#[derive(Clone)]
pub struct AgentClient {
    inner: Arc<ClientInner>,
}

impl AgentClient {
    pub fn start() -> Result<Self, AgentError> {
        Self::start_with(Launch::default())
    }

    pub fn start_with(launch: Launch) -> Result<Self, AgentError> {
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
        let queue = PermissionQueue::new();
        let goose_root = launch.goose_root.clone();
        let connect: Connect = Arc::new(move |mail| {
            let goose_root = goose_root.clone();
            Box::pin(async move { Connection::open(goose_root, mail).await })
        });
        let actor = AgentRuntime {
            connect,
            working_dir,
            commands: commands.clone(),
            queue,
            sessions: HashMap::new(),
            pending_creates: HashMap::new(),
            early_updates: HashMap::new(),
            loading: HashMap::new(),
            close_waiters: HashMap::new(),
            dirs: HashMap::new(),
            connection: None,
            isolated_connection: None,
            mail: None,
            inbox: None,
            next_generation: 0,
            next_create: 0,
        };

        let (closed_tx, closed) = async_channel::bounded(1);
        let inner = Arc::new(ClientInner {
            commands,
            closed,
            runtime: handle.clone(),
            thread: Mutex::new(None),
        });
        let thread = std::thread::Builder::new()
            .name("wings-agent".into())
            .spawn(move || {
                runtime.block_on(actor.run(mailbox));
                runtime.shutdown_timeout(Duration::from_secs(2));
                closed_tx.close();
            })
            .map_err(AgentError::from_any)?;
        *inner.thread.lock().expect("client thread") = Some(thread);
        Ok(Self { inner })
    }

    #[cfg(any(test, feature = "testing"))]
    pub(crate) fn from_parts(
        commands: async_channel::Sender<ClientCommand>,
        runtime: tokio::runtime::Handle,
    ) -> Self {
        let (_, closed) = async_channel::bounded(1);
        Self {
            inner: Arc::new(ClientInner {
                commands,
                closed,
                runtime,
                thread: Mutex::new(None),
            }),
        }
    }

    pub fn block_on<F: std::future::Future>(&self, future: F) -> F::Output {
        self.inner.runtime.block_on(future)
    }

    #[cfg(any(test, feature = "testing"))]
    pub(crate) fn commands_for_tests(&self) -> async_channel::Sender<ClientCommand> {
        self.inner.commands.clone()
    }

    pub async fn create(&self) -> Result<Agent, AgentError> {
        self.create_with(AgentOptions::default()).await
    }

    pub async fn create_with(&self, options: impl Into<AgentOptions>) -> Result<Agent, AgentError> {
        let options = options.into();
        ask(&self.inner.commands, move |reply| ClientCommand::Create {
            options,
            reply,
        })
        .await
    }

    pub async fn execute(
        &self,
        submission: impl Into<Submission>,
    ) -> Result<TurnResult, AgentError> {
        let agent = self.create().await?;
        agent.submit(submission).await
    }

    pub async fn open(&self, session: impl Into<SessionId>) -> Result<Agent, AgentError> {
        let session = session.into();
        ask(&self.inner.commands, move |reply| ClientCommand::Open {
            session,
            reply,
        })
        .await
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
        ask(&self.inner.commands, move |reply| {
            ClientCommand::ListSessions { request, reply }
        })
        .await
    }

    pub async fn capabilities(&self) -> Result<AgentCapabilities, AgentError> {
        ask(&self.inner.commands, |reply| ClientCommand::Capabilities {
            reply,
        })
        .await
    }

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

pub(crate) type Connect = Arc<
    dyn Fn(
            async_channel::Sender<Mail>,
        ) -> agent_client_protocol::BoxFuture<'static, Result<Connection, String>>
        + Send
        + Sync,
>;

pub(crate) enum Mail {
    Session(Box<SessionNotification>),
    Permission(Box<crate::acp::PendingPermission>),
    Outcome(Box<Outcome>),
}

pub(crate) enum Outcome {
    Created {
        token: u64,
        result: Result<NewSessionResponse, Error>,
    },
    Loaded {
        session: SessionId,
        generation: u64,
        result: Result<LoadSessionResponse, Error>,
    },
    TurnFinished {
        session: SessionId,
        generation: u64,
        turn: TurnId,
        result: Result<PromptResponse, Error>,
    },
    Options {
        session: SessionId,
        generation: u64,
        result: Result<SetSessionConfigOptionResponse, Error>,
    },
    Closed {
        session: SessionId,
        generation: u64,
        result: Result<CloseSessionResponse, Error>,
    },
    Listed {
        result: Result<ListSessionsResponse, Error>,
        reply: oneshot::Sender<Result<ListSessionsResponse, AgentError>>,
    },
}

struct PendingCreate {
    options: AgentOptions,
    reply: oneshot::Sender<Result<Agent, AgentError>>,
}

struct Loading {
    generation: u64,
    transcript: Transcript,
    available_commands: Vec<AvailableCommand>,
    waiters: Vec<oneshot::Sender<Result<Agent, AgentError>>>,
    seed: Option<Agent>,
}

impl Loading {
    fn new(generation: u64, seed: Option<Agent>) -> Self {
        Self {
            generation,
            transcript: Transcript::new(),
            available_commands: Vec::new(),
            waiters: Vec::new(),
            seed,
        }
    }
}

type CloseWaiters = HashMap<(SessionId, u64), Vec<oneshot::Sender<Result<(), AgentError>>>>;

pub(crate) struct AgentRuntime {
    connect: Connect,
    working_dir: PathBuf,
    commands: async_channel::Sender<ClientCommand>,
    queue: PermissionQueue,
    sessions: HashMap<SessionId, SessionEntry>,
    pending_creates: HashMap<u64, PendingCreate>,
    early_updates: HashMap<SessionId, Vec<SessionUpdate>>,
    loading: HashMap<SessionId, Loading>,
    close_waiters: CloseWaiters,
    dirs: HashMap<SessionId, PathBuf>,
    connection: Option<Connection>,
    isolated_connection: Option<Connection>,
    mail: Option<async_channel::Sender<Mail>>,
    inbox: Option<async_channel::Receiver<Mail>>,
    next_generation: u64,
    next_create: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FollowUps {
    Dispatch,
    PublishOnly,
}

enum ConnectionEnd {
    Disconnected,
    InitializationFailed(AgentError),
    Shutdown,
}

enum DispatchError {
    NoPromptHandoff(AgentError),
    UnobservableResponse(AgentError),
}

impl From<AgentError> for DispatchError {
    fn from(error: AgentError) -> Self {
        Self::NoPromptHandoff(error)
    }
}

impl AgentRuntime {
    pub(crate) async fn run(mut self, mailbox: async_channel::Receiver<ClientCommand>) {
        loop {
            if self.isolated_connection.is_some() {
                self.close_and_drain_connection().await;
                self.finalize_connection_end(ConnectionEnd::Disconnected);
            }
            let inbox = self.inbox.clone();
            let closing = self.connection.as_ref().map(Connection::closing);
            tokio::select! {
                command = mailbox.recv() => match command {
                    Ok(command) => {
                        if self.handle_command(command).await.is_break() {
                            return;
                        }
                    }
                    Err(_) => break,
                },
                mail = recv(inbox) => match mail {
                    Some(mail) => self.on_mail(mail, FollowUps::Dispatch),
                    None => break,
                },
                _ = closed(closing) => {
                    self.close_and_drain_connection().await;
                    self.finalize_connection_end(ConnectionEnd::Disconnected);
                }
            }
        }
        self.shutdown().await;
    }

    async fn shutdown(&mut self) {
        self.commands.close();
        self.close_and_drain_connection().await;
        self.finalize_connection_end(ConnectionEnd::Shutdown);
    }

    async fn handle_command(&mut self, command: ClientCommand) -> ControlFlow<()> {
        match command {
            ClientCommand::Shutdown { reply } => {
                self.shutdown().await;
                let _ = reply.send(());
                return ControlFlow::Break(());
            }
            ClientCommand::Create { options, reply } => {
                self.create_session(options, reply).await;
            }
            ClientCommand::Open { session, reply } => {
                self.open_session(session, reply).await;
            }
            ClientCommand::CloseSession {
                session_id,
                generation,
                reply,
            } => self.close_session_command(session_id, generation, reply),
            ClientCommand::Capabilities { reply } => {
                let result = self
                    .connected()
                    .await
                    .map(|()| self.connection.as_ref().expect("connected").capabilities())
                    .map(|caps| (*caps).clone());
                let _ = reply.send(result);
            }
            ClientCommand::Submit {
                session_id,
                generation,
                submission,
                reply,
            } => {
                self.submit_turn(session_id, generation, submission, reply)
                    .await
            }
            ClientCommand::Cancel {
                session_id,
                generation,
                reply,
            } => {
                let Some(entry) = self.sessions.get_mut(&session_id) else {
                    let _ = reply.send(Err(AgentError::new("the agent is gone")));
                    return ControlFlow::Continue(());
                };
                if entry.generation() != generation {
                    let _ = reply.send(Err(AgentError::new("the session was replaced")));
                    return ControlFlow::Continue(());
                }
                match entry.state.cancel() {
                    Ok(transition) => {
                        self.queue.cancel_for_session(&session_id);
                        self.sync_permissions();
                        let _ = reply.send(Ok(()));
                        self.apply_transition(
                            &session_id,
                            generation,
                            transition,
                            FollowUps::Dispatch,
                        );
                    }
                    Err(error) => {
                        let _ = reply.send(Err(error));
                    }
                }
            }
            ClientCommand::SetConfigOption {
                session_id,
                generation,
                id,
                value,
                reply,
            } => {
                if let Err(error) = self.connected().await {
                    let _ = reply.send(Err(error));
                    return ControlFlow::Continue(());
                }
                let Some(entry) = self.sessions.get_mut(&session_id) else {
                    let _ = reply.send(Err(AgentError::new("the agent is gone")));
                    return ControlFlow::Continue(());
                };
                if entry.generation() != generation {
                    let _ = reply.send(Err(AgentError::new("the session was replaced")));
                    return ControlFlow::Continue(());
                }
                match entry.state.set_config_option(id, value) {
                    Ok(transition) => {
                        let _ = reply.send(Ok(()));
                        self.apply_transition(
                            &session_id,
                            generation,
                            transition,
                            FollowUps::Dispatch,
                        );
                    }
                    Err(error) => {
                        let _ = reply.send(Err(error));
                    }
                }
            }
            ClientCommand::ResolvePermission {
                session_id,
                generation,
                id,
                selection,
                reply,
            } => {
                let valid = self
                    .sessions
                    .get(&session_id)
                    .is_some_and(|entry| entry.generation() == generation);
                let result = if !valid {
                    Err(AgentError::new("the agent is gone"))
                } else {
                    self.queue
                        .resolve_for_session(&session_id, id, selection)
                        .then_some(())
                        .ok_or_else(|| {
                            AgentError::new("the permission request is not active for this session")
                        })
                };
                self.sync_permissions();
                let _ = reply.send(result);
            }
            ClientCommand::ListSessions { request, reply } => {
                self.list_sessions(request, reply).await;
            }
            ClientCommand::Release {
                session_id,
                generation,
            } => self.release(&session_id, generation),
            #[cfg(any(test, feature = "testing"))]
            ClientCommand::TestNotice { mail: item, reply } => {
                self.on_mail(item, FollowUps::Dispatch);
                let _ = reply.send(());
            }
        }
        ControlFlow::Continue(())
    }

    async fn create_session(
        &mut self,
        options: AgentOptions,
        reply: oneshot::Sender<Result<Agent, AgentError>>,
    ) {
        if let Err(error) = self.connected().await {
            let _ = reply.send(Err(error));
            return;
        }
        let options = options.resolved(&self.working_dir);
        let token = self.next_create;
        self.next_create += 1;
        let live = self.connection.as_ref().expect("connected");
        let mail = self.mail.clone().expect("connected mailbox");
        let request = NewSessionRequest::new(options.working_dir.clone().unwrap_or_default())
            .mcp_servers(options.mcp_servers.clone());
        let sent = live.to().send_request(request);
        let registered = Self::register_response_callback(Some(sent), mail, move |result| {
            Outcome::Created { token, result }
        });
        if let Err(error) = registered {
            let _ = reply.send(Err(error));
            return;
        }
        self.pending_creates
            .insert(token, PendingCreate { options, reply });
    }

    async fn open_session(
        &mut self,
        session: SessionId,
        reply: oneshot::Sender<Result<Agent, AgentError>>,
    ) {
        if let Err(error) = self.connected().await {
            let _ = reply.send(Err(error));
            return;
        }
        if let Some(entry) = self.sessions.get(&session) {
            let status = entry.state.status();
            if entry.is_alive() && status != AgentStatus::Closed {
                let generation = entry.generation();
                if let Some(loading) = self.loading.get_mut(&session) {
                    loading.waiters.push(reply);
                    return;
                }
                if status == AgentStatus::Disconnected {
                    let mut loading = Loading::new(generation, None);
                    loading.waiters.push(reply);
                    self.loading.insert(session.clone(), loading);
                    let transition = self
                        .sessions
                        .get_mut(&session)
                        .expect("session exists")
                        .state
                        .resume();
                    self.apply_transition(&session, generation, transition, FollowUps::Dispatch);
                    return;
                }
                if status == AgentStatus::Loading {
                    let mut loading = Loading::new(generation, None);
                    loading.waiters.push(reply);
                    self.loading.insert(session.clone(), loading);
                    return;
                }
                let handle = entry.handle();
                let _ = reply.send(
                    handle
                        .map(Ok)
                        .unwrap_or_else(|| Err(AgentError::new("the agent is gone"))),
                );
                return;
            }
            self.remove_session(&session, true);
        }

        let dir = self
            .dirs
            .get(&session)
            .cloned()
            .unwrap_or_else(|| self.working_dir.clone());
        let options = AgentOptions {
            working_dir: Some(dir),
            ..AgentOptions::default()
        }
        .resolved(&self.working_dir);
        let mut state = SessionState::loading(session.clone(), options);
        state.set_capabilities(self.connection.as_ref().map(Connection::capabilities));
        let generation = self.new_generation();
        let (entry, handle) = SessionEntry::new(state, generation, self.commands.clone());
        self.sessions.insert(session.clone(), entry);
        let mut loading = Loading::new(generation, Some(handle));
        loading.waiters.push(reply);
        self.loading.insert(session.clone(), loading);
        let transition = Transition::default().request(Request::LoadSession {
            session: session.clone(),
        });
        self.apply_transition(&session, generation, transition, FollowUps::Dispatch);
    }

    fn close_session_command(
        &mut self,
        session: SessionId,
        generation: u64,
        reply: oneshot::Sender<Result<(), AgentError>>,
    ) {
        let Some(entry) = self.sessions.get_mut(&session) else {
            let _ = reply.send(Err(AgentError::new("the agent is gone")));
            return;
        };
        if entry.generation() != generation {
            let _ = reply.send(Err(AgentError::new("the session was replaced")));
            return;
        }
        let status = entry.state.status();
        if status == AgentStatus::Closed {
            let _ = reply.send(Ok(()));
            return;
        }
        if entry.state.pending_close() {
            self.close_waiters
                .entry((session, generation))
                .or_default()
                .push(reply);
            return;
        }
        if !status.is_ready() {
            let _ = reply.send(Err(AgentError::new(
                "the agent must be idle before closing its session",
            )));
            return;
        }
        if status == AgentStatus::Disconnected
            || !self
                .connection
                .as_ref()
                .is_some_and(Connection::supports_close)
        {
            let transition = self
                .sessions
                .get_mut(&session)
                .expect("session exists")
                .state
                .close_local();
            self.sessions
                .get(&session)
                .expect("session exists")
                .publish(transition);
            self.queue.cancel_for_session(&session);
            self.sync_permissions();
            let _ = reply.send(Ok(()));
            return;
        }

        if let Some(entry) = self.sessions.get_mut(&session) {
            entry.state.set_pending_close(true);
            entry.publish(Transition::default().state_changed());
        }
        self.close_waiters
            .entry((session.clone(), generation))
            .or_default()
            .push(reply);
        let live = self.connection.as_ref().expect("connected");
        let mail = self.mail.clone().expect("connected mailbox");
        let sent = live
            .to()
            .send_request(CloseSessionRequest::new(session.clone()));
        let callback_session = session.clone();
        if Self::register_response_callback(Some(sent), mail, move |result| Outcome::Closed {
            session: callback_session,
            generation,
            result,
        })
        .is_err()
        {
            if let Some(entry) = self.sessions.get_mut(&session) {
                let transition = entry.state.close_local();
                entry.publish(transition);
            }
            self.queue.cancel_for_session(&session);
            self.sync_permissions();
            if let Some(waiters) = self.close_waiters.remove(&(session, generation)) {
                for waiter in waiters {
                    let _ = waiter.send(Ok(()));
                }
            }
        }
    }

    async fn submit_turn(
        &mut self,
        session: SessionId,
        generation: u64,
        submission: Submission,
        reply: oneshot::Sender<Result<TurnResult, AgentError>>,
    ) {
        if let Err(error) = self.connected().await {
            let _ = reply.send(Err(error));
            return;
        }
        let Some(entry) = self.sessions.get_mut(&session) else {
            let _ = reply.send(Err(AgentError::new("the agent is gone")));
            return;
        };
        if entry.generation() != generation {
            let _ = reply.send(Err(AgentError::new("the session was replaced")));
            return;
        }
        match entry.state.submit(submission, reply) {
            Ok(transition) => {
                self.apply_transition(&session, generation, transition, FollowUps::Dispatch);
            }
            Err(_) => {
                // SessionState::submit reports validation failures on the supplied reply.
            }
        }
    }

    async fn list_sessions(
        &mut self,
        request: ListSessionsRequest,
        reply: oneshot::Sender<Result<ListSessionsResponse, AgentError>>,
    ) {
        if let Err(error) = self.connected().await {
            let _ = reply.send(Err(error));
            return;
        }
        let live = self.connection.as_ref().expect("connected");
        if !live.supports_list() {
            let _ = reply.send(Err(AgentError::new(
                "the backend does not advertise session listing",
            )));
            return;
        }
        let mail = self.mail.clone().expect("connected mailbox");
        let sent = live.to().send_request(request);
        let registered = Self::register_response_callback(Some(sent), mail, move |result| {
            Outcome::Listed { result, reply }
        });
        if let Err(error) = registered {
            // The reply is moved into the callback; registration failed before it can be used.
            let _ = error;
        }
    }

    fn release(&mut self, session: &SessionId, generation: u64) {
        let Some(entry) = self.sessions.get(session) else {
            return;
        };
        if entry.generation() != generation || entry.is_alive() {
            return;
        }
        let status = entry.state.status();
        self.remove_session(
            session,
            status != AgentStatus::Closed && status != AgentStatus::Loading,
        );
    }

    fn remove_session(&mut self, session: &SessionId, close_backend: bool) {
        if let Some(loading) = self.loading.remove(session) {
            for waiter in loading.waiters {
                let _ = waiter.send(Err(AgentError::new("the session was closed")));
            }
            drop(loading.seed);
        }
        if let Some(entry) = self.sessions.remove(session) {
            self.queue.cancel_for_session(session);
            self.sync_permissions();
            if close_backend && entry.state.status() != AgentStatus::Closed {
                self.close_session(session);
            }
        }
    }

    fn apply_session_update(&mut self, notification: SessionNotification, follow_ups: FollowUps) {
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
        if let Some(entry) = self.sessions.get_mut(&session) {
            let generation = entry.generation();
            let transition = entry.state.apply(notification.update);
            self.apply_transition(&session, generation, transition, follow_ups);
        } else if !self.pending_creates.is_empty() {
            self.early_updates
                .entry(session)
                .or_default()
                .push(notification.update);
        }
    }

    fn on_mail(&mut self, mail: Mail, follow_ups: FollowUps) {
        match mail {
            Mail::Session(notification) => self.apply_session_update(*notification, follow_ups),
            Mail::Permission(permission) => {
                let permission = *permission;
                let session = permission.session().clone();
                if !self.loading.contains_key(&session) && self.sessions.contains_key(&session) {
                    self.queue.request(permission);
                    self.sync_permissions();
                } else {
                    permission.select(None);
                }
            }
            Mail::Outcome(outcome) => self.on_outcome(*outcome, follow_ups),
        }
    }

    fn sync_permissions(&mut self) {
        for (session, entry) in self.sessions.iter_mut() {
            let view = self.queue.view_for_session(session);
            if entry.state.snapshot().permission() != view.as_ref() {
                entry.state.set_permission(view);
                entry.publish(Transition::default().state_changed());
            }
        }
    }

    fn on_outcome(&mut self, outcome: Outcome, follow_ups: FollowUps) {
        match outcome {
            Outcome::Created { token, result } => self.on_created(token, result, follow_ups),
            Outcome::Loaded {
                session,
                generation,
                result,
            } => self.on_loaded(session, generation, result, follow_ups),
            Outcome::TurnFinished {
                session,
                generation,
                turn,
                result,
            } => {
                let Some(entry) = self.sessions.get_mut(&session) else {
                    return;
                };
                if entry.generation() != generation {
                    return;
                }
                let interrupted = result
                    .as_ref()
                    .err()
                    .is_some_and(agent_client_protocol::is_incoming_transport_closed);
                let transition = if interrupted {
                    entry.state.interrupt(turn)
                } else {
                    entry.state.finish(turn, result)
                };
                self.apply_transition(&session, generation, transition, follow_ups);
            }
            Outcome::Options {
                session,
                generation,
                result,
            } => {
                let Some(entry) = self.sessions.get_mut(&session) else {
                    return;
                };
                if entry.generation() != generation {
                    return;
                }
                let transition = match result {
                    Ok(response) => entry.state.on_config_response(response.config_options),
                    Err(error) => entry.state.on_config_failure(error.to_string()),
                };
                self.apply_transition(&session, generation, transition, follow_ups);
            }
            Outcome::Closed {
                session,
                generation,
                result,
            } => {
                let Some(entry) = self.sessions.get_mut(&session) else {
                    return;
                };
                if entry.generation() != generation {
                    return;
                }
                let transition = entry.state.close_local();
                entry.publish(transition);
                self.queue.cancel_for_session(&session);
                self.sync_permissions();
                let outcome = result.map(|_| ()).map_err(AgentError::from_any);
                if let Some(waiters) = self.close_waiters.remove(&(session, generation)) {
                    for waiter in waiters {
                        let _ = waiter.send(outcome.clone());
                    }
                }
            }
            Outcome::Listed { result, reply } => {
                if let Ok(response) = &result {
                    for session in &response.sessions {
                        self.dirs
                            .insert(session.session_id.clone(), session.cwd.clone());
                    }
                }
                let _ = reply.send(result.map_err(AgentError::from_any));
            }
        }
    }

    fn on_created(
        &mut self,
        token: u64,
        result: Result<NewSessionResponse, Error>,
        follow_ups: FollowUps,
    ) {
        let Some(pending) = self.pending_creates.remove(&token) else {
            if let Ok(response) = result {
                self.close_session(&response.session_id);
            }
            return;
        };
        if self.pending_creates.is_empty() {
            self.early_updates.clear();
        }
        match result {
            Ok(response) => {
                let session = response.session_id;
                if follow_ups == FollowUps::PublishOnly {
                    self.early_updates.remove(&session);
                    let _ = pending
                        .reply
                        .send(Err(AgentError::new("the connection dropped")));
                    self.close_session(&session);
                    return;
                }
                let early = self.early_updates.remove(&session).unwrap_or_default();
                let working_dir = pending
                    .options
                    .working_dir
                    .clone()
                    .unwrap_or_else(|| self.working_dir.clone());
                let mut state = SessionState::created(
                    session.clone(),
                    pending.options,
                    self.connection.as_ref().map(Connection::capabilities),
                );
                let transition = state.activate(
                    response.config_options.unwrap_or_default(),
                    Vec::new(),
                    early,
                );
                let generation = self.new_generation();
                let (entry, handle) = SessionEntry::new(state, generation, self.commands.clone());
                self.sessions.insert(session.clone(), entry);
                self.dirs.insert(session.clone(), working_dir);
                let accepted = pending.reply.send(Ok(handle.clone())).is_ok();
                drop(handle);
                if !accepted {
                    self.remove_session(&session, true);
                    return;
                }
                self.apply_transition(&session, generation, transition, FollowUps::Dispatch);
            }
            Err(error) => {
                let _ = pending.reply.send(Err(AgentError::from_any(error)));
            }
        }
    }

    fn on_loaded(
        &mut self,
        session: SessionId,
        generation: u64,
        result: Result<LoadSessionResponse, Error>,
        follow_ups: FollowUps,
    ) {
        if follow_ups == FollowUps::PublishOnly {
            self.fail_loading(&session, AgentError::new("the connection dropped"), true);
            return;
        }
        let Some(loading) = self.loading.get(&session) else {
            return;
        };
        if loading.generation != generation
            || !self
                .sessions
                .get(&session)
                .is_some_and(|entry| entry.generation() == generation)
        {
            self.fail_loading(&session, AgentError::new("the session was replaced"), true);
            return;
        }
        let Some(loading) = self.loading.remove(&session) else {
            return;
        };
        match result {
            Ok(response) => {
                let transition = {
                    let entry = self.sessions.get_mut(&session).expect("session exists");
                    entry.state.restore(
                        response.config_options.unwrap_or_default(),
                        loading.available_commands,
                        loading.transcript,
                    )
                };
                self.apply_transition(&session, generation, transition, FollowUps::Dispatch);
                let handle = loading
                    .seed
                    .clone()
                    .or_else(|| self.sessions.get(&session).and_then(SessionEntry::handle));
                let mut accepted = false;
                for waiter in loading.waiters {
                    if let Some(handle) = &handle {
                        if waiter.send(Ok(handle.clone())).is_ok() {
                            accepted = true;
                        }
                    } else {
                        let _ = waiter.send(Err(AgentError::new("the agent is gone")));
                    }
                }
                drop(loading.seed);
                if !accepted
                    && !self
                        .sessions
                        .get(&session)
                        .is_some_and(SessionEntry::is_alive)
                {
                    self.remove_session(&session, true);
                }
            }
            Err(error) => {
                self.fail_loading_with_loading(&session, loading, AgentError::from_any(error));
            }
        }
    }

    fn fail_loading_with_loading(
        &mut self,
        session: &SessionId,
        loading: Loading,
        error: AgentError,
    ) {
        if let Some(entry) = self.sessions.get_mut(session)
            && entry.generation() == loading.generation
        {
            let transition = entry.state.abandon_load(error.clone());
            entry.publish(transition);
        }
        self.queue.cancel_for_session(session);
        self.sync_permissions();
        for waiter in loading.waiters {
            let _ = waiter.send(Err(error.clone()));
        }
        drop(loading.seed);
        if !self
            .sessions
            .get(session)
            .is_some_and(SessionEntry::is_alive)
        {
            self.remove_session(session, false);
        }
    }

    fn fail_loading(&mut self, session: &SessionId, error: AgentError, close_backend: bool) {
        let Some(loading) = self.loading.remove(session) else {
            return;
        };
        self.fail_loading_with_loading(session, loading, error);
        if close_backend && !self.sessions.contains_key(session) {
            self.close_session(session);
        }
    }

    fn apply_transition(
        &mut self,
        session: &SessionId,
        generation: u64,
        mut transition: Transition,
        follow_ups: FollowUps,
    ) {
        loop {
            let request = transition.request.take();
            let Some(entry) = self.sessions.get_mut(session) else {
                return;
            };
            if entry.generation() != generation {
                return;
            }
            entry.publish(transition);
            if follow_ups == FollowUps::PublishOnly {
                return;
            }
            let Some(request) = request else { return };
            let result = self.dispatch_request(generation, &request);
            let mut load_failure = None;
            let Some(entry) = self.sessions.get_mut(session) else {
                return;
            };
            transition = match result {
                Ok(()) => entry.state.record_prompt_handoff(&request),
                Err(DispatchError::NoPromptHandoff(error)) => {
                    if matches!(request, Request::LoadSession { .. }) {
                        load_failure = Some(error.clone());
                    }
                    entry.state.on_dispatch_failure(&request, error)
                }
                Err(DispatchError::UnobservableResponse(error)) => {
                    self.isolated_connection = self.connection.take();
                    if matches!(request, Request::LoadSession { .. }) {
                        load_failure = Some(error.clone());
                    }
                    let mut handoff = entry.state.record_prompt_handoff(&request);
                    handoff.merge(entry.state.disconnect(Some(error)));
                    handoff
                }
            };
            if let Some(error) = load_failure {
                self.fail_loading(session, error, true);
            }
        }
    }

    fn dispatch_request(
        &mut self,
        generation: u64,
        request: &Request,
    ) -> Result<(), DispatchError> {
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
            Request::LoadSession { session: target } => {
                let Some(entry) = self.sessions.get(target) else {
                    return Err(AgentError::new("the agent is gone").into());
                };
                if entry.generation() != generation {
                    return Err(AgentError::new("the session was replaced").into());
                }
                let (working_dir, mcp_servers) = (
                    entry.state.working_dir().to_path_buf(),
                    entry.state.mcp_servers().to_vec(),
                );
                self.loading
                    .entry(target.clone())
                    .or_insert_with(|| Loading::new(generation, None));
                let supported = live.supports_load();
                let sent = supported.then(|| {
                    to.send_request(
                        LoadSessionRequest::new(target.clone(), working_dir)
                            .mcp_servers(mcp_servers),
                    )
                });
                let response_session = target.clone();
                let registered =
                    Self::register_response_callback(sent, mail, move |result| Outcome::Loaded {
                        session: response_session,
                        generation,
                        result,
                    });
                if registered.is_err() {
                    self.loading.remove(target);
                }
                registered?;
                Ok(())
            }
            Request::Prompt {
                session: target,
                turn,
                content,
            } => {
                let request = PromptRequest::new(target.clone(), content.clone());
                let sent = to.send_request(request);
                let (target, turn) = (target.clone(), *turn);
                Self::register_response_callback(Some(sent), mail, move |result| {
                    Outcome::TurnFinished {
                        session: target,
                        generation,
                        turn,
                        result,
                    }
                })
                .map_err(DispatchError::UnobservableResponse)
            }
            Request::SetConfigOption {
                session: target,
                config_id,
                value,
            } => {
                let request = SetSessionConfigOptionRequest::new(
                    target.clone(),
                    config_id.clone(),
                    value.clone(),
                );
                let sent = to.send_request(request);
                let target = target.clone();
                Self::register_response_callback(Some(sent), mail, move |result| Outcome::Options {
                    session: target,
                    generation,
                    result,
                })
                .map_err(DispatchError::UnobservableResponse)
            }
            Request::Cancel { session: target } => {
                to.send_notification(CancelNotification::new(target.clone()))
                    .map_err(AgentError::from_any)?;
                Ok(())
            }
        }
    }

    fn register_response_callback<Response: Send + 'static>(
        sent: Option<agent_client_protocol::SentRequest<Response>>,
        mail: async_channel::Sender<Mail>,
        map: impl FnOnce(Result<Response, Error>) -> Outcome + Send + 'static,
    ) -> Result<(), AgentError> {
        let Some(sent) = sent else {
            let _ = mail.try_send(Mail::Outcome(Box::new(map(Err(Error::method_not_found())))));
            return Ok(());
        };
        sent.on_receiving_result(move |result| async move {
            let _ = mail.try_send(Mail::Outcome(Box::new(map(result))));
            Ok(())
        })
        .map_err(AgentError::from_any)
    }

    async fn connected(&mut self) -> Result<(), AgentError> {
        if self.connection.is_some() {
            return Ok(());
        }
        let (mail, inbox) = async_channel::unbounded::<Mail>();
        match (self.connect)(mail.clone()).await {
            Ok(connection) => {
                let capabilities = connection.capabilities();
                for entry in self.sessions.values_mut() {
                    entry.state.set_capabilities(Some(capabilities.clone()));
                    entry.publish(Transition::default().state_changed());
                }
                self.connection = Some(connection);
                self.mail = Some(mail);
                self.inbox = Some(inbox);
                Ok(())
            }
            Err(error) => {
                let error = AgentError::new(error);
                self.finalize_connection_end(ConnectionEnd::InitializationFailed(error.clone()));
                Err(error)
            }
        }
    }

    fn close_session(&self, session: &SessionId) {
        let Some(live) = self.connection.as_ref() else {
            return;
        };
        if !live.supports_close() {
            return;
        }
        live.to()
            .send_request(CloseSessionRequest::new(session.clone()))
            .detach();
    }

    async fn close_and_drain_connection(&mut self) {
        if let Some(live) = self
            .connection
            .take()
            .or_else(|| self.isolated_connection.take())
        {
            live.end().await;
        }
        let Some(inbox) = self.inbox.clone() else {
            return;
        };
        while let Ok(mail) = inbox.try_recv() {
            self.on_mail(mail, FollowUps::PublishOnly);
        }
    }

    fn finalize_connection_end(&mut self, end: ConnectionEnd) {
        self.mail = None;
        self.inbox = None;
        self.early_updates.clear();
        let error = match &end {
            ConnectionEnd::InitializationFailed(error) => error.clone(),
            ConnectionEnd::Disconnected | ConnectionEnd::Shutdown => {
                AgentError::new("the connection dropped")
            }
        };
        for (_, pending) in self.pending_creates.drain() {
            let _ = pending.reply.send(Err(error.clone()));
        }
        let loading_sessions: Vec<_> = self.loading.drain().map(|(session, _)| session).collect();
        for session in loading_sessions {
            // The loading entry was already removed; recreate bailout by fetching state below.
            if let Some(entry) = self.sessions.get_mut(&session)
                && entry.state.status() == AgentStatus::Loading
            {
                let transition = entry.state.abandon_load(error.clone());
                entry.publish(transition);
            }
            self.queue.cancel_for_session(&session);
        }
        self.queue.clear();
        self.sync_permissions();

        let sessions: Vec<_> = self.sessions.keys().cloned().collect();
        for session in sessions {
            let Some(entry) = self.sessions.get_mut(&session) else {
                continue;
            };
            entry.state.set_capabilities(None);
            let status = entry.state.status();
            let pending_close = entry.state.pending_close();
            let transition = if status == AgentStatus::Closed {
                continue;
            } else if pending_close {
                entry.state.close_local()
            } else if matches!(end, ConnectionEnd::Shutdown) {
                let reason =
                    (!status.is_ready()).then(|| AgentError::new("the agent runtime shut down"));
                entry.state.disconnect(reason)
            } else {
                match status {
                    AgentStatus::Loading => entry.state.abandon_load(error.clone()),
                    AgentStatus::Idle | AgentStatus::Disconnected => entry.state.disconnect(None),
                    _ => entry.state.disconnect(Some(error.clone())),
                }
            };
            entry.publish(transition.state_changed());
            if let Some(waiters) = self
                .close_waiters
                .remove(&(session.clone(), entry.generation()))
            {
                for waiter in waiters {
                    let _ = waiter.send(Ok(()));
                }
            }
        }
        for waiters in self.close_waiters.drain().map(|(_, waiters)| waiters) {
            for waiter in waiters {
                let _ = waiter.send(Err(error.clone()));
            }
        }
        let dead: Vec<_> = self
            .sessions
            .iter()
            .filter(|(_, entry)| !entry.is_alive())
            .map(|(session, _)| session.clone())
            .collect();
        for session in dead {
            self.sessions.remove(&session);
        }
    }

    fn new_generation(&mut self) -> u64 {
        self.next_generation += 1;
        self.next_generation
    }
}

async fn recv(inbox: Option<async_channel::Receiver<Mail>>) -> Option<Mail> {
    match inbox {
        Some(inbox) => inbox.recv().await.ok(),
        None => std::future::pending().await,
    }
}

async fn closed(connection: Option<crate::acp::Closing>) {
    match connection {
        Some(connection) => connection.wait().await,
        None => std::future::pending().await,
    }
}

#[cfg(any(test, feature = "testing"))]
impl AgentRuntime {
    pub(crate) fn for_testing(
        connect: Connect,
        commands: async_channel::Sender<ClientCommand>,
        queue: PermissionQueue,
    ) -> Self {
        Self {
            connect,
            working_dir: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            commands,
            queue,
            sessions: HashMap::new(),
            pending_creates: HashMap::new(),
            early_updates: HashMap::new(),
            loading: HashMap::new(),
            close_waiters: HashMap::new(),
            dirs: HashMap::new(),
            connection: None,
            isolated_connection: None,
            mail: None,
            inbox: None,
            next_generation: 0,
            next_create: 0,
        }
    }
}
