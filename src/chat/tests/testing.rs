#![allow(dead_code)]
use crate::acp::{Acp, Connect, Connection};
use crate::permission::PendingPermission;
use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::schema::*;
use agent_client_protocol::{Agent as AgentRole, Channel, Error};
use futures::channel::oneshot;
use gpui_kit::{BackgroundExecutor, Task};
use std::collections::HashSet;
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::task::Poll;
use std::time::Duration;

#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    New {
        working_dir: PathBuf,
        mcp_servers: Vec<McpServer>,
    },
    Load {
        session: SessionId,
        working_dir: PathBuf,
        mcp_servers: Vec<McpServer>,
    },
    Resume {
        session: SessionId,
        working_dir: PathBuf,
        mcp_servers: Vec<McpServer>,
    },
    Prompt {
        session: SessionId,
        content: Vec<ContentBlock>,
    },
    SetConfigOption {
        session: SessionId,
        id: SessionConfigId,
        value: SessionConfigOptionValue,
    },
    Cancel(SessionId),
    Close(SessionId),
}

enum Reply {
    Created {
        id: SessionId,
        options: Vec<SessionConfigOption>,
    },
    Loaded {
        options: Option<Vec<SessionConfigOption>>,
    },
    Prompt(Result<PromptResponse, Error>),
    Config(Result<Vec<SessionConfigOption>, Error>),
    ConfigAfterUpdate {
        update: Box<SessionNotification>,
        options: Vec<SessionConfigOption>,
    },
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
    Resume,
    Prompt,
    Config,
}

type Answers = Arc<Mutex<HashMap<Kind, VecDeque<oneshot::Sender<Reply>>>>>;

pub enum ConnectionEvent {
    Disconnected,
}

pub enum SessionEvent {
    Created {
        id: SessionId,
        options: Vec<SessionConfigOption>,
    },
    CreateFailed {
        message: String,
    },
    Loaded {
        id: SessionId,
        options: Option<Vec<SessionConfigOption>>,
    },
    LoadFailed {
        id: SessionId,
        message: String,
    },
    Resumed {
        id: SessionId,
        options: Vec<SessionConfigOption>,
    },
    ResumeFailed {
        id: SessionId,
        message: String,
    },
    Update(Box<SessionNotification>),
    Finished {
        id: SessionId,
        result: Result<PromptResponse, Error>,
    },
    ConfigOptions {
        id: SessionId,
        options: Vec<SessionConfigOption>,
    },
    ConfigOptionsAfterUpdate {
        update: Box<SessionNotification>,
        options: Vec<SessionConfigOption>,
    },
    ConfigFailed {
        id: SessionId,
        message: String,
    },
}

pub enum BackendEvent {
    Connection(ConnectionEvent),
    Session(SessionEvent),
    Permission(Box<PendingPermission>),
}

type Server =
    Arc<Mutex<Option<agent_client_protocol::v1::ConnectionTo<agent_client_protocol::Client>>>>;

pub struct TestClient {
    client: Acp,
    calls: async_channel::Receiver<Command>,
    answers: Arc<Mutex<Answers>>,
    fake: Arc<Mutex<Vec<Task<()>>>>,
    server: Server,
    sessions: Arc<Mutex<HashSet<SessionId>>>,
    close_error: Arc<Mutex<Option<String>>>,
    executor: BackgroundExecutor,
}

