use crate::provider::{DEVICE_CODE_METHOD, DeviceCode, DeviceCodeNotification, ProviderRequest};
use agent_client_protocol::schema::{ProtocolVersion, v1::*};
use agent_client_protocol::{
    AcpAgent, AcpAgentConfig, Agent, Client, ConnectionTo, Error, UntypedMessage,
};
use tokio::sync::oneshot;

/// Application requests, not a second ACP protocol.
#[derive(Debug)]
pub enum AgentCommand {
    New {
        provider: Option<String>,
    },
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "Session picker removed; ACP listing retained")
    )]
    List,
    #[expect(dead_code, reason = "Session picker removed; ACP loading retained")]
    Load(String),
    Prompt {
        session: String,
        text: String,
    },
    Cancel(String),
    Providers(ProviderRequest),
    Disconnect,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentOperation {
    Connect,
    NewSession,
    LoadSession,
    ListSessions,
    Cancel,
}

/// Lifecycle events around the ACP payloads, which stay SDK types.
pub enum AgentEvent {
    Loading(String),
    Loaded(String),
    Update(SessionNotification),
    Sessions(
        #[expect(
            dead_code,
            reason = "Session picker removed; no UI consumes session listings yet"
        )]
        Vec<SessionInfo>,
    ),
    Permission(PendingPermission),
    Finished(String, Result<PromptResponse, Error>),
    Error {
        operation: AgentOperation,
        message: String,
    },
    Disconnected,
    DeviceCode(DeviceCode),
}

pub struct AgentClient {
    pub commands: async_channel::Sender<AgentCommand>,
    pub events: async_channel::Receiver<AgentEvent>,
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
                        let _ = tx
                            .send(AgentEvent::Error {
                                operation: AgentOperation::Connect,
                                message: error.to_string(),
                            })
                            .await;
                    }
                    let _ = tx.send(AgentEvent::Disconnected).await;
                });
                // Never hang the window on a lingering task or child process.
                runtime.shutdown_timeout(std::time::Duration::from_secs(2));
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
/// Commands are compared in tests; provider requests carry a reply channel.
impl PartialEq for AgentCommand {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::New { provider: a }, Self::New { provider: b }) => a == b,
            (Self::List, Self::List) => true,
            (Self::Load(a), Self::Load(b)) => a == b,
            (
                Self::Prompt {
                    session: a,
                    text: b,
                },
                Self::Prompt {
                    session: c,
                    text: d,
                },
            ) => a == c && b == d,
            (Self::Cancel(a), Self::Cancel(b)) => a == b,
            (Self::Disconnect, Self::Disconnect) => true,
            _ => false,
        }
    }
}

/// The local agent Wings talks to. Development uses the `goose` from PATH; a
/// packaged build will point this at the bundled binary.
fn agent() -> AcpAgent {
    // Goose requires an absolute root; never fall back to the user's global config.
    let root = std::env::current_dir()
        .expect("resolve Wings project directory")
        .join(".wings/goose");
    let config = AcpAgentConfig::new("goose")
        .arg("acp")
        .env("GOOSE_PATH_ROOT", root.to_string_lossy().into_owned())
        .env("GOOSE_DISABLE_KEYRING", "1");
    AcpAgent::new(config)
}

/// Starts the ACP thread. No agent process is spawned until the window asks the
/// agent for something, so Wings starts instantly and works without Goose.
async fn run(
    rx: async_channel::Receiver<AgentCommand>,
    tx: async_channel::Sender<AgentEvent>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    loop {
        let Ok(command) = rx.recv().await else {
            return Ok(());
        };
        if matches!(command, AgentCommand::Disconnect) {
            return Ok(());
        }
        match connect(rx.clone(), tx.clone(), command).await {
            // The app asked to disconnect.
            Ok(()) => return Ok(()),
            Err(error) => {
                let _ = tx
                    .send(AgentEvent::Error {
                        operation: AgentOperation::Connect,
                        message: error.to_string(),
                    })
                    .await;
                let _ = tx.send(AgentEvent::Disconnected).await;
            }
        }
    }
}

