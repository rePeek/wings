use agent_client_protocol::Error;
use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::schema::*;
use agent_client_protocol::{AcpAgent, AcpAgentConfig, Agent, Client, Responder};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::oneshot;

use crate::chat::permission::PermissionId;

enum PermissionReply {
    Responder(Box<Responder<RequestPermissionResponse>>),
    #[cfg(test)]
    Test(oneshot::Sender<RequestPermissionResponse>),
}

pub(crate) struct PendingPermission {
    id: PermissionId,
    request: RequestPermissionRequest,
    reply: PermissionReply,
}

impl PendingPermission {
    pub(crate) fn id(&self) -> PermissionId {
        self.id
    }

    pub(crate) fn session(&self) -> &SessionId {
        &self.request.session_id
    }

    pub(crate) fn request(&self) -> RequestPermissionRequest {
        self.request.clone()
    }

    pub(crate) fn new(
        request: RequestPermissionRequest,
        responder: Responder<RequestPermissionResponse>,
    ) -> Self {
        Self {
            id: PermissionId::next(),
            request,
            reply: PermissionReply::Responder(Box::new(responder)),
        }
    }

    #[cfg(test)]
    pub(crate) fn into_test_parts(
        self,
    ) -> (
        RequestPermissionRequest,
        oneshot::Sender<RequestPermissionResponse>,
    ) {
        let PermissionReply::Test(reply) = self.reply else {
            panic!("test permission must use a test reply");
        };
        (self.request, reply)
    }

    #[cfg(test)]
    pub(crate) fn for_testing(
        request: RequestPermissionRequest,
        reply: oneshot::Sender<RequestPermissionResponse>,
    ) -> Self {
        Self {
            id: PermissionId::next(),
            request,
            reply: PermissionReply::Test(reply),
        }
    }

    pub(crate) fn select(self, id: Option<PermissionOptionId>) {
        let outcome = permission_outcome(&self.request, id);
        let response = RequestPermissionResponse::new(outcome);
        match self.reply {
            PermissionReply::Responder(responder) => {
                let _ = responder.respond(response);
            }
            #[cfg(test)]
            PermissionReply::Test(reply) => {
                let _ = reply.send(response);
            }
        }
    }
}

fn permission_outcome(
    request: &RequestPermissionRequest,
    id: Option<PermissionOptionId>,
) -> RequestPermissionOutcome {
    id.and_then(|id| request.options.iter().find(|option| option.option_id == id))
        .map(|option| {
            RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(
                option.option_id.clone(),
            ))
        })
        .unwrap_or(RequestPermissionOutcome::Cancelled)
}

fn agent_config(root: Option<&std::path::Path>) -> AcpAgentConfig {
    let mut config = AcpAgentConfig::new("goose").arg("acp");
    if let Some(root) = root {
        config = config.env("GOOSE_PATH_ROOT", root.to_string_lossy().into_owned());
    }
    config
}

pub(crate) struct Connection {
    inner: Arc<ConnectionInner>,
}

struct ConnectionInner {
    to: agent_client_protocol::v1::ConnectionTo<Agent>,
    caps: Arc<AgentCapabilities>,
    stop: std::sync::Mutex<Option<oneshot::Sender<()>>>,
    task: tokio::sync::Mutex<Option<tokio::task::JoinHandle<Result<(), Error>>>>,
}

impl Clone for Connection {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
        }
    }
}

impl Connection {
    pub(crate) async fn open(goose_root: Option<std::path::PathBuf>) -> Result<Self, String> {
        Self::open_with(AcpAgent::new(agent_config(goose_root.as_deref()))).await
    }

    pub(crate) async fn open_with(
        transport: impl agent_client_protocol::ConnectTo<Client> + 'static,
    ) -> Result<Self, String> {
        Self::open_with_timeout(transport, Duration::from_secs(15)).await
    }