impl TestClient {
    pub fn start(executor: BackgroundExecutor) -> Self {
        Self::with_capabilities(
            executor,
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
                        .resume(SessionResumeCapabilities::new())
                        .close(SessionCloseCapabilities::new()),
                ),
        )
    }

    pub fn with_capabilities(
        executor: BackgroundExecutor,
        capabilities: AgentCapabilities,
    ) -> Self {
        let (calls, call_rx) = async_channel::unbounded();
        let answers = Arc::new(Mutex::new(Answers::default()));
        let fake: Arc<Mutex<Vec<Task<()>>>> = Arc::default();
        let server: Server = Arc::new(Mutex::new(None));
        let sessions: Arc<Mutex<HashSet<SessionId>>> = Arc::new(Mutex::new(HashSet::new()));
        let close_error: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let connect: Connect = {
            let connect_executor = executor.clone();
            let calls = calls.clone();
            let answers = answers.clone();
            let tasks = fake.clone();
            let server = server.clone();
            let sessions = sessions.clone();
            let close_error = close_error.clone();
            Arc::new(move || {
                let calls = calls.clone();
                let connection_answers = Answers::default();
                *answers.lock().expect("connection answers") = connection_answers.clone();
                let tasks = tasks.clone();
                let executor = connect_executor.clone();
                let capabilities = capabilities.clone();
                let server = server.clone();
                let server_sessions = sessions.clone();
                let close_error = close_error.clone();
                Box::pin(async move {
                    let (client_side, agent_side) = Channel::duplex();
                    let fake_task = executor.clone().spawn(async move {
                        let _ = serve(
                            agent_side,
                            calls,
                            connection_answers,
                            capabilities,
                            server,
                            server_sessions,
                            close_error,
                        )
                        .await;
                    });
                    tasks.lock().expect("fake task").push(fake_task);
                    Connection::open_with(executor, client_side).await
                })
            })
        };

        Self {
            client: Acp::with_connect(executor.clone(), connect),
            calls: call_rx,
            answers,
            fake,
            server,
            sessions,
            close_error,
            executor,
        }
    }

    pub fn client(&self) -> &Acp {
        &self.client
    }

    pub fn fail_next_close(&self, message: &str) {
        *self.close_error.lock().expect("close error") = Some(message.to_owned());
    }

    pub async fn feed(&self, event: BackendEvent) {
        match event {
            BackendEvent::Session(SessionEvent::Update(notification)) => {
                let connection = self.server.lock().expect("server").clone();
                if let Some(connection) = connection {
                    let _ = connection.send_notification(*notification);
                }
                self.executor.timer(Duration::from_millis(5)).await;
            }
            BackendEvent::Connection(ConnectionEvent::Disconnected) => self.disconnect(),
            BackendEvent::Permission(permission) => {
                let request = permission.request();
                if !self
                    .sessions
                    .lock()
                    .expect("sessions")
                    .contains(&request.session_id)
                {
                    permission.select(None);
                    return;
                }
                let (request, reply) = permission.into_test_parts();
                let connection = self.server.lock().expect("server").clone();
                if let Some(connection) = connection {
                    self.executor
                        .clone()
                        .spawn(async move {
                            let response = match connection.send_request(request).block_task().await
                            {
                                Ok(response) => response,
                                Err(_) => RequestPermissionResponse::new(
                                    RequestPermissionOutcome::Cancelled,
                                ),
                            };
                            let _ = reply.send(response);
                        })
                        .detach();
                }
                yield_now().await;
            }
            BackendEvent::Session(event) => self.feed_session(event),
        }
    }

    pub fn feed_blocking(&self, event: BackendEvent) {
        self.block_on(self.feed(event));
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

    fn feed_session(&self, event: SessionEvent) {
        match event {
            SessionEvent::Created { id, options } => {
                self.answer(Kind::New, Reply::Created { id, options })
            }
            SessionEvent::CreateFailed { message } => self.fail(Kind::New, message),
            SessionEvent::Loaded { id: _, options } => {
                self.answer(Kind::Load, Reply::Loaded { options })
            }
            SessionEvent::LoadFailed { id: _, message } => self.fail(Kind::Load, message),
            SessionEvent::Resumed { id: _, options } => self.answer(
                Kind::Resume,
                Reply::Loaded {
                    options: Some(options),
                },
            ),
            SessionEvent::ResumeFailed { id: _, message } => self.fail(Kind::Resume, message),
            SessionEvent::Finished { id: _, result } => {
                self.answer(Kind::Prompt, Reply::Prompt(result))
            }
            SessionEvent::ConfigOptions { id: _, options } => {
                self.answer(Kind::Config, Reply::Config(Ok(options)))
            }
            SessionEvent::ConfigOptionsAfterUpdate { update, options } => {
                self.answer(Kind::Config, Reply::ConfigAfterUpdate { update, options })
            }
            SessionEvent::ConfigFailed { id: _, message } => self.fail(Kind::Config, message),
            SessionEvent::Update(_) => unreachable!("updates are delivered through the async feed"),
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
            drop(fake);
        }
    }

    pub fn commands(&self) -> &async_channel::Receiver<Command> {
        &self.calls
    }

    pub async fn next(&self) -> Command {
        crate::acp::timeout(&self.executor, Duration::from_secs(2), self.calls.recv())
            .await
            .expect("a command within 2s")
            .expect("the command channel is open")
    }

    pub fn next_blocking(&self) -> Command {
        self.block_on(self.next())
    }

    pub async fn create_request(&self) {
        match self.next().await {
            Command::New { .. } => {}
            other => panic!("expected a create request, got {other:?}"),
        }
    }

    pub async fn load_request(&self) {
        match self.next().await {
            Command::Load { .. } => {}
            other => panic!("expected a load request, got {other:?}"),
        }
    }

    fn block_on<F: std::future::Future>(&self, future: F) -> F::Output {
        let mut future = std::pin::pin!(future);
        let waker = futures::task::noop_waker();
        let mut cx = std::task::Context::from_waker(&waker);
        loop {
            if let Poll::Ready(output) = future.as_mut().poll(&mut cx) {
                return output;
            }
            self.executor.advance_clock(Duration::from_millis(1));
        }
    }
}

