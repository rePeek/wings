use crate::view::session::{RowKind, SessionState, ToolCard};
use agent_client_protocol::schema::{ProtocolVersion, v1::*};
use agent_client_protocol::{Agent, Client, ConnectionTo, Error};
use agent_client_protocol_http::HttpClient;
use tokio::sync::oneshot;

/// Application actions, not a second ACP protocol.
#[derive(Debug, PartialEq)]
pub enum Command {
    Prompt { session: String, text: String },
    Cancel(String),
    Load(String),
    New,
    Disconnect,
}

/// Only lifecycle events are application-specific. ACP payloads stay intact.
pub enum Event {
    Loading(String),
    Loaded(String),
    Update(SessionNotification),
    Permission(PendingPermission),
    Finished(String, Result<PromptResponse, Error>),
    Error(String),
    Disconnected,
}

pub struct AgentClient {
    pub commands: async_channel::Sender<Command>,
    pub events: async_channel::Receiver<Event>,
    pub closed: async_channel::Receiver<()>,
}
impl AgentClient {
    pub fn start() -> Self {
        let (commands, rx) = async_channel::unbounded();
        let (tx, events) = async_channel::unbounded();
        let (closed_tx, closed) = async_channel::bounded(1);
        std::thread::Builder::new()
            .name("wings-acp".into())
            .spawn(move || {
                let runtime = tokio::runtime::Runtime::new().expect("create Tokio runtime");
                runtime.block_on(async move {
                    if let Err(error) = run(rx, tx.clone()).await {
                        let _ = tx.send(Event::Error(error.to_string())).await;
                    }
                    let _ = tx.send(Event::Disconnected).await;
                });
                closed_tx.close();
            })
            .expect("start ACP thread");
        Self {
            commands,
            events,
            closed,
        }
    }
}

// Connection policy belongs to the client, not application config-file parsing.
const DEFAULT_ENDPOINT: &str = "http://127.0.0.1:3284/acp";

fn transport(
    endpoint: &str,
    key: &str,
) -> Result<HttpClient, Box<dyn std::error::Error + Send + Sync>> {
    let url = reqwest::Url::parse(endpoint)?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("SDK 2.2.0 cannot authenticate WebSocket connections; use HTTP(S)".into());
    }
    let mut headers = reqwest::header::HeaderMap::new();
    let mut secret = reqwest::header::HeaderValue::from_str(key)?;
    secret.set_sensitive(true);
    headers.insert("X-Secret-Key", secret);
    let http = reqwest::Client::builder()
        .default_headers(headers)
        .build()?;
    Ok(HttpClient::with_endpoint_and_client(endpoint, http)?)
}