    async fn open_with_timeout(
        transport: impl agent_client_protocol::ConnectTo<Client> + 'static,
        deadline: Duration,
    ) -> Result<Self, String> {
        let (ready, ready_rx) = oneshot::channel();
        let (stop, stop_rx) = oneshot::channel::<()>();

        let mut task = tokio::spawn(async move {
            Client
                .v1()
                .connect_with(
                    transport,
                    move |connection: agent_client_protocol::v1::ConnectionTo<Agent>| async move {
                        let _ = ready.send(connection);
                        let _ = stop_rx.await;
                        Ok(())
                    },
                )
                .await
        });

        let initialize = async {
            let Ok(to) = ready_rx.await else {
                return std::future::pending().await;
            };
            let request = InitializeRequest::new(ProtocolVersion::V1);
            let response = to
                .send_request(request)
                .block_task()
                .await
                .map_err(|error| error.to_string())?;
            if response.protocol_version != ProtocolVersion::V1 {
                return Err(format!(
                    "the backend negotiated unsupported ACP version {:?}",
                    response.protocol_version
                ));
            }
            Ok((to, response.agent_capabilities))
        };
        let result = tokio::select! {
            biased;
            result = &mut task => return Err(finished(result)),
            result = tokio::time::timeout(deadline, initialize) => {
                result.unwrap_or_else(|_| Err("ACP initialization timed out".into()))
            },
        };
        let (to, caps) = match result {
            Ok(ready) => ready,
            Err(error) => {
                stop_connection(Some(stop), Some(task)).await;
                return Err(error);
            }
        };

        Ok(Self {
            inner: Arc::new(ConnectionInner {
                to,
                caps: Arc::new(caps),
                stop: std::sync::Mutex::new(Some(stop)),
                task: tokio::sync::Mutex::new(Some(task)),
            }),
        })
    }

    pub(crate) fn to(&self) -> &agent_client_protocol::v1::ConnectionTo<Agent> {
        &self.inner.to
    }

    pub(crate) fn capabilities(&self) -> Arc<AgentCapabilities> {
        self.inner.caps.clone()
    }

    pub(crate) fn supports_load(&self) -> bool {
        self.inner.caps.load_session
    }

    pub(crate) fn supports_resume(&self) -> bool {
        self.inner.caps.session_capabilities.resume.is_some()
    }

    pub(crate) fn supports_list(&self) -> bool {
        self.inner.caps.session_capabilities.list.is_some()
    }

    pub(crate) fn supports_close(&self) -> bool {
        self.inner.caps.session_capabilities.close.is_some()
    }

    pub(crate) fn is_alive(&self) -> bool {
        !self.inner.to.is_incoming_closed() && self.inner.to.termination().is_none()
    }

    pub(crate) async fn terminated(&self) {
        let to = &self.inner.to;
        tokio::select! {
            _ = to.incoming_closed() => {}
            _ = to.terminated() => {}
        }
    }

    pub(crate) async fn end(&self) {
        let stop = self.inner.stop.lock().expect("connection stop").take();
        let task = self.inner.task.lock().await.take();
        stop_connection(stop, task).await;
    }
}

async fn stop_connection(
    stop: Option<oneshot::Sender<()>>,
    task: Option<tokio::task::JoinHandle<Result<(), Error>>>,
) {
    if let Some(stop) = stop {
        let _ = stop.send(());
    }
    if let Some(mut task) = task
        && tokio::time::timeout(Duration::from_secs(2), &mut task)
            .await
            .is_err()
    {
        task.abort();
        let _ = task.await;
    }
}

fn finished(result: Result<Result<(), Error>, tokio::task::JoinError>) -> String {
    match result {
        Ok(Ok(())) => "the agent stopped before the connection was ready".to_owned(),
        Ok(Err(error)) => error.to_string(),
        Err(error) => error.to_string(),
    }
}

pub(crate) type Connect = Arc<
    dyn Fn() -> agent_client_protocol::BoxFuture<'static, Result<Connection, String>> + Send + Sync,
>;

#[derive(Clone, Debug, Default)]
pub struct Launch {
    pub goose_root: Option<std::path::PathBuf>,
    pub working_dir: Option<std::path::PathBuf>,
}

