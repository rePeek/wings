use agent_client_protocol::Error;
use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::schema::*;
use agent_client_protocol::{AcpAgent, AcpAgentConfig, Agent, Client};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::oneshot;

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

struct ManagerInner {
    connect: Connect,
    working_dir: std::path::PathBuf,
    connection: tokio::sync::Mutex<Option<Connection>>,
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

    pub(crate) async fn ensure_connection(&self) -> Result<Connection, crate::chat::AgentError> {
        let mut slot = self.inner.connection.lock().await;
        if let Some(connection) = slot.as_ref()
            && connection.is_alive()
        {
            return Ok(connection.clone());
        }
        let connection = (self.inner.connect)()
            .await
            .map_err(crate::chat::AgentError::new)?;
        *slot = Some(connection.clone());
        Ok(connection)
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

#[cfg(test)]
mod tests {
    use super::*;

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