async fn yield_now() {
    let mut yielded = false;
    futures::future::poll_fn(|cx| {
        if yielded {
            Poll::Ready(())
        } else {
            yielded = true;
            cx.waker().wake_by_ref();
            Poll::Pending
        }
    })
    .await;
}

async fn serve(
    transport: Channel,
    calls: async_channel::Sender<Command>,
    answers: Answers,
    capabilities: AgentCapabilities,
    server: Server,
    sessions: Arc<Mutex<HashSet<SessionId>>>,
    close_error: Arc<Mutex<Option<String>>>,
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
        let mut error = Error::internal_error();
        error.message = message;
        error
    }

    let new_calls = calls.clone();
    let new_answers = answers.clone();
    let load_calls = calls.clone();
    let load_answers = answers.clone();
    let resume_calls = calls.clone();
    let resume_answers = answers.clone();
    let prompt_calls = calls.clone();
    let prompt_answers = answers.clone();
    let config_calls = calls.clone();
    let config_answers = answers.clone();
    let cancel_calls = calls.clone();
    let close_calls = calls;

    let new_sessions = sessions.clone();
    let load_sessions = sessions.clone();
    let resume_sessions = sessions.clone();
    let close_sessions = sessions.clone();

    AgentRole
        .v1()
        .on_receive_request(
            async move |_request: InitializeRequest, responder, cx| {
                *server.lock().expect("server") = Some(cx);
                responder.respond(
                    InitializeResponse::new(ProtocolVersion::V1)
                        .agent_capabilities(capabilities.clone()),
                )
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |request: NewSessionRequest, responder, cx| {
                let reply = slot(&new_answers, Kind::New);
                let _ = new_calls.try_send(Command::New {
                    working_dir: request.cwd,
                    mcp_servers: request.mcp_servers,
                });
                let sessions = new_sessions.clone();
                cx.spawn(async move {
                    match reply.await {
                        Ok(Reply::Created { id, options }) => {
                            sessions.lock().expect("sessions").insert(id.clone());
                            responder
                                .respond(NewSessionResponse::new(id).config_options(options))
                                .map_err(Error::into_internal_error)
                        }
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
                let session_id = request.session_id.clone();
                let _ = load_calls.try_send(Command::Load {
                    session: request.session_id,
                    working_dir: request.cwd,
                    mcp_servers: request.mcp_servers,
                });
                let sessions = load_sessions.clone();
                cx.spawn(async move {
                    match reply.await {
                        Ok(Reply::Loaded { options }) => {
                            sessions.lock().expect("sessions").insert(session_id);
                            let response = LoadSessionResponse::new();
                            let response = match options {
                                Some(options) => response.config_options(options),
                                None => response,
                            };
                            responder
                                .respond(response)
                                .map_err(Error::into_internal_error)
                        }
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
            async move |request: ResumeSessionRequest, responder, cx| {
                let reply = slot(&resume_answers, Kind::Resume);
                let session_id = request.session_id.clone();
                let _ = resume_calls.try_send(Command::Resume {
                    session: request.session_id,
                    working_dir: request.cwd,
                    mcp_servers: request.mcp_servers,
                });
                let sessions = resume_sessions.clone();
                cx.spawn(async move {
                    match reply.await {
                        Ok(Reply::Loaded { options }) => {
                            sessions.lock().expect("sessions").insert(session_id);
                            let response = ResumeSessionResponse::new();
                            let response = match options {
                                Some(options) => response.config_options(options),
                                None => response,
                            };
                            responder
                                .respond(response)
                                .map_err(Error::into_internal_error)
                        }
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
                        Ok(Reply::PromptStream { chunks, result }) => {
                            for chunk in chunks {
                                let notification = SessionNotification::new(
                                    session.clone(),
                                    SessionUpdate::AgentMessageChunk(ContentChunk::new(
                                        chunk.into(),
                                    )),
                                );
                                connection
                                    .send_notification(notification)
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
                    id: request.config_id,
                    value: request.value,
                });
                let connection = cx.clone();
                cx.spawn(async move {
                    match reply.await {
                        Ok(Reply::Config(Ok(options))) => responder
                            .respond(SetSessionConfigOptionResponse::new(options))
                            .map_err(Error::into_internal_error),
                        Ok(Reply::ConfigAfterUpdate { update, options }) => {
                            connection
                                .send_notification(*update)
                                .map_err(Error::into_internal_error)?;
                            responder
                                .respond(SetSessionConfigOptionResponse::new(options))
                                .map_err(Error::into_internal_error)
                        }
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
                close_sessions
                    .lock()
                    .expect("sessions")
                    .remove(&request.session_id);
                let _ = close_calls.try_send(Command::Close(request.session_id));
                if let Some(message) = close_error.lock().expect("close error").take() {
                    responder.respond_with_error(refused(message))
                } else {
                    responder.respond(CloseSessionResponse::new())
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .connect_to(transport)
        .await
}

pub fn prompt_text(content: &[ContentBlock]) -> String {
    content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text(text) => Some(text.text.clone()),
            _ => None,
        })
        .collect()
}

pub mod fixtures {
    use super::*;

    pub struct PermissionReply(oneshot::Receiver<RequestPermissionResponse>);

    impl PermissionReply {
        pub fn assert_selected(&mut self, id: &str) {
            assert_eq!(
                self.0
                    .try_recv()
                    .expect("the question channel is open")
                    .expect("an answer")
                    .outcome,
                RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(id.to_owned()))
            );
        }

        pub fn assert_pending(&mut self) {
            assert!(
                matches!(self.0.try_recv(), Ok(None)),
                "the agent must still be waiting"
            );
        }

        pub fn assert_cancelled(&mut self) {
            assert_eq!(
                self.0
                    .try_recv()
                    .expect("the question channel is open")
                    .expect("an answer")
                    .outcome,
                RequestPermissionOutcome::Cancelled
            );
        }
    }

    pub fn permission(session: &str) -> (PendingPermission, PermissionReply) {
        let request = RequestPermissionRequest::new(
            SessionId::new(session.to_owned()),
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