pub(crate) enum DispatchItem {
    Update(SessionUpdate),
    Permission(PendingPermission),
}

pub(crate) async fn dispatch_items(
    dispatch: agent_client_protocol::v1::Dispatch,
) -> Result<Vec<DispatchItem>, Error> {
    use agent_client_protocol::util::MatchDispatch;
    let mut items = Vec::new();
    let mut permission = None;
    MatchDispatch::new(dispatch.into_raw())
        .if_notification(async |notification: SessionNotification| {
            items.push(DispatchItem::Update(notification.update));
            Ok::<_, Error>(())
        })
        .await
        .if_request(
            async |request: RequestPermissionRequest,
                   responder: Responder<RequestPermissionResponse>| {
                permission = Some((request, responder));
                Ok::<_, Error>(())
            },
        )
        .await
        .otherwise_ignore()?;
    if let Some((request, responder)) = permission {
        items.push(DispatchItem::Permission(PendingPermission::new(
            request, responder,
        )));
    }
    Ok(items)
}

pub(crate) struct SessionStart {
    pub(crate) session: agent_client_protocol::v1::ActiveSession<'static, Agent>,
    pub(crate) connection: Arc<Connection>,
    pub(crate) config_options: Vec<SessionConfigOption>,
    pub(crate) capabilities: Arc<AgentCapabilities>,
}

pub(crate) struct SessionReload {
    pub(crate) session: agent_client_protocol::v1::ActiveSession<'static, Agent>,
    pub(crate) connection: Arc<Connection>,
    pub(crate) config_options: Vec<SessionConfigOption>,
    pub(crate) capabilities: Arc<AgentCapabilities>,
    pub(crate) resume: bool,
    pub(crate) replay: Vec<DispatchItem>,
}

