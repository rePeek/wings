use crate::acp::{Connection, PendingPermission};
use crate::agent::{Agent, AgentStatus};
use crate::client::Mail;
use crate::client::{AgentClient, AgentRuntime, ClientCommand};
use crate::content::Content;
use crate::model::ModelConfig;
use crate::options::{AgentOptions, McpServerConfig};
use crate::permission::PermissionQueue;
use crate::session::{
    ConfigOption, SessionId as DomainSessionId, SessionInfo as DomainSessionInfo,
    SessionPage as DomainSessionPage, SessionQuery as DomainSessionQuery,
};
use crate::submission::Submission;
use crate::update::AgentUpdate;
use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::schema::v1::{
    AgentCapabilities, CancelNotification, CloseSessionRequest, InitializeRequest,
    InitializeResponse, ListSessionsRequest, ListSessionsResponse, LoadSessionRequest,
    LoadSessionResponse, NewSessionRequest, NewSessionResponse, PromptCapabilities, PromptRequest,
    PromptResponse, SessionCapabilities, SessionCloseCapabilities, SessionConfigOption,
    SessionConfigOptionValue, SessionId, SessionListCapabilities, SessionNotification,
    SetSessionConfigOptionRequest, SetSessionConfigOptionResponse,
};
use agent_client_protocol::{Agent as AgentRole, Channel, Error};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::runtime::Runtime;
use tokio::sync::oneshot;

enum Reply {
    Created {
        id: SessionId,
        options: Vec<SessionConfigOption>,
    },
    Loaded {
        options: Vec<SessionConfigOption>,
    },
    #[cfg(test)]
    LoadAfterPermissionDenial,
    Listed(ListSessionsResponse),
    Prompt(Result<PromptResponse, Error>),
    Config(Result<Vec<SessionConfigOption>, Error>),
    PromptStream {
        chunks: Vec<String>,
        result: Result<PromptResponse, Error>,
    },
    Failed(String),
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum Kind {
    New,
    Load,
    List,
    Prompt,
    Config,
}

type Answers = Arc<Mutex<HashMap<Kind, VecDeque<oneshot::Sender<Reply>>>>>;

#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    New {
        working_dir: PathBuf,
        mcp_servers: Vec<McpServerConfig>,
    },
    List,
    ListPage(DomainSessionQuery),
    Load {
        id: DomainSessionId,
        working_dir: PathBuf,
        mcp_servers: Vec<McpServerConfig>,
    },
    Prompt {
        session: DomainSessionId,
        content: Vec<Content>,
    },
    SetConfigOption {
        session: DomainSessionId,
        config_id: String,
        value: SessionConfigOptionValue,
    },
    Cancel(DomainSessionId),
    Close(DomainSessionId),
}

pub enum ConnectionEvent {
    Disconnected,
}

pub enum SessionEvent {
    Created {
        id: DomainSessionId,
        options: Vec<ConfigOption>,
    },
    Loaded {
        id: DomainSessionId,
        options: Vec<ConfigOption>,
    },
    Update(Box<SessionNotification>),
    Finished {
        id: DomainSessionId,
        result: Result<PromptResponse, Error>,
    },
    CreateFailed {
        message: String,
    },
    LoadFailed {
        id: DomainSessionId,
        message: String,
    },
    ListFailed {
        message: String,
    },
    ConfigOptions {
        id: DomainSessionId,
        options: Vec<ConfigOption>,
    },
    ConfigFailed {
        id: DomainSessionId,
        message: String,
    },
    Listed {
        sessions: Vec<DomainSessionInfo>,
    },
    ListedPage(DomainSessionPage),
}

pub enum BackendEvent {
    Connection(ConnectionEvent),
    Session(SessionEvent),
    Permission(Box<PendingPermission>),
}

pub struct TestClient {
    client: AgentClient,
    calls: async_channel::Receiver<Command>,
    answers: Arc<Mutex<Answers>>,
    fake: Arc<Mutex<Vec<tokio::task::JoinHandle<()>>>>,
    #[cfg(test)]
    connection_mail: Arc<Mutex<Option<async_channel::Sender<Mail>>>>,
    runtime: Option<Runtime>,
}

