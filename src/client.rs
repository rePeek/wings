use agent_client_protocol::schema::{ProtocolVersion, v1::*};
use agent_client_protocol::{AcpAgent, AcpAgentConfig, Agent, Client, ConnectionTo, Error};
use tokio::sync::oneshot;

/// Application requests, not a second ACP protocol.
#[derive(Debug, PartialEq)]
pub enum AgentCommand {
    New,
    List,
    Load(String),
    Prompt { session: String, text: String },
    Cancel(String),
    Disconnect,
}

/// Lifecycle events around the ACP payloads, which stay SDK types.
pub enum AgentEvent {
    Loading(String),
    Loaded(String),
    Update(SessionNotification),
    Sessions(Vec<SessionInfo>),
    Permission(PendingPermission),
    Finished(String, Result<PromptResponse, Error>),
    Error(String),
    Disconnected,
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
                        let _ = tx.send(AgentEvent::Error(error.to_string())).await;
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

/// The local agent Wings talks to. Development uses the `goose` from PATH; a
/// packaged build will point this at the bundled binary.
fn agent() -> AcpAgent {
    AcpAgent::new(AcpAgentConfig::new("goose").arg("acp"))
}

async fn run(
    rx: async_channel::Receiver<AgentCommand>,
    tx: async_channel::Sender<AgentEvent>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let agent = agent();
    let updates = tx.clone();
    let permissions = tx.clone();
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
        .connect_with(agent, move |connection: ConnectionTo<Agent>| async move {
            let init = connection
                .send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            let can_load = init.agent_capabilities.load_session;
            let can_list = init.agent_capabilities.session_capabilities.list.is_some();
            let cwd = std::env::current_dir().map_err(Error::into_internal_error)?;

            // An agent without a configured provider fails here. Report it but keep
            // the connection: the user can configure Goose and retry with Ctrl+N.
            match connection
                .send_request(NewSessionRequest::new(cwd.clone()))
                .block_task()
                .await
            {
                Ok(created) => {
                    tx.send(AgentEvent::Loaded(created.session_id.to_string()))
                        .await
                        .map_err(Error::into_internal_error)?;
                }
                Err(error) => {
                    tx.send(AgentEvent::Error(error.to_string()))
                        .await
                        .map_err(Error::into_internal_error)?;
                }
            }

            // A failed command is reported to the app; it never tears down the connection.
            while let Ok(command) = rx.recv().await {
                let failure = match command {
                    AgentCommand::Disconnect => break,
                    AgentCommand::Cancel(id) => connection
                        .send_notification(CancelNotification::new(SessionId::new(id)))
                        .err(),
                    AgentCommand::Prompt { session, text } => {
                        let request =
                            PromptRequest::new(SessionId::new(session.clone()), vec![text.into()]);
                        let future = connection.send_request(request);
                        let tx = tx.clone();
                        tokio::spawn(async move {
                            let result = future.block_task().await;
                            let _ = tx.send(AgentEvent::Finished(session, result)).await;
                        });
                        None
                    }
                    AgentCommand::New => match connection
                        .send_request(NewSessionRequest::new(cwd.clone()))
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
                    AgentCommand::Load(_) if !can_load => {
                        Some(unsupported("This agent cannot load sessions"))
                    }
                    AgentCommand::Load(id) => {
                        if tx.send(AgentEvent::Loading(id.clone())).await.is_err() {
                            break;
                        }
                        match connection
                            .send_request(LoadSessionRequest::new(
                                SessionId::new(id.clone()),
                                cwd.clone(),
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
                    AgentCommand::List if !can_list => {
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
                };
                if let Some(error) = failure
                    && tx.send(AgentEvent::Error(error.to_string())).await.is_err()
                {
                    break;
                }
            }
            Ok(())
        })
        .await?;
    Ok(())
}

fn unsupported(message: &str) -> Error {
    Error::invalid_params().data(message)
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

    pub fn sessions() -> AgentEvent {
        AgentEvent::Sessions(vec![
            SessionInfo::new("session-a", "/tmp").title("LLVM RTTI"),
            SessionInfo::new("session-b", "/tmp").title("Wings architecture"),
        ])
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
        let config = AcpAgentConfig::new("goose").arg("acp");
        assert_eq!(config.command().to_string_lossy(), "goose");
        assert_eq!(config.arguments(), ["acp".to_owned()]);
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

    /// End-to-end check of the wiring the window uses: spawn `goose acp`, take
    /// the first event, list sessions, then shut the child process down.
    #[tokio::test]
    #[ignore = "spawns goose acp from PATH"]
    async fn start_reports_state_and_shuts_down() {
        let client = AgentClient::start();
        let first = tokio::time::timeout(std::time::Duration::from_secs(30), client.events.recv())
            .await
            .expect("the client should report its state")
            .expect("the event channel should stay open");
        match first {
            AgentEvent::Loaded(session) => assert!(!session.is_empty()),
            // A fresh agent without a provider reports this instead of dying.
            AgentEvent::Error(error) => eprintln!("agent reported: {error}"),
            _ => panic!("expected a session or an agent error"),
        }

        client
            .commands
            .send(AgentCommand::List)
            .await
            .expect("the command channel should stay open");
        let listed = tokio::time::timeout(std::time::Duration::from_secs(30), client.events.recv())
            .await
            .expect("listing should answer")
            .expect("the event channel should stay open");
        assert!(
            matches!(listed, AgentEvent::Sessions(_)),
            "expected a session list after the initial state"
        );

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
