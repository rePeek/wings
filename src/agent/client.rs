use super::config::Config;
use agent_client_protocol::schema::{ProtocolVersion, v1::*};
use agent_client_protocol::{Agent, Client, ConnectionTo, Error};
use agent_client_protocol_http::HttpClient;
use tokio::sync::oneshot;

/// Application actions, not a second ACP protocol.
#[derive(Debug, PartialEq)]
pub enum Command {
    Prompt(PromptRequest),
    Cancel(CancelNotification),
    Load(SessionId),
    New,
    Disconnect,
}

/// Only lifecycle events are application-specific. ACP payloads stay intact.
pub enum Event {
    Loading(SessionId),
    Loaded(SessionId),
    Update(SessionNotification),
    Permission(
        RequestPermissionRequest,
        oneshot::Sender<RequestPermissionResponse>,
    ),
    Finished(SessionId, Result<PromptResponse, Error>),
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

async fn run(
    rx: async_channel::Receiver<Command>,
    tx: async_channel::Sender<Event>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let config = Config::load()?;
    let key = std::env::var(&config.auth_env)
        .map_err(|_| format!("Set {} before starting Wings", config.auth_env))?;
    let mut headers = reqwest::header::HeaderMap::new();
    let mut secret = reqwest::header::HeaderValue::from_str(&key)?;
    secret.set_sensitive(true);
    headers.insert("X-Secret-Key", secret);
    let http = reqwest::Client::builder()
        .default_headers(headers)
        .build()?;
    let transport = HttpClient::with_endpoint_and_client(&config.endpoint, http)?;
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
                    .send(Event::Permission(request, reply))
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
                tx.send(Event::Loaded(created.session_id))
                    .await
                    .map_err(Error::into_internal_error)?;
                while let Ok(command) = rx.recv().await {
                    match command {
                        Command::Disconnect => break,
                        Command::Cancel(request) => {
                            connection.send_notification(request)?;
                        }
                        Command::Prompt(request) => {
                            let id = request.session_id.clone();
                            let future = connection.send_request(request);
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
                            tx.send(Event::Loaded(response.session_id))
                                .await
                                .map_err(Error::into_internal_error)?;
                        }
                        Command::Load(id) if init.agent_capabilities.load_session => {
                            tx.send(Event::Loading(id.clone()))
                                .await
                                .map_err(Error::into_internal_error)?;
                            connection
                                .send_request(LoadSessionRequest::new(id.clone(), cwd.clone()))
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

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    #[ignore = "requires a running Goose server and GOOSE_SERVER__SECRET_KEY"]
    async fn goose_initialize() {
        let key = std::env::var("GOOSE_SERVER__SECRET_KEY").unwrap();
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert("X-Secret-Key", key.parse().unwrap());
        let http = reqwest::Client::builder()
            .default_headers(headers)
            .build()
            .unwrap();
        let transport =
            HttpClient::with_endpoint_and_client("http://127.0.0.1:3284/acp", http).unwrap();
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
