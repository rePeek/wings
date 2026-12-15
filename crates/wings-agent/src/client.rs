use crate::acp::Connection;
use crate::agent::{
    Agent, AgentEntry, AgentError, AgentId, AgentStatus, Request, Transition, TurnId, TurnReceipt,
};
use crate::model::ModelConfig;
use crate::permission::{PermissionId, PermissionQueue};
use crate::provider::Providers;
use crate::session::{
    Capabilities, Command, SessionInfo as DomainSessionInfo, SessionPage, SessionQuery,
};
use crate::submission::Submission;
use crate::transcript::Transcript;
use agent_client_protocol::Error;
use agent_client_protocol::schema::v1::{
    AvailableCommand, CancelNotification, CloseSessionRequest, ListSessionsRequest,
    ListSessionsResponse, LoadSessionRequest, LoadSessionResponse, NewSessionRequest,
    NewSessionResponse, PromptRequest, PromptResponse, SessionId, SessionNotification,
    SessionUpdate, SetSessionConfigOptionRequest, SetSessionConfigOptionResponse,
};
use std::collections::HashMap;
use std::ops::ControlFlow;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;
use tokio::sync::{broadcast, oneshot};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClientEvent {
    Listed(Vec<DomainSessionInfo>),
    ListFailed(String),
}

pub struct ClientEventReceiver {
    events: broadcast::Receiver<ClientEvent>,
}