impl TestClient {
    pub fn start() -> Self {
        Self::with_capabilities(
            AgentCapabilities::new()
                .load_session(true)
                .prompt_capabilities(
                    PromptCapabilities::new()
                        .image(true)
                        .audio(true)
                        .embedded_context(true),
                )
                .session_capabilities(
                    SessionCapabilities::new()
                        .list(SessionListCapabilities::new())
                        .close(SessionCloseCapabilities::new()),
                ),
        )
    }

    pub fn with_capabilities(capabilities: AgentCapabilities) -> Self {
        let runtime = tokio::runtime::Handle::try_current().is_err().then(|| {
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .expect("a runtime for the test client")
        });
        let handle = match &runtime {
            Some(runtime) => runtime.handle().clone(),
            None => tokio::runtime::Handle::current(),
        };

        let (commands, mailbox) = async_channel::unbounded();
        let queue = PermissionQueue::new();
        let (calls, call_rx) = async_channel::unbounded();
        let answers = Arc::new(Mutex::new(Answers::default()));
        let fake_task: Arc<Mutex<Vec<tokio::task::JoinHandle<()>>>> = Arc::default();
        #[cfg(test)]
        let connection_mail = Arc::new(Mutex::new(None));

        let connect: crate::client::Connect = {
            let calls = calls.clone();
            let answers = answers.clone();
            let tasks = fake_task.clone();
            let spawned = handle.clone();
            #[cfg(test)]
            let connection_mail = connection_mail.clone();
            Arc::new(move |mail| {
                #[cfg(test)]
                connection_mail.lock().unwrap().replace(mail.clone());
                let calls = calls.clone();
                let connection_answers = Answers::default();
                *answers.lock().expect("connection answers") = connection_answers.clone();
                let tasks = tasks.clone();
                let spawned = spawned.clone();
                let capabilities = capabilities.clone();
                Box::pin(async move {
                    let (client_side, agent_side) = Channel::duplex();
                    let fake = spawned.spawn(async move {
                        let _ = serve(agent_side, calls, connection_answers, capabilities).await;
                    });
                    tasks.lock().expect("fake task").push(fake);
                    Connection::open_with(client_side, mail).await
                })
            })
        };
        let actor = AgentRuntime::for_testing(connect, commands.clone(), queue);
        handle.spawn(actor.run(mailbox));

        Self {
            client: AgentClient::from_parts(commands, handle.clone()),
            calls: call_rx,
            answers,
            fake: fake_task,
            #[cfg(test)]
            connection_mail,
            runtime,
        }
    }

    pub fn client(&self) -> &AgentClient {
        &self.client
    }

    #[cfg(test)]
    pub(crate) fn connection_mail(&self) -> async_channel::Sender<Mail> {
        self.connection_mail.lock().unwrap().clone().unwrap()
    }

    #[cfg(test)]
    pub(crate) async fn fail_next_prompt_callback_with_queued_mail(&self, queued_mail: Mail) {
        let (reply, ready) = oneshot::channel();
        self.client
            .commands_for_tests()
            .send(ClientCommand::FailNextPromptCallback { queued_mail, reply })
            .await
            .unwrap();
        ready.await.unwrap();
    }

    #[cfg(test)]
    pub(crate) async fn fail_next_config_callback(&self) {
        let (reply, ready) = oneshot::channel();
        self.client
            .commands_for_tests()
            .send(ClientCommand::FailNextConfigCallback { reply })
            .await
            .unwrap();
        ready.await.unwrap();
    }

    #[cfg(test)]
    pub(crate) fn connection_count(&self) -> usize {
        self.fake.lock().expect("fake tasks").len()
    }

    pub async fn create(&self) -> Agent {
        self.create_with(ModelConfig::default()).await
    }

    pub async fn create_with(&self, options: impl Into<AgentOptions>) -> Agent {
        self.client.create_with(options).await.expect("an agent")
    }

    pub async fn open_session(&self, id: &str) -> Agent {
        self.open_session_with(id, Vec::new()).await
    }