async fn run(
    rx: async_channel::Receiver<Command>,
    tx: async_channel::Sender<Event>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let endpoint = match std::env::var("WINGS_AGENT_ENDPOINT") {
        Ok(endpoint) => endpoint,
        Err(std::env::VarError::NotPresent) => DEFAULT_ENDPOINT.into(),
        Err(error) => return Err(error.into()),
    };
    let key = std::env::var("GOOSE_SERVER__SECRET_KEY")
        .map_err(|_| "Set GOOSE_SERVER__SECRET_KEY before starting Wings")?;
    let transport = transport(&endpoint, &key)?;
    let updates = tx.clone();
    let permissions = tx.clone();
    Client
        .builder()
        .on_receive_notification(
            async move |notification: SessionNotification, _cx| {
                updates
                    .send(Event::Update(notification))
                    .await
                    .map_err(Error::into_internal_error)
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .on_receive_request(
            async move |request: RequestPermissionRequest, responder, _cx| {
                let (reply, response) = oneshot::channel();
                permissions
                    .send(Event::Permission(PendingPermission { request, reply }))
                    .await
                    .map_err(Error::into_internal_error)?;
                // Dropping a panel (cancel, disconnect or window close) denies the request.
                responder.respond(response.await.unwrap_or_else(|_| {
                    RequestPermissionResponse::new(RequestPermissionOutcome::Cancelled)
                }))
            },
            agent_client_protocol::on_receive_request!(),
        )
        .connect_with(
            transport,
            move |connection: ConnectionTo<Agent>| async move {
                let init = connection
                    .send_request(InitializeRequest::new(ProtocolVersion::V1))
                    .block_task()
                    .await?;
                let cwd = std::env::current_dir().map_err(Error::into_internal_error)?;
                let created = connection
                    .send_request(NewSessionRequest::new(cwd.clone()))
                    .block_task()
                    .await?;
                tx.send(Event::Loaded(created.session_id.to_string()))
                    .await
                    .map_err(Error::into_internal_error)?;
                while let Ok(command) = rx.recv().await {
                    match command {
                        Command::Disconnect => break,
                        Command::Cancel(id) => {
                            connection
                                .send_notification(CancelNotification::new(SessionId::new(id)))?;
                        }
                        Command::Prompt { session, text } => {
                            let id = session;
                            let future = connection.send_request(PromptRequest::new(
                                SessionId::new(id.clone()),
                                vec![text.into()],
                            ));
                            let tx = tx.clone();
                            tokio::spawn(async move {
                                let result = future.block_task().await;
                                let _ = tx.send(Event::Finished(id, result)).await;
                            });
                        }
                        Command::New => {
                            let response = connection
                                .send_request(NewSessionRequest::new(cwd.clone()))
                                .block_task()
                                .await?;
                            tx.send(Event::Loaded(response.session_id.to_string()))
                                .await
                                .map_err(Error::into_internal_error)?;
                        }
                        Command::Load(id) if init.agent_capabilities.load_session => {
                            tx.send(Event::Loading(id.clone()))
                                .await
                                .map_err(Error::into_internal_error)?;
                            connection
                                .send_request(LoadSessionRequest::new(
                                    SessionId::new(id.clone()),
                                    cwd.clone(),
                                ))
                                .block_task()
                                .await?;
                            tx.send(Event::Loaded(id))
                                .await
                                .map_err(Error::into_internal_error)?;
                        }
                        Command::Load(_) => {
                            tx.send(Event::Error(
                                "This backend does not support loading sessions".into(),
                            ))
                            .await
                            .map_err(Error::into_internal_error)?;
                        }
                    }
                }
                Ok(())
            },
        )
        .await?;
    Ok(())
}

/// Owns the SDK request and response channel; the UI only selects an option ID.
pub struct PendingPermission {
    request: RequestPermissionRequest,
    reply: oneshot::Sender<RequestPermissionResponse>,
}
impl PendingPermission {
    pub fn session(&self) -> &str {
        self.request.session_id.0.as_ref()
    }
    pub fn title(&self) -> &str {
        self.request
            .tool_call
            .fields
            .title
            .as_deref()
            .unwrap_or_default()
    }
    pub fn choices(&self) -> Vec<(String, String)> {
        self.request
            .options
            .iter()
            .map(|option| (option.option_id.to_string(), option.name.clone()))
            .collect()
    }
    pub fn select(self, id: &str) {
        let outcome = self
            .request
            .options
            .iter()
            .find(|o| o.option_id.to_string() == id)
            .map(|o| {
                RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(
                    o.option_id.clone(),
                ))
            })
            .unwrap_or(RequestPermissionOutcome::Cancelled);
        let _ = self.reply.send(RequestPermissionResponse::new(outcome));
    }
}

// ACP interpretation stays here; the view module only defines display state.
impl SessionState {
    pub fn update_notification(&mut self, notification: SessionNotification) {
        if self.id != notification.session_id.to_string() {
            return;
        }
        match notification.update {
            SessionUpdate::AgentMessageChunk(chunk) => {
                self.append_content(RowKind::Answer, chunk.content)
            }
            SessionUpdate::AgentThoughtChunk(chunk) => {
                self.append_content(RowKind::Reasoning, chunk.content)
            }
            SessionUpdate::UserMessageChunk(chunk) => {
                self.append_content(RowKind::User, chunk.content)
            }
            SessionUpdate::ToolCall(call) => self.rows.push(crate::view::session::Row {
                id: format!("tool-{}", call.tool_call_id),
                text: String::new(),
                kind: RowKind::Tool(ToolCard {
                    name: call.title,
                    arguments: call.raw_input.map(|v| v.to_string()).unwrap_or_default(),
                    result: call.raw_output.map(|v| v.to_string()),
                    failed: call.status == ToolCallStatus::Failed,
                }),
            }),
            SessionUpdate::ToolCallUpdate(call) => {
                if let Some(row) = self
                    .rows
                    .iter_mut()
                    .find(|r| r.id == format!("tool-{}", call.tool_call_id))
                    && let RowKind::Tool(tool) = &mut row.kind
                {
                    if let Some(title) = call.fields.title {
                        tool.name = title;
                    }
                    if let Some(input) = call.fields.raw_input {
                        tool.arguments = input.to_string();
                    }
                    if let Some(output) = call.fields.raw_output {
                        tool.result = Some(output.to_string());
                    }
                    if let Some(status) = call.fields.status {
                        tool.failed = status == ToolCallStatus::Failed;
                    }
                }
            }
            _ => {}
        }
    }
    fn append_content(&mut self, kind: RowKind, content: ContentBlock) {
        let text = match content {
            ContentBlock::Text(t) => t.text,
            other => format!("{other:?}"),
        };
        if let Some(row) = self.rows.last_mut().filter(|r| r.kind == kind) {
            row.text.push_str(&text);
        } else {
            self.push(kind, text);
        }
    }
    pub fn finish(&mut self, result: Result<PromptResponse, Error>) -> Option<String> {
        self.busy = false;
        match result {
            Err(error) => Some(error.to_string()),
            Ok(response) if response.stop_reason == StopReason::Cancelled => {
                let replied = self.rows.last().is_some_and(|r| r.kind != RowKind::User);
                self.push(RowKind::Stopped { replied }, String::new());
                None
            }
            _ => None,
        }
    }
}

#[cfg(test)]
pub(crate) mod fixtures {
    use super::*;
    pub fn finished(session: &str) -> Event {
        Event::Finished(session.into(), Ok(PromptResponse::new(StopReason::EndTurn)))
    }
    pub struct PermissionReply(oneshot::Receiver<RequestPermissionResponse>);
    impl PermissionReply {
        pub fn assert_selected(&mut self, id: &str) {
            assert_eq!(
                self.0.try_recv().unwrap().outcome,
                RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(id.to_owned()))
            );
        }
        pub fn assert_cancelled(&mut self) {
            assert_eq!(self.0.try_recv(), Err(oneshot::error::TryRecvError::Closed));
        }
    }
    pub fn permission(session: &str) -> (Event, PermissionReply) {
        let request = RequestPermissionRequest::new(
            SessionId::new(session.to_owned()),
            ToolCallUpdate::new("tool", ToolCallUpdateFields::new()),
            vec![PermissionOption::new(
                "allow",
                "Allow once",
                PermissionOptionKind::AllowOnce,
            )],
        );
        let (reply, response) = oneshot::channel();
        (
            Event::Permission(PendingPermission { request, reply }),
            PermissionReply(response),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streaming_keeps_row_identity_and_order() {
        let mut state = SessionState::new("test".into());
        let notification = |text: &str| {
            SessionNotification::new(
                SessionId::new("test"),
                SessionUpdate::AgentMessageChunk(ContentChunk::new(text.to_owned().into())),
            )
        };
        for text in ["hello ", "world", "!"] {
            state.update_notification(notification(text));
        }
        assert_eq!(state.rows.len(), 1);
        assert_eq!(state.rows[0].text, "hello world!");
        let id = state.rows[0].id.clone();
        state.update_notification(notification(" more"));
        assert_eq!(state.rows[0].id, id);
        state.update_notification(SessionNotification::new(
            SessionId::new("test"),
            SessionUpdate::AgentThoughtChunk(ContentChunk::new("thinking".into())),
        ));
        assert_eq!(state.rows.len(), 2);
        state.update_notification(SessionNotification::new(
            SessionId::new("other"),
            SessionUpdate::AgentMessageChunk(ContentChunk::new("wrong session".into())),
        ));
        assert_eq!(state.rows.len(), 2);
    }

    #[tokio::test]
    async fn authenticated_transport_accepts_http_and_https() {
        assert!(transport(DEFAULT_ENDPOINT, "test-secret").is_ok());
        assert!(transport("https://example.com/acp", "test-secret").is_ok());
    }

    #[tokio::test]
    async fn unsupported_schemes_and_invalid_headers_are_rejected() {
        for endpoint in [
            "ws://localhost/acp",
            "wss://example.com/acp",
            "file:///acp",
            "invalid",
        ] {
            assert!(transport(endpoint, "test-secret").is_err());
        }
        assert!(transport(DEFAULT_ENDPOINT, "invalid\nsecret").is_err());
    }

    #[tokio::test]
    #[ignore = "requires a running Goose server and GOOSE_SERVER__SECRET_KEY"]
    async fn goose_initialize() {
        let key = std::env::var("GOOSE_SERVER__SECRET_KEY").unwrap();
        let transport = transport(DEFAULT_ENDPOINT, &key).unwrap();
        Client
            .builder()
            .connect_with(transport, |connection: ConnectionTo<Agent>| async move {
                let response = connection
                    .send_request(InitializeRequest::new(ProtocolVersion::V1))
                    .block_task()
                    .await?;
                assert!(response.agent_info.is_some());
                Ok(())
            })
            .await
            .unwrap();
    }
}