/// Connects one agent process and serves commands until it disconnects or fails.
async fn connect(
    rx: async_channel::Receiver<AgentCommand>,
    tx: async_channel::Sender<AgentEvent>,
    first: AgentCommand,
) -> Result<(), Error> {
    let updates = tx.clone();
    let permissions = tx.clone();
    let devices = tx.clone();
    Client
        .builder()
        .on_receive_notification(
            async move |notification: SessionNotification, _cx| {
                updates
                    .send(AgentEvent::Update(notification))
                    .await
                    .map_err(Error::into_internal_error)
            },
            agent_client_protocol::on_receive_notification!(),
        )
        // Goose's provider sign-in code arrives as an extension notification.
        .on_receive_notification(
            async move |notification: UntypedMessage, _cx| {
                if notification.method == DEVICE_CODE_METHOD
                    && let Ok(notification) =
                        serde_json::from_value::<DeviceCodeNotification>(notification.params)
                {
                    let _ = devices
                        .send(AgentEvent::DeviceCode(notification.into_device_code()))
                        .await;
                }
                Ok(())
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .on_receive_request(
            async move |request: RequestPermissionRequest, responder, _cx| {
                let (reply, response) = oneshot::channel();
                permissions
                    .send(AgentEvent::Permission(PendingPermission { request, reply }))
                    .await
                    .map_err(Error::into_internal_error)?;
                // Dropping a pending permission (disconnect or window close) denies it.
                responder.respond(response.await.unwrap_or_else(|_| {
                    RequestPermissionResponse::new(RequestPermissionOutcome::Cancelled)
                }))
            },
            agent_client_protocol::on_receive_request!(),
        )
        .connect_with(agent(), move |connection: ConnectionTo<Agent>| async move {
            serve(connection, rx, tx, first).await
        })
        .await
}

/// Initializes the agent, then answers the command that triggered the launch and
/// every command after it. A failed command never tears down the connection.
async fn serve(
    connection: ConnectionTo<Agent>,
    rx: async_channel::Receiver<AgentCommand>,
    tx: async_channel::Sender<AgentEvent>,
    first: AgentCommand,
) -> Result<(), Error> {
    let mut initialize = InitializeRequest::new(ProtocolVersion::V1);
    let mut meta = Meta::new();
    meta.insert(
        "goose".into(),
        serde_json::json!({"customNotifications": true}),
    );
    initialize.client_capabilities.meta = Some(meta);
    let init = connection.send_request(initialize).block_task().await?;
    let caps = init.agent_capabilities;
    let cwd = std::env::current_dir().map_err(Error::into_internal_error)?;

    let mut command = first;
    loop {
        if matches!(command, AgentCommand::Disconnect) {
            return Ok(());
        }
        let operation = match &command {
            AgentCommand::New { .. } => AgentOperation::NewSession,
            AgentCommand::Load(_) => AgentOperation::LoadSession,
            AgentCommand::List => AgentOperation::ListSessions,
            AgentCommand::Cancel(_) => AgentOperation::Cancel,
            // Prompt failures are reported by Finished, not Error.
            AgentCommand::Prompt { .. } | AgentCommand::Disconnect | AgentCommand::Providers(_) => {
                AgentOperation::Connect
            }
        };
        if let Some(error) = dispatch(&connection, &cwd, &caps, command, &tx).await
            && tx
                .send(AgentEvent::Error {
                    operation,
                    message: error.to_string(),
                })
                .await
                .is_err()
        {
            return Ok(());
        }
        match rx.recv().await {
            Ok(next) => command = next,
            Err(_) => return Ok(()),
        }
    }
}

fn new_session(cwd: &std::path::Path, provider: Option<String>) -> NewSessionRequest {
    let mut request = NewSessionRequest::new(cwd.to_path_buf());
    if let Some(provider) = provider {
        let mut meta = agent_client_protocol::schema::v1::Meta::new();
        meta.insert("provider".to_owned(), serde_json::Value::String(provider));
        request.meta = Some(meta);
    }
    request
}

fn unsupported(message: &str) -> Error {
    Error::invalid_params().data(message)
}

async fn dispatch(
    connection: &ConnectionTo<Agent>,
    cwd: &std::path::Path,
    caps: &AgentCapabilities,
    command: AgentCommand,
    tx: &async_channel::Sender<AgentEvent>,
) -> Option<Error> {
    match command {
        AgentCommand::Disconnect => None,
        AgentCommand::Cancel(id) => connection
            .send_notification(CancelNotification::new(SessionId::new(id)))
            .err(),
        AgentCommand::Providers(request) => {
            let connection = connection.clone();
            tokio::spawn(async move {
                let result = crate::provider::apply(&connection, request.action).await;
                let _ = request.reply.send(result).await;
            });
            None
        }
        AgentCommand::Prompt { session, text } => {
            let request = PromptRequest::new(SessionId::new(session.clone()), vec![text.into()]);
            let future = connection.send_request(request);
            let tx = tx.clone();
            tokio::spawn(async move {
                let result = future.block_task().await;
                let _ = tx.send(AgentEvent::Finished(session, result)).await;
            });
            None
        }
        AgentCommand::New { provider } => match connection
            .send_request(new_session(cwd, provider))
            .block_task()
            .await
        {
            Err(error) => Some(error),
            Ok(response) => {
                let _ = tx
                    .send(AgentEvent::Loaded(response.session_id.to_string()))
                    .await;
                None
            }
        },
        AgentCommand::Load(_) if !caps.load_session => {
            Some(unsupported("This agent cannot load sessions"))
        }
        AgentCommand::Load(id) => {
            if tx.send(AgentEvent::Loading(id.clone())).await.is_err() {
                return None;
            }
            match connection
                .send_request(LoadSessionRequest::new(
                    SessionId::new(id.clone()),
                    cwd.to_path_buf(),
                ))
                .block_task()
                .await
            {
                Err(error) => Some(error),
                Ok(_) => {
                    let _ = tx.send(AgentEvent::Loaded(id)).await;
                    None
                }
            }
        }
        AgentCommand::List if caps.session_capabilities.list.is_none() => {
            Some(unsupported("This agent cannot list sessions"))
        }
        AgentCommand::List => match connection
            .send_request(ListSessionsRequest::new())
            .block_task()
            .await
        {
            Err(error) => Some(error),
            Ok(response) => {
                let _ = tx.send(AgentEvent::Sessions(response.sessions)).await;
                None
            }
        },
    }
}
/// Owns the SDK permission request and its reply channel.
pub struct PendingPermission {
    request: RequestPermissionRequest,
    reply: oneshot::Sender<RequestPermissionResponse>,
}

impl PendingPermission {
    pub fn session(&self) -> &str {
        self.request.session_id.0.as_ref()
    }
    /// Human-readable description of what the agent wants to do.
    pub fn description(&self) -> String {
        self.request
            .tool_call
            .fields
            .title
            .clone()
            .or_else(|| {
                self.request
                    .tool_call
                    .fields
                    .kind
                    .map(|kind| format!("{kind:?}"))
            })
            .unwrap_or_else(|| "The agent needs permission".to_owned())
    }
    /// Option ID and label pairs, in the order the agent offered them.
    pub fn options(&self) -> Vec<(String, String)> {
        self.request
            .options
            .iter()
            .map(|option| (option.option_id.to_string(), option.name.clone()))
            .collect()
    }
    /// Answers with an offered option; unknown IDs or no selection cancel the request.
    pub fn select(self, id: Option<&str>) {
        let outcome = id
            .and_then(|id| {
                self.request
                    .options
                    .iter()
                    .find(|option| option.option_id.0.as_ref() == id)
            })
            .map(|option| {
                RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(
                    option.option_id.clone(),
                ))
            })
            .unwrap_or(RequestPermissionOutcome::Cancelled);
        let _ = self.reply.send(RequestPermissionResponse::new(outcome));
    }
}

#[cfg(test)]
pub(crate) mod fixtures {
    use super::*;

    pub fn finished(session: &str) -> AgentEvent {
        AgentEvent::Finished(session.into(), Ok(PromptResponse::new(StopReason::EndTurn)))
    }

    pub struct PermissionReply(oneshot::Receiver<RequestPermissionResponse>);

    impl PermissionReply {
        pub fn assert_selected(&mut self, id: &str) {
            assert_eq!(
                self.0.try_recv().unwrap().outcome,
                RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(id.to_owned()))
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
                self.0.try_recv().unwrap().outcome,
                RequestPermissionOutcome::Cancelled
            );
        }
    }

    pub fn permission(session: &str) -> (AgentEvent, PermissionReply) {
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
            AgentEvent::Permission(PendingPermission { request, reply }),
            PermissionReply(response),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permission_selection_maps_only_offered_option_ids() {
        let (AgentEvent::Permission(permission), mut reply) = fixtures::permission("session")
        else {
            panic!("expected a permission event")
        };
        assert_eq!(
            permission.options(),
            vec![
                ("allow".to_owned(), "Allow once".to_owned()),
                ("reject".to_owned(), "Reject".to_owned()),
            ]
        );
        permission.select(Some("allow"));
        reply.assert_selected("allow");
    }

    #[test]
    fn unknown_permission_option_cancels_the_request() {
        let (AgentEvent::Permission(permission), mut reply) = fixtures::permission("session")
        else {
            panic!("expected a permission event")
        };
        permission.select(Some("not-offered"));
        reply.assert_cancelled();
    }

    #[test]
    fn the_agent_is_the_goose_acp_subcommand() {
        let agent = super::agent();
        let config = agent.config();
        assert_eq!(config.command().to_string_lossy(), "goose");
        assert_eq!(config.arguments(), ["acp".to_owned()]);
        assert_eq!(
            config.environment().get("GOOSE_PATH_ROOT"),
            Some(
                &std::env::current_dir()
                    .unwrap()
                    .join(".wings/goose")
                    .to_string_lossy()
                    .into_owned()
            )
        );
        assert_eq!(
            config
                .environment()
                .get("GOOSE_DISABLE_KEYRING")
                .map(String::as_str),
            Some("1")
        );
    }

    #[tokio::test]
    #[ignore = "spawns goose acp; requires a configured provider"]
    async fn goose_initializes_over_stdio() {
        Client
            .builder()
            .connect_with(agent(), |connection: ConnectionTo<Agent>| async move {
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

    #[tokio::test]
    #[ignore = "spawns goose acp; reads the provider list over stdio"]
    async fn goose_lists_providers_over_stdio() {
        Client
            .builder()
            .connect_with(agent(), |connection: ConnectionTo<Agent>| async move {
                connection
                    .send_request(InitializeRequest::new(ProtocolVersion::V1))
                    .block_task()
                    .await?;
                let providers =
                    crate::provider::apply(&connection, crate::provider::ProviderAction::List)
                        .await
                        .expect("providers are listed over ACP");
                assert!(
                    providers.iter().any(|provider| provider.id == "openai"),
                    "the OpenAI provider is reported: {providers:?}"
                );
                assert!(providers.iter().any(|provider| provider.id == "claude-acp"));
                Ok(())
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    #[ignore = "spawns goose acp; lists sessions over stdio"]
    async fn goose_lists_sessions_over_stdio() {
        Client
            .builder()
            .connect_with(agent(), |connection: ConnectionTo<Agent>| async move {
                let init = connection
                    .send_request(InitializeRequest::new(ProtocolVersion::V1))
                    .block_task()
                    .await?;
                if init.agent_capabilities.session_capabilities.list.is_none() {
                    return Ok(());
                }
                let listed = connection
                    .send_request(ListSessionsRequest::new())
                    .block_task()
                    .await?;
                println!("sessions: {}", listed.sessions.len());
                Ok(())
            })
            .await
            .unwrap();
    }
}

#[cfg(test)]
mod startup_tests {
    use super::*;

    #[tokio::test]
    async fn a_missing_agent_binary_is_reported() {
        let agent = AcpAgent::new(AcpAgentConfig::new("wings-missing-agent-binary"));
        let result = Client
            .builder()
            .connect_with(
                agent,
                |_connection: ConnectionTo<Agent>| async move { Ok(()) },
            )
            .await;
        assert!(result.is_err(), "a missing agent must not connect");
    }
}

#[cfg(test)]
mod lifecycle_tests {
    use super::{AgentClient, AgentCommand, AgentEvent};

    /// End-to-end check of the wiring the window uses. Nothing is spawned until
    /// the first command; then `goose acp` starts, answers, and can be stopped.
    #[tokio::test]
    #[ignore = "spawns goose acp from PATH"]
    async fn connects_on_demand_and_shuts_down() {
        let client = AgentClient::start();
        // Nothing should arrive before the first command.
        assert!(
            client.events.try_recv().is_err(),
            "the agent must not start on its own"
        );

        client
            .commands
            .send(AgentCommand::List)
            .await
            .expect("the command channel should stay open");
        let first = tokio::time::timeout(std::time::Duration::from_secs(60), client.events.recv())
            .await
            .expect("the first command should start the agent")
            .expect("the event channel should stay open");
        assert!(
            matches!(first, AgentEvent::Sessions(_) | AgentEvent::Error { .. }),
            "expected sessions or a startup error"
        );
        if let AgentEvent::Error { message: error, .. } = &first {
            eprintln!("agent reported: {error}");
        }

        client
            .commands
            .send(AgentCommand::Disconnect)
            .await
            .expect("the command channel should stay open");
        tokio::time::timeout(std::time::Duration::from_secs(10), client.closed.recv())
            .await
            .expect("the runtime should stop after Disconnect")
            .ok();
    }
}
