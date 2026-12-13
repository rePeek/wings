//! A client driven by a test instead of by a Goose process.
//!
//! The runtime is the real one: it opens a real ACP connection and sends real
//! requests. The counterpart is an in-process agent that forwards every request
//! to the test, which answers it the way a scripted Goose would. Tests therefore
//! drive the protocol the runtime actually speaks, without a process or a model.

pub use crate::acp::{Defaults, ProviderAction, ProviderSetup};

use crate::acp::{Connection, PendingPermission};
use crate::agent::{Agent, AgentEvent, AgentSnapshot, AgentStatus};
use crate::client::Mail;
use crate::client::{AgentClient, AgentRuntime, ClientCommand};
use crate::model::ModelConfig;
use crate::permission::PermissionQueue;
use crate::provider::Providers;
use crate::submission::Submission;
use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::schema::v1::{
    AgentCapabilities, CancelNotification, CloseSessionRequest, ContentBlock, InitializeRequest,
    InitializeResponse, ListSessionsRequest, ListSessionsResponse, LoadSessionRequest,
    LoadSessionResponse, NewSessionRequest, NewSessionResponse, PromptCapabilities, PromptRequest,
    PromptResponse, SessionCapabilities, SessionCloseCapabilities, SessionConfigOption,
    SessionConfigOptionValue, SessionId, SessionInfo, SessionListCapabilities, SessionNotification,
    SetSessionConfigOptionRequest, SetSessionConfigOptionResponse,
};
use agent_client_protocol::{Agent as AgentRole, Channel, Error};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::runtime::Runtime;
use tokio::sync::{broadcast, oneshot};

/// What the test owes one request.
enum Reply {
    Created {
        id: SessionId,
        options: Vec<SessionConfigOption>,
    },
    Loaded {
        options: Vec<SessionConfigOption>,
    },
    Listed(ListSessionsResponse),
    Prompt(Result<PromptResponse, Error>),
    Config(Result<Vec<SessionConfigOption>, Error>),
    /// A prompt the agent answers after streaming these chunks, so a test can
    /// exercise the order between a turn's chunks and its response.
    PromptStream {
        chunks: Vec<String>,
        result: Result<PromptResponse, Error>,
    },
    /// The agent refused the request; the message reaches the caller.
    Failed(String),
}

/// The kinds of request a test answers, so an event finds the right one.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum Kind {
    New,
    Load,
    List,
    Prompt,
    Config,
}

/// The replies the test has not given yet, oldest first per kind.
type Answers = Arc<Mutex<HashMap<Kind, VecDeque<oneshot::Sender<Reply>>>>>;

/// One protocol request, as the runtime sent it.
#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    New {
        working_dir: PathBuf,
        /// Goose picks the session's provider from this before it starts it.
        provider: Option<String>,
    },
    List,
    ListPage(ListSessionsRequest),
    Load {
        id: SessionId,
        working_dir: PathBuf,
    },
    Prompt {
        session: SessionId,
        content: Vec<ContentBlock>,
    },
    SetConfigOption {
        session: SessionId,
        config_id: String,
        value: SessionConfigOptionValue,
    },
    Cancel(SessionId),
    Close(SessionId),
}

/// What a connection told the runtime.
pub enum ConnectionEvent {
    /// The agent process is gone. Sessions keep their transcript but cannot answer.
    Disconnected,
}

/// What happened to a session or to one of its turns.
pub enum SessionEvent {
    Created {
        id: SessionId,
        options: Vec<SessionConfigOption>,
    },
    Loaded {
        id: SessionId,
        options: Vec<SessionConfigOption>,
    },
    /// Streamed content, or history while a session is loading.
    Update(Box<SessionNotification>),
    Finished {
        id: SessionId,
        result: Result<PromptResponse, Error>,
    },
    CreateFailed {
        message: String,
    },
    LoadFailed {
        id: SessionId,
        message: String,
    },
    ListFailed {
        message: String,
    },
    ConfigOptions {
        id: SessionId,
        options: Vec<SessionConfigOption>,
    },
    ConfigFailed {
        id: SessionId,
        message: String,
    },
    Listed {
        sessions: Vec<SessionInfo>,
    },
    ListedPage(ListSessionsResponse),
}

/// Everything a test can feed the runtime, grouped by who acts on it.
pub enum BackendEvent {
    Connection(ConnectionEvent),
    Session(SessionEvent),
    Permission(Box<PendingPermission>),
}

