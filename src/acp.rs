use agent_client_protocol::Error;
use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::schema::*;
use agent_client_protocol::{AcpAgent, AcpAgentConfig, Agent, Client};
use futures::channel::oneshot;
use futures::future::{Either, select};
use gpui_kit::{BackgroundExecutor, Task};
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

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
    task: futures::lock::Mutex<Option<Task<Result<(), Error>>>>,
    executor: BackgroundExecutor,
}

impl Clone for Connection {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
        }
    }
}

impl Connection {
    pub(crate) async fn open(
        executor: BackgroundExecutor,
        goose_root: Option<std::path::PathBuf>,
    ) -> Result<Self, String> {
        Self::open_with(executor, AcpAgent::new(agent_config(goose_root.as_deref()))).await
    }

    pub(crate) async fn open_with(
        executor: BackgroundExecutor,
        transport: impl agent_client_protocol::ConnectTo<Client> + 'static,
    ) -> Result<Self, String> {
        Self::open_with_timeout(executor, transport, Duration::from_secs(15)).await
    }

    async fn open_with_timeout(
        executor: BackgroundExecutor,
        transport: impl agent_client_protocol::ConnectTo<Client> + 'static,
        deadline: Duration,
    ) -> Result<Self, String> {
        let (ready, ready_rx) = oneshot::channel();
        let (stop, stop_rx) = oneshot::channel::<()>();

        let task = executor.clone().spawn(async move {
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

        let initialize = std::pin::pin!(async {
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
        });
        let wait_executor = executor.clone();
        let wait = std::pin::pin!(async move {
            timeout(&wait_executor, deadline, initialize)
                .await
                .unwrap_or_else(|| Err("ACP initialization timed out".into()))
        });
        let (result, task) = match select(task, wait).await {
            Either::Left((finished_result, _)) => return Err(finished(finished_result)),
            Either::Right((result, task)) => (result, task),
        };
        let (to, caps) = match result {
            Ok(ready) => ready,
            Err(error) => {
                stop_connection(&executor, Some(stop), Some(task)).await;
                return Err(error);
            }
        };

        Ok(Self {
            inner: Arc::new(ConnectionInner {
                to,
                caps: Arc::new(caps),
                stop: std::sync::Mutex::new(Some(stop)),
                task: futures::lock::Mutex::new(Some(task)),
                executor,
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
        let incoming = std::pin::pin!(to.incoming_closed());
        let terminated = std::pin::pin!(to.terminated());
        let _ = select(incoming, terminated).await;
    }

    pub(crate) async fn end(&self) {
        let stop = self.inner.stop.lock().expect("connection stop").take();
        let task = self.inner.task.lock().await.take();
        stop_connection(&self.inner.executor, stop, task).await;
    }
}

async fn stop_connection(
    executor: &BackgroundExecutor,
    stop: Option<oneshot::Sender<()>>,
    task: Option<Task<Result<(), Error>>>,
) {
    if let Some(stop) = stop {
        let _ = stop.send(());
    }
    if let Some(task) = task {
        let _ = timeout(executor, Duration::from_secs(2), task).await;
    }
}

pub(crate) async fn timeout<F: Future>(
    executor: &BackgroundExecutor,
    duration: Duration,
    future: F,
) -> Option<F::Output> {
    let future = std::pin::pin!(future);
    let timer = std::pin::pin!(executor.timer(duration));
    match select(future, timer).await {
        Either::Left((output, _)) => Some(output),
        Either::Right(_) => None,
    }
}

fn finished(result: Result<(), Error>) -> String {
    match result {
        Ok(()) => "the agent stopped before the connection was ready".to_owned(),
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
    connection: futures::lock::Mutex<Option<Connection>>,
    executor: BackgroundExecutor,
}

#[derive(Clone)]
pub(crate) struct AcpConnection {
    inner: Arc<ManagerInner>,
}

impl AcpConnection {
    pub(crate) fn start_with(
        executor: BackgroundExecutor,
        launch: Launch,
    ) -> Result<Self, crate::chat::AgentError> {
        let working_dir = launch
            .working_dir
            .clone()
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| ".".into()));
        let goose_root = launch.goose_root.clone();
        let connect_executor = executor.clone();
        let connect: Connect = Arc::new(move || {
            let goose_root = goose_root.clone();
            let executor = connect_executor.clone();
            Box::pin(async move { Connection::open(executor, goose_root).await })
        });
        Self::start_connect(executor, connect, working_dir)
    }

    #[cfg(test)]
    pub(crate) fn start_with_connect(
        executor: BackgroundExecutor,
        connect: Connect,
    ) -> Result<Self, crate::chat::AgentError> {
        Self::start_connect(
            executor,
            connect,
            std::env::current_dir().unwrap_or_else(|_| ".".into()),
        )
    }

    fn start_connect(
        executor: BackgroundExecutor,
        connect: Connect,
        working_dir: std::path::PathBuf,
    ) -> Result<Self, crate::chat::AgentError> {
        Ok(Self {
            inner: Arc::new(ManagerInner {
                connect,
                working_dir,
                connection: futures::lock::Mutex::new(None),
                executor,
            }),
        })
    }

    #[cfg(test)]
    pub(crate) fn from_parts(executor: BackgroundExecutor, connect: Connect) -> Self {
        Self {
            inner: Arc::new(ManagerInner {
                connect,
                working_dir: std::env::current_dir().unwrap_or_else(|_| ".".into()),
                connection: futures::lock::Mutex::new(None),
                executor,
            }),
        }
    }

    pub(crate) fn executor(&self) -> BackgroundExecutor {
        self.inner.executor.clone()
    }

    pub(crate) fn working_dir(&self) -> &std::path::Path {
        &self.inner.working_dir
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
        let connection = self.inner.connection.lock().await.take();
        if let Some(connection) = connection {
            connection.end().await;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui_kit::test]
    async fn an_unanswered_initialize_times_out_and_releases_the_connection(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let executor = cx.background_executor.clone();
        let (transport, _silent_peer) = agent_client_protocol::Channel::duplex();
        let result =
            Connection::open_with_timeout(executor, transport, Duration::from_millis(50)).await;
        let Err(error) = result else {
            panic!("a silent peer cannot finish initialization");
        };
        assert!(error.contains("initialization timed out"), "{error}");
    }

    #[gpui_kit::test]
    async fn a_missing_agent_binary_is_reported(_cx: &mut gpui_kit::TestAppContext) {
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

    #[test]
    #[ignore = "spawns goose acp; requires a configured provider"]
    fn goose_initializes_over_stdio() {
        block_on_without_tokio(async {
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
        });
    }

    fn block_on_without_tokio<F: std::future::Future>(future: F) -> F::Output {
        use std::task::{Context, Poll, Wake, Waker};

        struct ThreadWaker(std::thread::Thread);
        impl Wake for ThreadWaker {
            fn wake(self: std::sync::Arc<Self>) {
                self.0.unpark();
            }
        }

        let waker = Waker::from(std::sync::Arc::new(ThreadWaker(std::thread::current())));
        let mut cx = Context::from_waker(&waker);
        let mut future = std::pin::pin!(future);
        loop {
            match future.as_mut().poll(&mut cx) {
                Poll::Ready(output) => return output,
                Poll::Pending => std::thread::park(),
            }
        }
    }

    #[test]
    #[ignore = "spawns goose acp; needs local CPA in ~/.pi/agent/models.json"]
    fn goose_runs_a_session_without_tokio_runtime() {
        let models_path =
            std::path::Path::new(&std::env::var("HOME").unwrap()).join(".pi/agent/models.json");
        let models: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(models_path).unwrap()).unwrap();
        let cpa = &models["providers"]["cpa"];
        let agent = agent_config(None)
            .env("GOOSE_PROVIDER", "openai")
            .env("GOOSE_MODEL", cpa["models"][0]["id"].as_str().unwrap())
            .env(
                "OPENAI_HOST",
                cpa["baseUrl"].as_str().unwrap().trim_end_matches("/v1"),
            )
            .env("OPENAI_API_KEY", cpa["apiKey"].as_str().unwrap());
        let result = block_on_without_tokio(async {
            Client
                .v1()
                .connect_with(
                    AcpAgent::new(agent),
                    |connection: agent_client_protocol::v1::ConnectionTo<Agent>| async move {
                        let init = connection
                            .send_request(InitializeRequest::new(ProtocolVersion::V1))
                            .block_task()
                            .await?;
                        assert!(init.agent_info.is_some());
                        let new_session = connection
                            .send_request(NewSessionRequest::new(
                                std::env::current_dir().unwrap_or_else(|_| "/".into()),
                            ))
                            .block_task()
                            .await?;
                        let prompt_response = connection
                            .send_request(PromptRequest::new(
                                new_session.session_id,
                                vec![ContentBlock::from("Reply with exactly: ok")],
                            ))
                            .block_task()
                            .await?;
                        println!("stop reason: {:?}", prompt_response.stop_reason);
                        Ok(())
                    },
                )
                .await
        });
        result.unwrap();
    }

    #[test]
    #[ignore = "spawns goose acp; lists sessions over stdio"]
    fn goose_lists_sessions_over_stdio() {
        block_on_without_tokio(async {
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
        });
    }
}