struct ManagerInner {
    connect: Connect,
    working_dir: std::path::PathBuf,
    connection: tokio::sync::Mutex<Option<Arc<Connection>>>,
    runtime: tokio::runtime::Handle,
    shut: async_channel::Sender<()>,
    thread: std::sync::Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl Drop for ManagerInner {
    fn drop(&mut self) {
        let _ = self.shut.try_send(());
    }
}

#[derive(Clone)]
pub(crate) struct AcpConnection {
    inner: Arc<ManagerInner>,
}

impl AcpConnection {
    pub(crate) fn start_with(launch: Launch) -> Result<Self, crate::chat::AgentError> {
        let working_dir = launch
            .working_dir
            .clone()
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| ".".into()));
        let goose_root = launch.goose_root.clone();
        let connect: Connect = Arc::new(move || {
            let goose_root = goose_root.clone();
            Box::pin(async move { Connection::open(goose_root).await })
        });
        Self::start_connect(connect, working_dir)
    }

    #[cfg(test)]
    pub(crate) fn start_with_connect(connect: Connect) -> Result<Self, crate::chat::AgentError> {
        Self::start_connect(
            connect,
            std::env::current_dir().unwrap_or_else(|_| ".".into()),
        )
    }

    fn start_connect(
        connect: Connect,
        working_dir: std::path::PathBuf,
    ) -> Result<Self, crate::chat::AgentError> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .map_err(crate::chat::AgentError::from_any)?;
        let handle = runtime.handle().clone();
        let (shut, shut_rx) = async_channel::bounded(1);
        let inner = Arc::new(ManagerInner {
            connect,
            working_dir,
            connection: tokio::sync::Mutex::new(None),
            runtime: handle,
            shut,
            thread: std::sync::Mutex::new(None),
        });
        let thread = std::thread::Builder::new()
            .name("wings".into())
            .spawn(move || {
                runtime.block_on(async {
                    let _ = shut_rx.recv().await;
                });
                runtime.shutdown_timeout(Duration::from_secs(2));
            })
            .map_err(crate::chat::AgentError::from_any)?;
        *inner.thread.lock().expect("client thread") = Some(thread);
        Ok(Self { inner })
    }

    #[cfg(test)]
    pub(crate) fn from_parts(runtime: tokio::runtime::Handle, connect: Connect) -> Self {
        let (shut, _) = async_channel::bounded(1);
        Self {
            inner: Arc::new(ManagerInner {
                connect,
                working_dir: std::env::current_dir().unwrap_or_else(|_| ".".into()),
                connection: tokio::sync::Mutex::new(None),
                runtime,
                shut,
                thread: std::sync::Mutex::new(None),
            }),
        }
    }

    pub(crate) fn working_dir(&self) -> &std::path::Path {
        &self.inner.working_dir
    }

    pub(crate) fn runtime(&self) -> &tokio::runtime::Handle {
        &self.inner.runtime
    }

    #[cfg(test)]
    pub(crate) async fn connection(&self) -> Result<Arc<Connection>, crate::chat::AgentError> {
        AcpConnection {
            inner: self.inner.clone(),
        }
        .ensure_connection()
        .await
    }

    async fn ensure_connection(&self) -> Result<Arc<Connection>, crate::chat::AgentError> {
        let inner = self.inner.clone();
        let runtime = inner.runtime.clone();
        runtime
            .spawn(async move {
                let mut slot = inner.connection.lock().await;
                if let Some(connection) = slot.as_ref()
                    && connection.is_alive()
                {
                    return Ok(connection.clone());
                }
                let connection = Arc::new(
                    (inner.connect)()
                        .await
                        .map_err(crate::chat::AgentError::new)?,
                );
                *slot = Some(connection.clone());
                Ok(connection)
            })
            .await
            .map_err(crate::chat::AgentError::from_any)?
    }

    #[cfg(test)]
    pub(crate) async fn capabilities(
        &self,
    ) -> Result<Arc<AgentCapabilities>, crate::chat::AgentError> {
        let connection = self.connection().await?;
        Ok(connection.capabilities())
    }

    pub(crate) async fn create_session(
        &self,
        options: crate::chat::options::AgentOptions,
    ) -> Result<SessionStart, crate::chat::AgentError> {
        let inner = self.inner.clone();
        let runtime = self.inner.runtime.clone();
        runtime
            .spawn(async move {
                let manager = AcpConnection { inner };
                let options = options.resolved(&manager.inner.working_dir);
                let connection = manager.ensure_connection().await?;
                let request = NewSessionRequest::new(
                    options
                        .working_dir
                        .clone()
                        .unwrap_or_else(|| manager.inner.working_dir.clone()),
                )
                .mcp_servers(options.mcp_servers.clone());
                let setup = connection
                    .to()
                    .build_session_from(request)
                    .block_task()
                    .start_session()
                    .await
                    .map_err(crate::chat::AgentError::from_any)?;
                Ok(SessionStart {
                    session: setup.session,
                    connection: connection.clone(),
                    config_options: setup.response.config_options.unwrap_or_default(),
                    capabilities: connection.capabilities(),
                })
            })
            .await
            .map_err(crate::chat::AgentError::from_any)?
    }

    pub(crate) async fn open_session(
        &self,
        session: SessionId,
    ) -> Result<SessionReload, crate::chat::AgentError> {
        let inner = self.inner.clone();
        let runtime = self.inner.runtime.clone();
        runtime
            .spawn(async move {
                let manager = AcpConnection { inner };
                let connection = manager.ensure_connection().await?;
                if !connection.supports_load() {
                    return Err(crate::chat::AgentError::new(
                        "the backend does not advertise session loading",
                    ));
                }
                let setup = connection
                    .to()
                    .load_session(session.clone(), manager.inner.working_dir.clone())
                    .block_task()
                    .start_session()
                    .await
                    .map_err(crate::chat::AgentError::from_any)?;
                let mut active = setup.session;
                let replay = collect_replay(&mut active)
                    .await
                    .map_err(crate::chat::AgentError::from_any)?;
                Ok(SessionReload {
                    session: active,
                    connection: connection.clone(),
                    config_options: setup.response.config_options.unwrap_or_default(),
                    capabilities: connection.capabilities(),
                    resume: false,
                    replay,
                })
            })
            .await
            .map_err(crate::chat::AgentError::from_any)?
    }

    pub(crate) async fn reload_session(
        &self,
        session: SessionId,
        working_dir: std::path::PathBuf,
        mcp_servers: Vec<McpServer>,
    ) -> Result<SessionReload, crate::chat::AgentError> {
        let inner = self.inner.clone();
        let runtime = self.inner.runtime.clone();
        runtime
            .spawn(async move {
                let manager = AcpConnection { inner };
                let connection = manager.ensure_connection().await?;
                let resume = connection.supports_resume();
                if !resume && !connection.supports_load() {
                    return Err(crate::chat::AgentError::new(
                        "the backend does not advertise session loading",
                    ));
                }
                let (mut active, config_options) = if resume {
                    let setup = connection
                        .to()
                        .resume_session_from(
                            ResumeSessionRequest::new(session, working_dir)
                                .mcp_servers(mcp_servers),
                        )
                        .block_task()
                        .start_session()
                        .await
                        .map_err(crate::chat::AgentError::from_any)?;
                    (
                        setup.session,
                        setup.response.config_options.unwrap_or_default(),
                    )
                } else {
                    let setup = connection
                        .to()
                        .load_session_from(
                            LoadSessionRequest::new(session, working_dir).mcp_servers(mcp_servers),
                        )
                        .block_task()
                        .start_session()
                        .await
                        .map_err(crate::chat::AgentError::from_any)?;
                    (
                        setup.session,
                        setup.response.config_options.unwrap_or_default(),
                    )
                };
                let replay = if resume {
                    Vec::new()
                } else {
                    collect_replay(&mut active)
                        .await
                        .map_err(crate::chat::AgentError::from_any)?
                };
                Ok(SessionReload {
                    session: active,
                    connection: connection.clone(),
                    config_options,
                    capabilities: connection.capabilities(),
                    resume,
                    replay,
                })
            })
            .await
            .map_err(crate::chat::AgentError::from_any)?
    }

    pub(crate) async fn list_sessions(
        &self,
        request: ListSessionsRequest,
    ) -> Result<ListSessionsResponse, crate::chat::AgentError> {
        if request.cwd.as_ref().is_some_and(|cwd| !cwd.is_absolute()) {
            return Err(crate::chat::AgentError::new(
                "the session listing directory must be absolute",
            ));
        }
        let inner = self.inner.clone();
        let runtime = self.inner.runtime.clone();
        runtime
            .spawn(async move {
                let manager = AcpConnection { inner };
                let connection = manager.ensure_connection().await?;
                if !connection.supports_list() {
                    return Err(crate::chat::AgentError::new(
                        "the backend does not advertise session listing",
                    ));
                }
                connection
                    .to()
                    .send_request(request)
                    .block_task()
                    .await
                    .map_err(crate::chat::AgentError::from_any)
            })
            .await
            .map_err(crate::chat::AgentError::from_any)?
    }

    pub(crate) async fn shutdown(&self) -> Result<(), crate::chat::AgentError> {
        let inner = self.inner.clone();
        let runtime = inner.runtime.clone();
        let result = runtime
            .spawn(async move {
                let connection = inner.connection.lock().await.take();
                if let Some(connection) = connection {
                    connection.end().await;
                }
                Ok::<_, crate::chat::AgentError>(())
            })
            .await
            .map_err(crate::chat::AgentError::from_any)?;
        if result.is_ok() {
            let _ = self.inner.shut.send(()).await;
            if let Some(thread) = self.inner.thread.lock().expect("client thread").take() {
                let _ = thread.join();
            }
        }
        result
    }
}