    pub async fn open_session_with(&self, id: &str, options: Vec<ConfigOption>) -> Agent {
        let agent = self.request_session(id).await;
        self.load_request().await;
        self.feed(BackendEvent::Session(SessionEvent::Loaded {
            id: DomainSessionId::new(id),
            options,
        }))
        .await;
        self.wait_status(&agent, AgentStatus::Idle).await;
        agent
    }

    pub async fn request_session(&self, id: &str) -> Agent {
        self.client.open(id).await.expect("an agent")
    }

    pub async fn prompt(&self, agent: &Agent, text: &str) {
        agent
            .submit(Submission::text(text))
            .await
            .expect("the submission is accepted");
    }

    pub async fn prompt_blocks(&self, agent: &Agent, content: Vec<Content>) {
        agent
            .submit(Submission {
                input: content,
                ..Submission::default()
            })
            .await
            .expect("the submission is accepted");
    }

    pub async fn feed(&self, event: BackendEvent) {
        match event {
            BackendEvent::Connection(ConnectionEvent::Disconnected) => self.disconnect(),
            BackendEvent::Permission(permission) => {
                let (reply, handled) = oneshot::channel();
                let _ = self
                    .client
                    .commands_for_tests()
                    .send(ClientCommand::TestNotice {
                        mail: Mail::Permission(permission),
                        reply,
                    })
                    .await;
                let _ = handled.await;
            }
            BackendEvent::Session(event) => self.feed_session(event).await,
        }
    }

    #[cfg(test)]
    pub(crate) fn finish_load_after_permission_denial(&self) {
        self.answer(Kind::Load, Reply::LoadAfterPermissionDenial);
    }

    pub fn stream_then_finish(&self, chunks: &[&str], result: Result<PromptResponse, Error>) {
        self.answer(
            Kind::Prompt,
            Reply::PromptStream {
                chunks: chunks.iter().map(|&chunk| chunk.to_owned()).collect(),
                result,
            },
        );
    }

    pub fn feed_blocking(&self, event: BackendEvent) {
        self.block_on(self.feed(event));
    }

    async fn feed_session(&self, event: SessionEvent) {
        match event {
            SessionEvent::Update(notification) => {
                let (reply, handled) = oneshot::channel();
                let _ = self
                    .client
                    .commands_for_tests()
                    .send(ClientCommand::TestNotice {
                        mail: Mail::Session(notification),
                        reply,
                    })
                    .await;
                let _ = handled.await;
            }
            SessionEvent::Created { id, options } => {
                self.answer(
                    Kind::New,
                    Reply::Created {
                        id: id.to_acp(),
                        options: options.into_iter().map(|o| o.to_acp()).collect(),
                    },
                );
            }
            SessionEvent::CreateFailed { message } => self.fail(Kind::New, message),
            SessionEvent::Loaded { id, options } => {
                let _ = id;
                self.answer(
                    Kind::Load,
                    Reply::Loaded {
                        options: options.into_iter().map(|o| o.to_acp()).collect(),
                    },
                );
            }
            SessionEvent::LoadFailed { id, message } => {
                let _ = id;
                self.fail(Kind::Load, message);
            }
            SessionEvent::Finished { id, result } => {
                let _ = id;
                self.answer(Kind::Prompt, Reply::Prompt(result));
            }
            SessionEvent::ConfigOptions { id, options } => {
                let _ = id;
                self.answer(
                    Kind::Config,
                    Reply::Config(Ok(options.into_iter().map(|o| o.to_acp()).collect())),
                );
            }
            SessionEvent::ConfigFailed { id, message } => {
                let _ = id;
                self.fail(Kind::Config, message);
            }
            SessionEvent::Listed { sessions } => {
                self.answer(
                    Kind::List,
                    Reply::Listed(ListSessionsResponse::new(
                        sessions.iter().map(DomainSessionInfo::to_acp).collect(),
                    )),
                );
            }
            SessionEvent::ListedPage(page) => {
                self.answer(Kind::List, Reply::Listed(page.to_acp()));
            }
            SessionEvent::ListFailed { message } => self.fail(Kind::List, message),
        }
    }

    fn answer(&self, kind: Kind, reply: Reply) {
        if let Some(answer) = self.take(kind) {
            let _ = answer.send(reply);
        }
    }

