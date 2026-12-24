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

#[derive(Clone)]
pub(crate) struct Connection {
    to: agent_client_protocol::v1::ConnectionTo<Agent>,
    caps: Arc<AgentCapabilities>,
}

pub(crate) struct RunningConnection {
    connection: Connection,
    stop: oneshot::Sender<()>,
    driver: Task<Result<(), Error>>,
}

impl RunningConnection {
    async fn end(self, executor: &BackgroundExecutor) {
        stop_connection(executor, self.stop, self.driver).await;
    }
}

impl Connection {
    pub(crate) async fn open(
        executor: BackgroundExecutor,
        goose_root: Option<std::path::PathBuf>,
    ) -> Result<RunningConnection, String> {
        Self::open_with(executor, AcpAgent::new(agent_config(goose_root.as_deref()))).await
    }

    pub(crate) async fn open_with(
        executor: BackgroundExecutor,
        transport: impl agent_client_protocol::ConnectTo<Client> + 'static,
    ) -> Result<RunningConnection, String> {
        Self::open_with_timeout(executor, transport, Duration::from_secs(15)).await
    }

    async fn open_with_timeout(
        executor: BackgroundExecutor,
        transport: impl agent_client_protocol::ConnectTo<Client> + 'static,
        deadline: Duration,
    ) -> Result<RunningConnection, String> {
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
                    "The agent selected an unsupported ACP version: {:?}.",
                    response.protocol_version
                ));
            }
            Ok((to, response.agent_capabilities))
        });
        let wait_executor = executor.clone();
        let wait = std::pin::pin!(async move {
            timeout(&wait_executor, deadline, initialize)
                .await
                .unwrap_or_else(|| Err("ACP initialization timed out.".into()))
        });
        let (result, task) = match select(task, wait).await {
            Either::Left((finished_result, _)) => return Err(finished(finished_result)),
            Either::Right((result, task)) => (result, task),
        };
        let (to, caps) = match result {
            Ok(ready) => ready,
            Err(error) => {
                stop_connection(&executor, stop, task).await;
                return Err(error);
            }
        };

        Ok(RunningConnection {
            connection: Self {
                to,
                caps: Arc::new(caps),
            },
            stop,
            driver: task,
        })
    }

    pub(crate) fn to(&self) -> &agent_client_protocol::v1::ConnectionTo<Agent> {
        &self.to
    }

    pub(crate) fn supports_load(&self) -> bool {
        self.caps.load_session
    }

    pub(crate) fn supports_resume(&self) -> bool {
        self.caps.session_capabilities.resume.is_some()
    }

    pub(crate) fn supports_close(&self) -> bool {
        self.caps.session_capabilities.close.is_some()
    }

    pub(crate) fn is_alive(&self) -> bool {
        !self.to.is_incoming_closed() && self.to.termination().is_none()
    }

    pub(crate) async fn terminated(&self) {
        let incoming = std::pin::pin!(self.to.incoming_closed());
        let terminated = std::pin::pin!(self.to.terminated());
        let _ = select(incoming, terminated).await;
    }
}

async fn stop_connection(
    executor: &BackgroundExecutor,
    stop: oneshot::Sender<()>,
    task: Task<Result<(), Error>>,
) {
    let _ = stop.send(());
    let _ = timeout(executor, Duration::from_secs(2), task).await;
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
        Ok(()) => "The agent stopped before the connection was ready.".to_owned(),
        Err(error) => error.to_string(),
    }
}

pub(crate) type Connect = Arc<
    dyn Fn() -> agent_client_protocol::BoxFuture<'static, Result<RunningConnection, String>>
        + Send
        + Sync,
>;

#[derive(Default)]
struct AcpState {
    running: Option<RunningConnection>,
    closed: bool,
}

struct AcpInner {
    connect: Connect,
    executor: BackgroundExecutor,
    state: futures::lock::Mutex<AcpState>,
}

#[derive(Clone)]
pub(crate) struct Acp {
    inner: Arc<AcpInner>,
}

impl Acp {
    pub(crate) fn new(
        executor: BackgroundExecutor,
        goose_root: Option<std::path::PathBuf>,
    ) -> Self {
        let connect_executor = executor.clone();
        let connect: Connect = Arc::new(move || {
            let goose_root = goose_root.clone();
            let executor = connect_executor.clone();
            Box::pin(async move { Connection::open(executor, goose_root).await })
        });
        Self::with_connect(executor, connect)
    }

    pub(crate) fn with_connect(executor: BackgroundExecutor, connect: Connect) -> Self {
        Self {
            inner: Arc::new(AcpInner {
                connect,
                executor,
                state: futures::lock::Mutex::new(AcpState::default()),
            }),
        }
    }

    pub(crate) async fn connection(&self) -> Result<Connection, String> {
        let mut state = self.inner.state.lock().await;
        if state.closed {
            return Err("The agent client has shut down.".to_owned());
        }
        if let Some(running) = state.running.as_ref()
            && running.connection.is_alive()
        {
            return Ok(running.connection.clone());
        }
        if let Some(stale) = state.running.take() {
            stale.end(&self.inner.executor).await;
        }
        let running = (self.inner.connect)().await?;
        let connection = running.connection.clone();
        state.running = Some(running);
        Ok(connection)
    }

    pub(crate) async fn shutdown(&self) {
        let running = {
            let mut state = self.inner.state.lock().await;
            state.closed = true;
            state.running.take()
        };
        if let Some(running) = running {
            running.end(&self.inner.executor).await;
        }
    }
}