impl ClientEventReceiver {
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
#[derive(Clone, Debug, Default)]
pub struct Launch {
    pub goose_root: Option<PathBuf>,
    pub working_dir: Option<PathBuf>,
}

type SessionPageReply = oneshot::Sender<Result<SessionPage, AgentError>>;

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
        reply: oneshot::Sender<Result<Capabilities, AgentError>>,
    },
    Submit {
        agent: AgentId,
        submission: Submission,
        reply: oneshot::Sender<Result<TurnReceipt, AgentError>>,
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
        request: SessionQuery,
        reply: SessionPageReply,
    },
    ListAvailableCommands {
        reply: oneshot::Sender<Result<Vec<Command>, AgentError>>,
    },
    Providers {
        action: crate::provider::ProviderAction,
        reply: oneshot::Sender<crate::provider::ProviderResult>,
    },
    ResolvePermission {
        agent: AgentId,
        id: PermissionId,
        selection: Option<String>,
        reply: oneshot::Sender<Result<(), AgentError>>,
    },
    Release {
        agent: AgentId,
    },
    Shutdown {
        reply: oneshot::Sender<()>,
    },
    #[cfg(any(test, feature = "testing"))]
    TestNotice {
        mail: Mail,
        reply: oneshot::Sender<()>,
    },
    #[cfg(test)]
    FailNextPromptCallback {
        queued_mail: Mail,
        reply: oneshot::Sender<()>,
    },
    #[cfg(test)]
    FailNextConfigCallback {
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
    providers: Providers,
    events: broadcast::Sender<ClientEvent>,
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
        let providers = Providers::new(commands.clone());
        let queue = PermissionQueue::new();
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
            isolated_connection: None,
            #[cfg(test)]
            prompt_callback_fault_mail: None,
            #[cfg(test)]
            fail_next_config_callback: false,
            mail: None,
            inbox: None,
            next_agent: 0,
        };

        let (closed_tx, closed) = async_channel::bounded(1);
        let inner = Arc::new(ClientInner {
            commands,
            closed,
            providers,
            events,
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
        providers: Providers,
        events: broadcast::Sender<ClientEvent>,
        runtime: tokio::runtime::Handle,
    ) -> Self {
        let (_, closed) = async_channel::bounded(1);
        Self {
            inner: Arc::new(ClientInner {
                commands,
                closed,
                providers,
                events,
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

    pub fn provider_snapshot(&self) -> crate::provider::ProvidersSnapshot {
        self.inner.providers.snapshot()
    }

    pub fn watch_providers(
        &self,
    ) -> tokio::sync::watch::Receiver<crate::provider::ProvidersSnapshot> {
        self.inner.providers.subscribe()
    }

    pub async fn refresh_providers(&self) {
        self.inner.providers.refresh().await;
    }

    pub async fn sign_in(&self, provider: String) {
        self.inner.providers.sign_in(provider).await;
    }

    pub async fn save_provider(&self, provider: String, fields: Vec<(String, String)>) {
        self.inner.providers.save(provider, fields).await;
    }

    pub async fn remove_provider(&self, provider: String) {
        self.inner.providers.remove(provider).await;
    }

    pub async fn set_default_model(&self, provider: String, model: Option<String>) {
        self.inner.providers.set_default(provider, model).await;
    }

    pub async fn load_default_model(&self) -> Option<ModelConfig> {
        self.inner.providers.load_default_model().await
    }

    pub fn subscribe(&self) -> ClientEventReceiver {
        ClientEventReceiver {
            events: self.inner.events.subscribe(),
        }
    }

    pub async fn create(&self, model: ModelConfig) -> Result<Agent, AgentError> {
        ask(&self.inner.commands, move |reply| ClientCommand::Create {
            model,
            reply,
        })
        .await
    }

    pub async fn open(&self, session: impl Into<String>) -> Result<Agent, AgentError> {
        let session = SessionId::new(session.into());
        ask(&self.inner.commands, move |reply| ClientCommand::Open {
            session,
            reply,
        })
        .await
    }

    pub async fn list_sessions(&self) -> Result<(), AgentError> {
        ask(&self.inner.commands, |reply| ClientCommand::ListSessions {
            reply,
        })
        .await
    }

    pub async fn list_sessions_page(
        &self,
        request: SessionQuery,
    ) -> Result<SessionPage, AgentError> {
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

    pub async fn capabilities(&self) -> Result<Capabilities, AgentError> {
        ask(&self.inner.commands, |reply| ClientCommand::Capabilities {
            reply,
        })
        .await
    }

    pub async fn list_available_commands(&self) -> Result<Vec<Command>, AgentError> {
        ask(&self.inner.commands, |reply| {
            ClientCommand::ListAvailableCommands { reply }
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
    DeviceCode(crate::provider::DeviceCode),
    Outcome(Outcome),
}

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
        reply: Option<SessionPageReply>,
    },
}

struct Loading {
    agent: Option<AgentId>,
    waiting: Option<AgentId>,
    transcript: Transcript,
    available_commands: Vec<AvailableCommand>,
}

pub(crate) struct AgentRuntime {
    connect: Connect,
    working_dir: PathBuf,
    commands: async_channel::Sender<ClientCommand>,
    providers: Providers,
    queue: PermissionQueue,
    events: broadcast::Sender<ClientEvent>,
    agents: HashMap<AgentId, AgentEntry>,
    sessions: HashMap<SessionId, AgentId>,
    loading: HashMap<SessionId, Loading>,
    creating: usize,
    early_commands: HashMap<SessionId, Vec<AvailableCommand>>,
    dirs: HashMap<SessionId, PathBuf>,
    connection: Option<Connection>,
    isolated_connection: Option<Connection>,
    #[cfg(test)]
    prompt_callback_fault_mail: Option<Mail>,
    #[cfg(test)]
    fail_next_config_callback: bool,
    mail: Option<async_channel::Sender<Mail>>,
    inbox: Option<async_channel::Receiver<Mail>>,
    next_agent: u64,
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
            ClientCommand::Create { model, reply } => {
                let id = self.next_agent();
                let (mut entry, handle) = AgentEntry::new(id, model, self.commands.clone());
                if let Some(connection) = &self.connection {
                    entry
                        .state
                        .set_capabilities(Some(connection.capabilities()));
                    entry.publish(Transition::default().state_changed());
                }
                self.agents.insert(id, entry);
                let _ = reply.send(Ok(handle));
            }
            ClientCommand::Release { agent } => self.release(agent),
            ClientCommand::CloseSession { agent, reply } => {
                let _ = reply.send(self.unbind_session(agent));
            }
            ClientCommand::Capabilities { reply } => {
                let result = self.connected().await.map(|()| {
                    Capabilities::from_acp(
                        &self.connection.as_ref().expect("connected").capabilities(),
                    )
                });
                let _ = reply.send(result);
            }
            ClientCommand::ShowError { agent, message } => {
                if let Some(entry) = self.agents.get_mut(&agent) {
                    let transition = entry.state.show_error(message);
                    entry.publish(transition);
                }
            }
            ClientCommand::ResolvePermission {
                agent,
                id,
                selection,
                reply,
            } => {
                let session = self
                    .agents
                    .get(&agent)
                    .and_then(|entry| entry.state.session_id().cloned());
                let result = if let Some(session) = session {
                    self.queue
                        .resolve_for_session(&session, id, selection)
                        .then_some(())
                        .ok_or_else(|| {
                            AgentError::new("the permission request is not active for this session")
                        })
                } else {
                    Err(AgentError::new("the agent has no session"))
                };
                self.sync_permissions();
                let _ = reply.send(result);
            }
            ClientCommand::ListSessions { reply } => {
                let _ = reply.send(self.request_session_listing().await);
            }
            ClientCommand::ListSessionsPage { request, reply } => {
                self.request_session_page(request, reply).await;
            }
            ClientCommand::ListAvailableCommands { reply } => {
                if let Err(error) = self.connected().await {
                    let _ = reply.send(Err(error));
                    return ControlFlow::Continue(());
                }
                let Some(live) = self.connection.as_ref() else {
                    let _ = reply.send(Err(AgentError::new("the connection is gone")));
                    return ControlFlow::Continue(());
                };
                let to = live.to().clone();
                let cwd = self.working_dir.clone();
                tokio::spawn(async move {
                    let result = crate::acp::list_available_commands(&to, cwd)
                        .await
                        .map(|commands| commands.into_iter().map(Command::from_acp).collect())
                        .map_err(AgentError::from_any);
                    let _ = reply.send(result);
                });
            }
            ClientCommand::Providers { action, reply } => {
                if let Err(error) = self.connected().await {
                    let _ = reply.send(Err(error.message().to_owned()));
                    return ControlFlow::Continue(());
                }
                let Some(live) = self.connection.as_ref() else {
                    let _ = reply.send(Err("the connection is gone".to_owned()));
                    return ControlFlow::Continue(());
                };
                let to = live.to().clone();
                tokio::spawn(async move {
                    let _ = reply.send(crate::acp::apply_providers(&to, action).await);
                });
            }
            ClientCommand::Open { session, reply } => match self.connected().await {
                Ok(()) => {
                    let agent = self.open(session);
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
                self.submit_turn(agent, submission, reply).await;
            }
            ClientCommand::Cancel { agent, reply } => {
                let Some(entry) = self.agents.get_mut(&agent) else {
                    let _ = reply.send(Err(AgentError::new("the agent is gone")));
                    return ControlFlow::Continue(());
                };
                let session = entry.state.session_id().cloned();
                match entry.state.cancel() {
                    Ok(transition) => {
                        if let Some(session) = session {
                            self.queue.cancel_for_session(&session);
                        }
                        self.sync_permissions();
                        let _ = reply.send(Ok(()));
                        self.apply_transition(agent, transition, FollowUps::Dispatch);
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
                    return ControlFlow::Continue(());
                }
                let Some(entry) = self.agents.get_mut(&agent) else {
                    let _ = reply.send(Err(AgentError::new("the agent is gone")));
                    return ControlFlow::Continue(());
                };
                match entry.state.set_config_choice(config_id, value) {
                    Ok(transition) => {
                        let _ = reply.send(Ok(()));
                        self.apply_transition(agent, transition, FollowUps::Dispatch);
                    }
                    Err(error) => {
                        let _ = reply.send(Err(error));
                    }
                }
            }
            #[cfg(any(test, feature = "testing"))]
            ClientCommand::TestNotice { mail: item, reply } => {
                self.on_mail(item, FollowUps::Dispatch);
                let _ = reply.send(());
            }
            #[cfg(test)]
            ClientCommand::FailNextPromptCallback { queued_mail, reply } => {
                self.prompt_callback_fault_mail = Some(queued_mail);
                let _ = reply.send(());
            }
            #[cfg(test)]
            ClientCommand::FailNextConfigCallback { reply } => {
                self.fail_next_config_callback = true;
                let _ = reply.send(());
            }
        }
        ControlFlow::Continue(())
    }

    async fn submit_turn(
        &mut self,
        agent: AgentId,
        submission: Submission,
        reply: oneshot::Sender<Result<TurnReceipt, AgentError>>,
    ) {
        if let Err(error) = self.connected().await {
            let _ = reply.send(Err(error));
            return;
        }
        let Some(entry) = self.agents.get_mut(&agent) else {
            let _ = reply.send(Err(AgentError::new("the agent is gone")));
            return;
        };
        match entry.state.submit(submission) {
            Ok((receipt, transition)) => {
                let _ = reply.send(Ok(receipt));
                self.apply_transition(agent, transition, FollowUps::Dispatch);
            }
            Err(error) => {
                let _ = reply.send(Err(error));
            }
        }
    }

    async fn request_session_listing(&mut self) -> Result<(), AgentError> {
        self.connected().await?;
        self.register_session_listing(ListSessionsRequest::new(), None)
            .map_err(|_| AgentError::new("the connection is gone"))
    }

    async fn request_session_page(&mut self, request: SessionQuery, reply: SessionPageReply) {
        if let Err(error) = self.connected().await {
            let _ = reply.send(Err(error));
            return;
        }
        let _ = self.register_session_listing(request.to_acp(), Some(reply));
    }

    fn register_session_listing(
        &self,
        request: ListSessionsRequest,
        reply: Option<SessionPageReply>,
    ) -> Result<(), AgentError> {
        let live = self.connection.as_ref().expect("connected");
        let mail = self.mail.clone().expect("connected mailbox");
        let supported = live.supports_list();
        let reply = match (supported, reply) {
            (false, Some(reply)) => {
                let _ = reply.send(Err(AgentError::new(
                    "the backend does not advertise session listing",
                )));
                return Ok(());
            }
            (_, reply) => reply,
        };
        let sent = supported.then(|| live.to().send_request(request));
        Self::register_response_callback(sent, mail, |result| Outcome::Listed { result, reply })
    }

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
                    entry.publish(Transition::default().state_changed());
                }
                self.connection = Some(connection);
                self.mail = Some(mail);
                self.inbox = Some(inbox);
                Ok(())
            }
            Err(error) => {
                self.providers.on_failed(Some(error.clone()));
                let error = AgentError::new(error);
                self.finalize_connection_end(ConnectionEnd::InitializationFailed(error.clone()));
                Err(error)
            }
        }
    }

    fn open(&mut self, session: SessionId) -> Result<Agent, AgentError> {
        if let Some(agent) = self.sessions.get(&session).copied() {
            if let Some(handle) = self.agents.get(&agent).and_then(AgentEntry::handle) {
                let transition = match self.agents.get_mut(&agent) {
                    Some(entry) => entry.state.resume(),
                    None => Transition::default(),
                };
                self.apply_transition(agent, transition, FollowUps::Dispatch);
                return Ok(handle);
            }
            self.release(agent);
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
        entry.publish(Transition::default().state_changed());
        self.agents.insert(id, entry);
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
        self.apply_transition(id, transition, FollowUps::Dispatch);
        Ok(handle)
    }

    fn release(&mut self, agent: AgentId) {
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
        self.sync_permissions();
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
            self.sync_permissions();
            self.close_session(session);
        }
        Ok(())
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
        if let Some(agent) = self.sessions.get(&session).copied() {
            let transition = match self.agents.get_mut(&agent) {
                Some(entry) => entry.state.apply(notification.update),
                None => return,
            };
            self.apply_transition(agent, transition, follow_ups);
        } else if self.creating != 0
            && let SessionUpdate::AvailableCommandsUpdate(update) = notification.update
        {
            self.early_commands
                .insert(session, update.available_commands);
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
            Mail::DeviceCode(code) => self.providers.on_device_code(code),
            Mail::Outcome(outcome) => self.on_outcome(outcome, follow_ups),
        }
    }

    fn sync_permissions(&mut self) {
        for entry in self.agents.values_mut() {
            let view = entry
                .state
                .session_id()
                .and_then(|session| self.queue.view_for_session(session));
            if entry.state.snapshot().permission() != view.as_ref() {
                entry.state.set_permission(view);
                entry.publish(Transition::default().state_changed());
            }
        }
    }

    fn on_outcome(&mut self, outcome: Outcome, follow_ups: FollowUps) {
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
                if !self.agents.contains_key(&agent) {
                    if follow_ups == FollowUps::Dispatch
                        && let Ok(response) = result
                    {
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
                            self.apply_transition(agent, transition, follow_ups);
                        }
                    }
                    Err(error) => {
                        let transition = self
                            .agents
                            .get_mut(&agent)
                            .map(|entry| entry.state.abandon(AgentError::from_any(error)));
                        if let Some(transition) = transition {
                            self.apply_transition(agent, transition, follow_ups);
                        }
                    }
                }
            }
            Outcome::Loaded {
                agent,
                session,
                result,
            } => {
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
                            self.apply_transition(agent, transition, follow_ups);
                        }
                        self.sync_permissions();
                    }
                    Ok(_) => {
                        self.queue.cancel_for_session(&session);
                        self.sync_permissions();
                        if waiting.is_some_and(|id| self.agents.contains_key(&id)) {
                            self.load_for_waiting_agent(session, waiting, follow_ups);
                        } else if follow_ups == FollowUps::Dispatch {
                            self.close_session(session);
                        }
                    }
                    Err(error) => {
                        self.queue.cancel_for_session(&session);
                        self.sync_permissions();
                        if self.agents.contains_key(&agent) {
                            let transition = self
                                .agents
                                .get_mut(&agent)
                                .map(|entry| entry.state.abandon(AgentError::from_any(error)));
                            if let Some(transition) = transition {
                                self.apply_transition(agent, transition, follow_ups);
                            }
                        }
                        self.load_for_waiting_agent(session, waiting, follow_ups);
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
                let interrupted = result
                    .as_ref()
                    .err()
                    .is_some_and(agent_client_protocol::is_incoming_transport_closed);
                let transition = match self.agents.get_mut(&agent) {
                    Some(entry) if interrupted => entry.state.interrupt(turn),
                    Some(entry) => entry.state.finish(turn, result),
                    None => return,
                };
                self.apply_transition(agent, transition, follow_ups);
            }
            Outcome::Options { session, result } => {
                let Some(agent) = self.sessions.get(&session).copied() else {
                    return;
                };
                let transition = match (self.agents.get_mut(&agent), result) {
                    (Some(entry), Ok(response)) => {
                        entry.state.on_config_response(response.config_options)
                    }
                    (Some(entry), Err(error)) => entry.state.on_config_failure(error.to_string()),
                    (None, _) => return,
                };
                self.apply_transition(agent, transition, follow_ups);
            }
            Outcome::Listed { result, reply } => {
                if let Ok(response) = &result {
                    for session in &response.sessions {
                        self.dirs
                            .insert(session.session_id.clone(), session.cwd.clone());
                    }
                }
                if let Some(reply) = reply {
                    let _ = reply.send(
                        result
                            .map(SessionPage::from_acp)
                            .map_err(AgentError::from_any),
                    );
                } else {
                    let event = match result {
                        Ok(response) => ClientEvent::Listed(
                            response
                                .sessions
                                .into_iter()
                                .map(DomainSessionInfo::from_acp)
                                .collect(),
                        ),
                        Err(error) => ClientEvent::ListFailed(error.to_string()),
                    };
                    let _ = self.events.send(event);
                }
            }
        }
    }

    fn load_for_waiting_agent(
        &mut self,
        session: SessionId,
        waiting: Option<AgentId>,
        follow_ups: FollowUps,
    ) {
        let Some(agent) = waiting else {
            return;
        };
        if !self.agents.contains_key(&agent) {
            return;
        }
        let transition = Transition::default().request(Request::LoadSession { session });
        self.apply_transition(agent, transition, follow_ups);
    }

    fn close_session(&self, session: SessionId) {
        let Some(live) = self.connection.as_ref() else {
            return;
        };
        if !live.supports_close() {
            return;
        }
        live.to()
            .send_request(CloseSessionRequest::new(session))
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
        debug_assert!(self.connection.is_none());
        self.mail = None;
        self.inbox = None;
        self.creating = 0;
        self.early_commands.clear();
        self.loading.clear();
        let failure = match &end {
            ConnectionEnd::InitializationFailed(error) => Some(error),
            ConnectionEnd::Disconnected | ConnectionEnd::Shutdown => {
                self.providers.on_disconnected();
                None
            }
        };
        self.queue.clear();
        self.sync_permissions();

        for entry in self.agents.values_mut() {
            entry.state.set_capabilities(None);
            let status = entry.state.status();
            let transition = if matches!(end, ConnectionEnd::Shutdown) {
                let reason =
                    (!status.is_ready()).then(|| AgentError::new("the agent runtime shut down"));
                entry.state.disconnect(reason)
            } else {
                match status {
                    AgentStatus::Ready => Transition::default(),
                    AgentStatus::Creating | AgentStatus::Loading => entry.state.abandon(
                        failure
                            .cloned()
                            .unwrap_or_else(|| AgentError::new("the connection dropped")),
                    ),
                    _ => entry.state.disconnect(failure.cloned()),
                }
            };
            entry.publish(transition.state_changed());
        }
    }

    fn apply_transition(
        &mut self,
        agent: AgentId,
        mut transition: Transition,
        follow_ups: FollowUps,
    ) {
        loop {
            let request = transition.request.take();
            if let Some(entry) = self.agents.get(&agent) {
                entry.publish(transition);
            }
            if follow_ups == FollowUps::PublishOnly {
                return;
            }
            let Some(request) = request else { return };
            let result = self.dispatch_request(agent, &request);
            let Some(entry) = self.agents.get_mut(&agent) else {
                return;
            };
            transition = match result {
                Ok(()) => entry.state.record_prompt_handoff(&request),
                Err(DispatchError::NoPromptHandoff(error)) => {
                    entry.state.on_dispatch_failure(&request, error)
                }
                Err(DispatchError::UnobservableResponse(error)) => {
                    self.isolated_connection = self.connection.take();
                    let mut handoff = entry.state.record_prompt_handoff(&request);
                    handoff.merge(entry.state.disconnect(Some(error)));
                    handoff
                }
            };
        }
    }

    fn dispatch_request(&mut self, agent: AgentId, request: &Request) -> Result<(), DispatchError> {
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
                if self
                    .loading
                    .values()
                    .any(|loading| loading.agent == Some(agent))
                {
                    return Err(AgentError::new("the agent is starting a session").into());
                }
                let request = NewSessionRequest::new(self.working_dir.clone())
                    .meta(crate::acp::session_meta(provider.as_deref()));
                Self::register_response_callback::<NewSessionResponse>(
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
                let response_session = session.clone();
                let registered =
                    Self::register_response_callback(sent, mail, move |result| Outcome::Loaded {
                        agent,
                        session: response_session,
                        result,
                    });
                if registered.is_err() {
                    self.loading.remove(&session);
                }
                registered?;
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
                #[cfg(test)]
                if let Some(queued_mail) = self.prompt_callback_fault_mail.take() {
                    sent.detach();
                    mail.try_send(queued_mail).unwrap();
                    return Err(DispatchError::UnobservableResponse(AgentError::new(
                        "could not register the prompt result callback",
                    )));
                }
                Self::register_response_callback(Some(sent), mail, move |result| {
                    Outcome::TurnFinished {
                        session,
                        turn,
                        result,
                    }
                })
                .map_err(DispatchError::UnobservableResponse)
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
                #[cfg(test)]
                if std::mem::take(&mut self.fail_next_config_callback) {
                    sent.detach();
                    return Err(DispatchError::UnobservableResponse(AgentError::new(
                        "could not register the configuration result callback",
                    )));
                }
                Self::register_response_callback(Some(sent), mail, move |result| Outcome::Options {
                    session,
                    result,
                })
                .map_err(DispatchError::UnobservableResponse)
            }
            Request::Cancel { session } => {
                to.send_notification(CancelNotification::new(session.clone()))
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
            isolated_connection: None,
            #[cfg(test)]
            prompt_callback_fault_mail: None,
            #[cfg(test)]
            fail_next_config_callback: false,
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
    use crate::TurnOutcome;
    use crate::agent::StopReason;
    use crate::session::SessionId;
    use crate::testing::{BackendEvent, Command, TestClient, fixtures};
    use agent_client_protocol::schema::v1::{
        SessionId as AcpSessionId, StopReason as AcpStopReason,
    };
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
        let session = AcpSessionId::new("ready");
        let bound = ready.state.bind(session.clone(), Vec::new());
        ready.publish(bound);
        let (mut receipt, mut dispatched) =
            ready.state.submit(Submission::text("running")).unwrap();
        let request = dispatched.request.take().unwrap();
        ready.publish(dispatched);
        let handoff = ready.state.record_prompt_handoff(&request);
        ready.publish(handoff);
        runtime.sessions.insert(session.clone(), ready_id);
        runtime.agents.insert(ready_id, ready);

        let pending_id = runtime.next_agent();
        let (mut pending, pending_handle) =
            AgentEntry::new(pending_id, ModelConfig::default(), commands);
        let (mut pending_receipt, _) = pending
            .state
            .submit(Submission::text("held for creation"))
            .unwrap();
        runtime.agents.insert(pending_id, pending);
        runtime.creating = 1;

        let (mail, inbox) = async_channel::unbounded();
        runtime.inbox = Some(inbox);
        mail.try_send(Mail::Outcome(Outcome::Created {
            agent: pending_id,
            result: Ok(NewSessionResponse::new(AcpSessionId::new("created"))),
        }))
        .unwrap();
        mail.try_send(Mail::Outcome(Outcome::TurnFinished {
            session,
            turn: receipt.id,
            result: Ok(PromptResponse::new(AcpStopReason::EndTurn)),
        }))
        .unwrap();

        let (reply, mut stopped) = oneshot::channel();
        assert!(
            runtime
                .handle_command(ClientCommand::Shutdown { reply })
                .await
                .is_break()
        );
        stopped.try_recv().unwrap();
        assert_eq!(
            receipt.outcome.try_recv().unwrap(),
            TurnOutcome::Completed(StopReason::EndTurn)
        );
        let TurnOutcome::Rejected(rejection) = pending_receipt.outcome.try_recv().unwrap() else {
            panic!("session creation must not dispatch the held prompt during shutdown");
        };
        assert_eq!(rejection.submission.input_text(), "held for creation");
        assert_eq!(rejection.error.message(), "the agent runtime shut down");
        assert!(pending_handle.transcript().messages().is_empty());
        assert_eq!(ready_handle.snapshot().completed_turns(), 1);
        assert_eq!(
            ready_handle.snapshot().outcome(),
            Some(&TurnOutcome::Completed(StopReason::EndTurn))
        );
    }

    #[tokio::test]
    async fn a_missing_prompt_callback_isolates_the_connection_before_retry() {
        let backend = TestClient::start();
        let agent = backend.open_session("affected").await;
        let other = backend.open_session("other").await;
        let other_turn = other
            .submit(Submission::text("concurrent turn"))
            .await
            .unwrap();
        assert!(
            matches!(backend.next().await, Command::Prompt { session, .. } if session == SessionId::new("other"))
        );
        let (permission, mut decision) = fixtures::permission("other");
        backend
            .feed(BackendEvent::Permission(Box::new(permission)))
            .await;
        decision.assert_pending();

        let old_mail = backend.connection_mail();
        backend
            .fail_next_prompt_callback_with_queued_mail(Mail::Outcome(Outcome::TurnFinished {
                session: AcpSessionId::new("other"),
                turn: other_turn.id(),
                result: Ok(PromptResponse::new(AcpStopReason::MaxTokens)),
            }))
            .await;
        let turn = agent
            .submit(Submission::text("uncertain prompt"))
            .await
            .unwrap();
        assert_eq!(
            timeout(DEADLINE, turn.result()).await.unwrap().unwrap(),
            TurnOutcome::Interrupted
        );
        let snapshot = agent.snapshot();
        assert_eq!(snapshot.completed_turns(), 1);
        assert!(snapshot.rejection().is_none());
        assert_eq!(agent.transcript().messages()[0].text(), "uncertain prompt");

        let retry = agent.submit(Submission::text("new prompt")).await.unwrap();
        assert_eq!(backend.connection_count(), 2);
        let late_chunk = SessionNotification::new(
            AcpSessionId::new("affected"),
            SessionUpdate::AgentMessageChunk(agent_client_protocol::schema::v1::ContentChunk::new(
                "stale answer".into(),
            )),
        );
        assert!(matches!(
            old_mail.try_send(Mail::Session(Box::new(late_chunk))),
            Err(async_channel::TrySendError::Closed(_))
        ));
        let other_outcome = TurnOutcome::Completed(StopReason::MaxTokens);
        assert_eq!(
            timeout(DEADLINE, other_turn.result())
                .await
                .unwrap()
                .unwrap(),
            other_outcome
        );
        assert_eq!(other.snapshot().outcome(), Some(&other_outcome));
        assert_eq!(other.snapshot().completed_turns(), 1);
        decision.assert_cancelled();

        let mut command = backend.next().await;
        if let Command::Prompt { session, content } = command {
            assert_eq!(session, SessionId::new("affected"));
            assert_eq!(content, vec!["uncertain prompt".into()]);
            command = backend.next().await;
        }
        assert!(matches!(command, Command::Load { id, .. } if id == SessionId::new("affected")));
        backend
            .feed(BackendEvent::Session(
                crate::testing::SessionEvent::Loaded {
                    id: SessionId::new("affected"),
                    options: vec![],
                },
            ))
            .await;
        assert_eq!(
            backend.next().await,
            Command::Prompt {
                session: SessionId::new("affected"),
                content: vec!["new prompt".into()]
            }
        );
        let messages = agent.transcript().messages();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].text(), "new prompt");
        assert_eq!(agent.snapshot().completed_turns(), 1);

        timeout(DEADLINE, backend.client().shutdown())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            timeout(DEADLINE, retry.result()).await.unwrap().unwrap(),
            TurnOutcome::Interrupted
        );
        assert_eq!(agent.snapshot().completed_turns(), 2);
    }
}