    fn fail(&self, kind: Kind, message: String) {
        if let Some(answer) = self.take(kind) {
            let _ = answer.send(Reply::Failed(message));
        }
    }

    fn take(&self, kind: Kind) -> Option<oneshot::Sender<Reply>> {
        let queue = self.answers.lock().expect("answers").clone();
        let mut answers = queue.lock().expect("queue");
        answers.get_mut(&kind).and_then(VecDeque::pop_front)
    }

    fn disconnect(&self) {
        for fake in self.fake.lock().expect("fake task").drain(..) {
            fake.abort();
        }
    }

    pub fn commands(&self) -> &async_channel::Receiver<Command> {
        &self.calls
    }

    pub async fn next(&self) -> Command {
        tokio::time::timeout(Duration::from_secs(2), self.calls.recv())
            .await
            .expect("a command within 2s")
            .expect("the command channel is open")
    }

    pub fn next_blocking(&self) -> Command {
        self.block_on(self.next())
    }

    pub async fn create_request(&self) -> () {
        match self.next().await {
            Command::New { .. } => (),
            other => panic!("expected a create request, got {other:?}"),
        }
    }

    pub fn create_request_blocking(&self) {
        self.block_on(self.create_request())
    }

    pub async fn load_request(&self) {
        match self.next().await {
            Command::Load { .. } => (),
            other => panic!("expected a load request, got {other:?}"),
        }
    }

    pub fn load_request_blocking(&self) {
        self.block_on(self.load_request())
    }

    pub async fn wait(&self, agent: &Agent, reached: impl Fn(&AgentUpdate) -> bool) {
        let mut watch = agent.watch();
        for _ in 0..500 {
            if reached(&watch.borrow_and_update()) {
                return;
            }
            if tokio::time::timeout(Duration::from_millis(20), watch.changed())
                .await
                .is_err()
            {
                continue;
            }
        }
        panic!(
            "the agent did not reach the expected state: {:?}",
            agent.current()
        );
    }

    pub async fn wait_status(&self, agent: &Agent, status: AgentStatus) {
        self.wait(agent, |update| update.agent.status() == status)
            .await;
    }

    pub fn wait_blocking(&self, agent: &Agent, reached: impl Fn(&AgentUpdate) -> bool) {
        self.block_on(self.wait(agent, reached));
    }

    fn block_on<F: std::future::Future>(&self, future: F) -> F::Output {
        let Some(runtime) = &self.runtime else {
            panic!("this test client shares the test's runtime; use the async form");
        };
        runtime.block_on(future)
    }

    pub fn record(&self, agent: &Agent) -> Arc<Mutex<Vec<Arc<AgentUpdate>>>> {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = seen.clone();
        let mut updates = agent.watch();
        let task = async move {
            loop {
                if updates.changed().await.is_err() {
                    return;
                }
                let update = updates.borrow_and_update().clone();
                sink.lock().expect("updates").push(update);
            }
        };
        match &self.runtime {
            Some(runtime) => {
                runtime.spawn(task);
            }
            None => {
                tokio::spawn(task);
            }
        }
        seen
    }
}