/// An `AgentClient` whose agent is an in-process counterpart.
pub struct TestClient {
    client: AgentClient,
    calls: async_channel::Receiver<Command>,
    answers: Answers,
    fake: Arc<Mutex<Vec<tokio::task::JoinHandle<()>>>>,
    /// The runtime this harness drives. It is only owned when the caller is not
    /// already inside one, which is how a test without an executor uses it.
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
        let providers = Providers::new(commands.clone());
        let queue = PermissionQueue::new();
        let permissions = queue.handle(commands.clone());
        let (events, _) = broadcast::channel(32);
        let (calls, call_rx) = async_channel::unbounded();
        let answers: Answers = Arc::default();
        let fake_task: Arc<Mutex<Vec<tokio::task::JoinHandle<()>>>> = Arc::default();

        // Every connection attempt gets a fresh counterpart, so a reconnect is a
        // new conversation with a new fake agent.
        let connect: crate::client::Connect = {
            let calls = calls.clone();
            let answers = answers.clone();
            let tasks = fake_task.clone();
            let spawned = handle.clone();
            Arc::new(move |mail| {
                let calls = calls.clone();
                let answers = answers.clone();
                let tasks = tasks.clone();
                let spawned = spawned.clone();
                let capabilities = capabilities.clone();
                Box::pin(async move {
                    let (client_side, agent_side) = Channel::duplex();
                    let fake = spawned.spawn(async move {
                        let _ = serve(agent_side, calls, answers, capabilities).await;
                    });
                    tasks.lock().expect("fake task").push(fake);
                    Connection::open_with(client_side, mail).await
                })
            })
        };
        let actor = AgentRuntime::for_testing(
            connect,
            commands.clone(),
            providers.clone(),
            queue,
            events.clone(),
        );
        handle.spawn(actor.run(mailbox));

        Self {
            client: AgentClient::from_parts(
                commands,
                providers,
                permissions,
                events,
                handle.clone(),
            ),
            calls: call_rx,
            answers,
            fake: fake_task,
            runtime,
        }
    }

    pub fn client(&self) -> &AgentClient {
        &self.client
    }

    pub async fn create(&self) -> Agent {
        self.create_with(ModelConfig::default()).await
    }

    pub async fn create_with(&self, model: ModelConfig) -> Agent {
        self.client.create(model).await.expect("an agent")
    }

    /// Asks for a stored session and answers the load.
    pub async fn open_session(&self, id: &str) -> Agent {
        self.open_session_with(id, Vec::new()).await
    }

    pub async fn open_session_with(&self, id: &str, options: Vec<SessionConfigOption>) -> Agent {
        let agent = self.request_session(id).await;
        // The load is on its way; taking the request from the test keeps the
        // command stream in step with what the test answers.
        self.load_request().await;
        self.feed(BackendEvent::Session(SessionEvent::Loaded {
            id: SessionId::new(id),
            options,
        }))
        .await;
        self.wait_status(&agent, AgentStatus::Idle).await;
        agent
    }

    /// Asks for a stored session and leaves the load outstanding.
    pub async fn request_session(&self, id: &str) -> Agent {
        self.client.open(id).await.expect("an agent")
    }

    pub async fn prompt(&self, agent: &Agent, text: &str) {
        agent
            .submit(Submission::text(text))
            .await
            .expect("the submission is accepted");
    }

    /// Sends a submission whose input is the blocks a viewer would build.
    pub async fn prompt_blocks(&self, agent: &Agent, content: Vec<ContentBlock>) {
        agent
            .submit(Submission {
                input: content,
                ..Submission::default()
            })
            .await
            .expect("the submission is accepted");
    }

    /// Answers the oldest outstanding request a session event belongs to.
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

    /// Answers the pending prompt after streaming `chunks`, the way an agent that
    /// writes before it finishes does. The protocol orders the two, so the runtime
    /// must see the chunks first.
    pub fn stream_then_finish(&self, chunks: &[&str], result: Result<PromptResponse, Error>) {
        self.answer(
            Kind::Prompt,
            Reply::PromptStream {
                chunks: chunks.iter().map(|&chunk| chunk.to_owned()).collect(),
                result,
            },
        );
    }

    /// The blocking form of [`Self::feed`], for tests without an executor.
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
                self.answer(Kind::New, Reply::Created { id, options });
            }
            SessionEvent::CreateFailed { message } => self.fail(Kind::New, message),
            SessionEvent::Loaded { id, options } => {
                let _ = id;
                self.answer(Kind::Load, Reply::Loaded { options });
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
                self.answer(Kind::Config, Reply::Config(Ok(options)));
            }
            SessionEvent::ConfigFailed { id, message } => {
                let _ = id;
                self.fail(Kind::Config, message);
            }
            SessionEvent::Listed { sessions } => {
                self.answer(
                    Kind::List,
                    Reply::Listed(ListSessionsResponse::new(sessions)),
                );
            }
            SessionEvent::ListedPage(page) => self.answer(Kind::List, Reply::Listed(page)),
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
        self.answers
            .lock()
            .expect("answers")
            .get_mut(&kind)
            .and_then(VecDeque::pop_front)
    }

    /// Ends the connection the way an exited agent would.
    fn disconnect(&self) {
        for fake in self.fake.lock().expect("fake task").drain(..) {
            fake.abort();
        }
    }

    pub fn commands(&self) -> &async_channel::Receiver<Command> {
        &self.calls
    }

    /// The next command the runtime sent, waiting for it to arrive.
    pub async fn next(&self) -> Command {
        tokio::time::timeout(Duration::from_secs(2), self.calls.recv())
            .await
            .expect("a command within 2s")
            .expect("the command channel is open")
    }

    /// The blocking form of [`Self::next`], for tests without an executor.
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

    /// Waits until the agent's published state satisfies `reached`.
    pub async fn wait(&self, agent: &Agent, reached: impl Fn(&AgentSnapshot) -> bool) {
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
            agent.snapshot()
        );
    }

    pub async fn wait_status(&self, agent: &Agent, status: AgentStatus) {
        self.wait(agent, |snapshot| snapshot.status() == status)
            .await;
    }

    /// The blocking form of [`Self::wait`], for tests without an executor.
    pub fn wait_blocking(&self, agent: &Agent, reached: impl Fn(&AgentSnapshot) -> bool) {
        self.block_on(self.wait(agent, reached));
    }

    fn block_on<F: std::future::Future>(&self, future: F) -> F::Output {
        let Some(runtime) = &self.runtime else {
            panic!("this test client shares the test's runtime; use the async form");
        };
        runtime.block_on(future)
    }

    /// Records every event one agent emits.
    pub fn record(&self, agent: &Agent) -> Arc<Mutex<Vec<AgentEvent>>> {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = seen.clone();
        let mut events = agent.subscribe();
        match &self.runtime {
            Some(runtime) => {
                runtime.spawn(async move {
                    while let Some(event) = events.recv().await {
                        sink.lock().expect("events").push(event);
                    }
                });
            }
            None => {
                tokio::spawn(async move {
                    while let Some(event) = events.recv().await {
                        sink.lock().expect("events").push(event);
                    }
                });
            }
        }
        seen
    }
}