async fn collect_replay(
    session: &mut agent_client_protocol::v1::ActiveSession<'static, Agent>,
) -> Result<Vec<DispatchItem>, Error> {
    use agent_client_protocol::v1::SessionMessage;
    let mut items = Vec::new();
    loop {
        let next = tokio::select! {
            biased;
            message = session.read_update() => Some(message),
            _ = tokio::task::yield_now() => None,
        };
        let Some(message) = next else {
            return Ok(items);
        };
        if let SessionMessage::Message(dispatch) = message? {
            items.extend(dispatch_items(dispatch).await?);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::testing::fixtures;

    #[test]
    fn permission_selection_maps_only_offered_option_ids() {
        let (permission, mut reply) = fixtures::permission("one");
        let permission: PendingPermission = permission;
        let request = permission.request();
        assert_eq!(request.options[0].kind, PermissionOptionKind::AllowOnce);
        assert_eq!(request.options[1].kind, PermissionOptionKind::RejectOnce);
        permission.select(Some("allow".into()));
        reply.assert_selected("allow");
    }

    #[test]
    fn unknown_permission_option_cancels_the_request() {
        let (permission, mut reply) = fixtures::permission("one");
        permission.select(Some("not-offered".into()));
        reply.assert_cancelled();
    }

    #[test]
    fn a_permission_request_belongs_to_its_session() {
        let (permission, _reply) = fixtures::permission("one");
        assert_eq!(
            permission.session(),
            &agent_client_protocol::v1::schema::SessionId::new("one")
        );
        let _ = PermissionId::next();
    }

    #[tokio::test]
    async fn an_unanswered_initialize_times_out_and_releases_the_connection() {
        let (transport, _silent_peer) = agent_client_protocol::Channel::duplex();
        let result = Connection::open_with_timeout(transport, Duration::from_millis(50)).await;
        let Err(error) = result else {
            panic!("a silent peer cannot finish initialization");
        };
        assert!(error.contains("initialization timed out"), "{error}");
    }

    #[tokio::test]
    async fn a_missing_agent_binary_is_reported() {
        let agent = AcpAgent::new(AcpAgentConfig::new("wings-missing-agent-binary"));
        let result = Client
            .v1()
            .connect_with(
                agent,
                |_connection: agent_client_protocol::v1::ConnectionTo<Agent>| async move { Ok(()) },
            )
            .await;
        assert!(result.is_err(), "a missing agent must not connect");
    }
}

#[cfg(test)]
mod goose_tests {
    use super::*;

    #[test]
    fn the_agent_is_the_goose_acp_subcommand() {
        let config = agent_config(Some(std::path::Path::new("/tmp/wings-goose")));
        assert_eq!(config.command().to_string_lossy(), "goose");
        assert_eq!(config.arguments(), ["acp".to_owned()]);
        assert_eq!(
            config.environment().get("GOOSE_PATH_ROOT"),
            Some(&"/tmp/wings-goose".to_owned())
        );
        assert!(
            !agent_config(None)
                .environment()
                .contains_key("GOOSE_PATH_ROOT")
        );
        assert!(
            !config.environment().contains_key("GOOSE_DISABLE_KEYRING"),
            "the keyring policy belongs to Goose, not to Wings"
        );
    }

    #[tokio::test]
    #[ignore = "spawns goose acp; requires a configured provider"]
    async fn goose_initializes_over_stdio() {
        Client
            .v1()
            .connect_with(
                AcpAgent::new(agent_config(None)),
                |connection: agent_client_protocol::v1::ConnectionTo<Agent>| async move {
                    let response = connection
                        .send_request(InitializeRequest::new(ProtocolVersion::V1))
                        .block_task()
                        .await?;
                    assert!(response.agent_info.is_some());
                    Ok(())
                },
            )
            .await
            .unwrap();
    }

    #[tokio::test]
    #[ignore = "spawns goose acp; lists sessions over stdio"]
    async fn goose_lists_sessions_over_stdio() {
        Client
            .v1()
            .connect_with(
                AcpAgent::new(agent_config(None)),
                |connection: agent_client_protocol::v1::ConnectionTo<Agent>| async move {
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
                },
            )
            .await
            .unwrap();
    }
}