async fn serve(
    transport: Channel,
    calls: async_channel::Sender<Command>,
    answers: Answers,
    capabilities: AgentCapabilities,
) -> Result<(), Error> {
    fn slot(answers: &Answers, kind: Kind) -> oneshot::Receiver<Reply> {
        let (answer, reply) = oneshot::channel();
        answers
            .lock()
            .expect("answers")
            .entry(kind)
            .or_default()
            .push_back(answer);
        reply
    }

    fn refused(message: String) -> Error {
        agent_client_protocol::util::internal_error(message)
    }

    let new_calls = calls.clone();
    let new_answers = answers.clone();
    let load_calls = calls.clone();
    let load_answers = answers.clone();
    let list_calls = calls.clone();
    let list_answers = answers.clone();
    let prompt_calls = calls.clone();
    let prompt_answers = answers.clone();
    let config_calls = calls.clone();
    let config_answers = answers.clone();
    let cancel_calls = calls.clone();
    let close_calls = calls;

    AgentRole
        .builder()
        .on_receive_request(
            async move |_request: InitializeRequest, responder, _cx| {
                responder.respond(
                    InitializeResponse::new(ProtocolVersion::V1).agent_capabilities(capabilities.clone()),
                )
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |request: NewSessionRequest, responder, cx| {
                assert!(
                    request.meta.is_none(),
                    "session/new must not carry custom meta"
                );
                let reply = slot(&new_answers, Kind::New);
                let _ = new_calls.try_send(Command::New {
                    working_dir: request.cwd,
                    mcp_servers: request
                        .mcp_servers
                        .into_iter()
                        .filter_map(McpServerConfig::from_acp)
                        .collect(),
                });
                cx.spawn(async move {
                    match reply.await {
                        Ok(Reply::Created { id, options }) => responder
                            .respond(NewSessionResponse::new(id).config_options(options))
                            .map_err(Error::into_internal_error),
                        Ok(Reply::Failed(message)) => {
                            responder.respond_with_error(refused(message))
                        }
                        _ => responder.respond_with_error(refused("no session".to_owned())),
                    }
                })?;
                Ok(())
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |request: LoadSessionRequest, responder, cx| {
                let reply = slot(&load_answers, Kind::Load);
                let _ = load_calls.try_send(Command::Load {
                    id: DomainSessionId::from_acp(&request.session_id),
                    working_dir: request.cwd,
                    mcp_servers: request
                        .mcp_servers
                        .into_iter()
                        .filter_map(McpServerConfig::from_acp)
                        .collect(),
                });
                #[cfg(test)]
                let (connection, session) = (cx.clone(), request.session_id);
                cx.spawn(async move {
                    match reply.await {
                        Ok(Reply::Loaded { options }) => responder
                            .respond(LoadSessionResponse::new().config_options(options))
                            .map_err(Error::into_internal_error),
                        Ok(Reply::Failed(message)) => {
                            responder.respond_with_error(refused(message))
                        }
                        #[cfg(test)]
                        Ok(Reply::LoadAfterPermissionDenial) => {
                            use agent_client_protocol::schema::v1::{
                                RequestPermissionOutcome, RequestPermissionRequest, ToolCallUpdate,
                                ToolCallUpdateFields,
                            };
                            let result = connection
                                .send_request(RequestPermissionRequest::new(
                                    session,
                                    ToolCallUpdate::new("restore", ToolCallUpdateFields::default()),
                                    vec![],
                                ))
                                .block_task()
                                .await?;
                            if result.outcome == RequestPermissionOutcome::Cancelled {
                                responder.respond(LoadSessionResponse::new())
                            } else {
                                responder.respond_with_error(refused("expected permission denial".into()))
                            }
                        }
                        _ => responder.respond_with_error(refused("no history".to_owned())),
                    }
                })?;
                Ok(())
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |request: ListSessionsRequest, responder, cx| {
                let reply = slot(&list_answers, Kind::List);
                let call = if request == ListSessionsRequest::new() {
                    Command::List
                } else {
                    Command::ListPage(DomainSessionQuery::from_acp(request))
                };
                let _ = list_calls.try_send(call);
                cx.spawn(async move {
                    match reply.await {
                        Ok(Reply::Listed(page)) => responder
                            .respond(page)
                            .map_err(Error::into_internal_error),
                        Ok(Reply::Failed(message)) => {
                            responder.respond_with_error(refused(message))
                        }
                        _ => responder.respond_with_error(refused("no listing".to_owned())),
                    }
                })?;
                Ok(())
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |request: PromptRequest, responder, cx| {
                let reply = slot(&prompt_answers, Kind::Prompt);
                let session = request.session_id.clone();
                let _ = prompt_calls.try_send(Command::Prompt {
                    session: DomainSessionId::from_acp(&request.session_id),
                    content: request.prompt.into_iter().filter_map(Content::from_acp).collect(),
                });
                let connection = cx.clone();
                cx.spawn(async move {
                    match reply.await {
                        Ok(Reply::PromptStream { chunks, result }) => {
                            for chunk in chunks {
                                let notification = SessionNotification::new(
                                    session.clone(),
                                    agent_client_protocol::schema::v1::SessionUpdate::AgentMessageChunk(
                                        agent_client_protocol::schema::v1::ContentChunk::new(
                                            chunk.into(),
                                        ),
                                    ),
                                );
                                connection.send_notification(notification)
                                    .map_err(Error::into_internal_error)?;
                            }
                            match result {
                                Ok(response) => responder.respond(response),
                                Err(error) => responder.respond_with_error(error),
                            }
                        }
                        Ok(Reply::Prompt(Ok(response))) => responder
                            .respond(response)
                            .map_err(Error::into_internal_error),
                        Ok(Reply::Prompt(Err(error))) => responder.respond_with_error(error),
                        Ok(Reply::Failed(message)) => {
                            responder.respond_with_error(refused(message))
                        }
                        _ => responder.respond_with_error(refused("the turn failed".to_owned())),
                    }
                })?;
                Ok(())
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |request: SetSessionConfigOptionRequest, responder, cx| {
                let reply = slot(&config_answers, Kind::Config);
                let _ = config_calls.try_send(Command::SetConfigOption {
                    session: DomainSessionId::from_acp(&request.session_id),
                    config_id: request.config_id.to_string(),
                    value: request.value,
                });
                cx.spawn(async move {
                    match reply.await {
                        Ok(Reply::Config(Ok(options))) => responder
                            .respond(SetSessionConfigOptionResponse::new(options))
                            .map_err(Error::into_internal_error),
                        Ok(Reply::Config(Err(error))) => responder.respond_with_error(error),
                        Ok(Reply::Failed(message)) => {
                            responder.respond_with_error(refused(message))
                        }
                        _ => responder.respond_with_error(refused("the change failed".to_owned())),
                    }
                })?;
                Ok(())
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_notification(
            async move |notification: CancelNotification, _cx| {
                let _ = cancel_calls.try_send(Command::Cancel(DomainSessionId::from_acp(
                    &notification.session_id,
                )));
                Ok(())
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .on_receive_request(
            async move |request: CloseSessionRequest, responder, _cx| {
                let _ = close_calls.try_send(Command::Close(DomainSessionId::from_acp(
                    &request.session_id,
                )));
                responder.respond(agent_client_protocol::schema::v1::CloseSessionResponse::new())
            },
            agent_client_protocol::on_receive_request!(),
        )
        .connect_to(transport)
        .await
}

pub fn prompt_text(content: &[Content]) -> String {
    content
        .iter()
        .filter_map(|block| match block {
            Content::Text(text) => Some(text.clone()),
            _ => None,
        })
        .collect()
}

pub mod fixtures {
    use super::*;
    use agent_client_protocol::schema::v1::{
        PermissionOption, PermissionOptionKind, RequestPermissionRequest,
        RequestPermissionResponse, ToolCallUpdate, ToolCallUpdateFields,
    };

    pub struct PermissionReply(oneshot::Receiver<RequestPermissionResponse>);

    impl PermissionReply {
        pub fn assert_selected(&mut self, id: &str) {
            assert_eq!(
                self.0.try_recv().expect("an answer").outcome,
                agent_client_protocol::schema::v1::RequestPermissionOutcome::Selected(
                    agent_client_protocol::schema::v1::SelectedPermissionOutcome::new(
                        id.to_owned()
                    )
                )
            );
        }

        pub fn assert_pending(&mut self) {
            assert_eq!(
                self.0.try_recv(),
                Err(oneshot::error::TryRecvError::Empty),
                "the agent must still be waiting"
            );
        }

        pub fn assert_cancelled(&mut self) {
            assert_eq!(
                self.0.try_recv().expect("an answer").outcome,
                agent_client_protocol::schema::v1::RequestPermissionOutcome::Cancelled
            );
        }
    }

    pub fn permission(session: &str) -> (PendingPermission, PermissionReply) {
        let request = RequestPermissionRequest::new(
            SessionId::new(session),
            ToolCallUpdate::new("tool", ToolCallUpdateFields::default()),
            vec![
                PermissionOption::new("allow", "Allow once", PermissionOptionKind::AllowOnce),
                PermissionOption::new("reject", "Reject", PermissionOptionKind::RejectOnce),
            ],
        );
        let (reply, response) = oneshot::channel();
        (
            PendingPermission::for_testing(request, reply),
            PermissionReply(response),
        )
    }
}