/// The in-process agent: it forwards every request and waits to be answered.
///
/// Each handler registers its reply slot before the call reaches the test, so an
/// answer can never arrive before the request it belongs to.
/// The in-process agent: it forwards every request and answers when told to.
///
/// The handler itself only registers its slot and forwards the call; the wait for
/// an answer happens on a task of its own, because a handler that waits would
/// hold up the dispatch of everything behind it — the same reason the real
/// permission handler does not wait for a person.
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
                let provider = request
                    .meta
                    .as_ref()
                    .and_then(|meta| meta.get("provider"))
                    .and_then(|value| value.as_str())
                    .map(str::to_owned);
                let reply = slot(&new_answers, Kind::New);
                let _ = new_calls.try_send(Command::New {
                    working_dir: request.cwd,
                    provider,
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
                    id: request.session_id,
                    working_dir: request.cwd,
                });
                cx.spawn(async move {
                    match reply.await {
                        Ok(Reply::Loaded { options }) => responder
                            .respond(LoadSessionResponse::new().config_options(options))
                            .map_err(Error::into_internal_error),
                        Ok(Reply::Failed(message)) => {
                            responder.respond_with_error(refused(message))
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
                    Command::ListPage(request)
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
                    session: request.session_id,
                    content: request.prompt,
                });
                let connection = cx.clone();
                cx.spawn(async move {
                    match reply.await {
                        // A scripted stream: the chunks go out first, and the
                        // response that ends the turn follows them on the wire.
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
                    session: request.session_id,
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
                let _ = cancel_calls.try_send(Command::Cancel(notification.session_id));
                Ok(())
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .on_receive_request(
            async move |request: CloseSessionRequest, responder, _cx| {
                let _ = close_calls.try_send(Command::Close(request.session_id));
                responder.respond(agent_client_protocol::schema::v1::CloseSessionResponse::new())
            },
            agent_client_protocol::on_receive_request!(),
        )
        .connect_to(transport)
        .await
}

/// The prose of a prompt as it crossed the protocol.
pub fn prompt_text(content: &[ContentBlock]) -> String {
    content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text(text) => Some(text.text.clone()),
            _ => None,
        })
        .collect()
}

/// Requests a test builds by hand, the way an agent would send them.
pub mod fixtures {
    use super::*;
    use agent_client_protocol::schema::v1::{
        PermissionOption, PermissionOptionKind, RequestPermissionRequest,
        RequestPermissionResponse, ToolCallUpdate, ToolCallUpdateFields,
    };

    /// The reply the runtime will give, so a test can assert on it.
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
