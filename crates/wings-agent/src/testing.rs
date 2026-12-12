//! A client over channels instead of a Goose process.
//!
//! It drives the same runtime an application drives, on its own thread, so a
//! test can assert exact command sequences, feed backend events, and read the
//! published state without a window, a GPUI context or an executor of its own.

use crate::acp::Backend;
pub use crate::acp::{
    BackendEvent, Command, ConnectionEvent, Defaults, ProviderAction, ProviderSetup, RequestId,
    SessionEvent, fixtures,
};
use crate::agent::{Agent, AgentEvent, AgentSnapshot, AgentStatus};
use crate::client::{AgentClient, AgentRuntime};
use crate::model::ModelConfig;
use crate::permission::PermissionQueue;
use crate::prompt::Prompt;
use crate::provider::Providers;

use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::runtime::Runtime;
use tokio::sync::broadcast;

/// An `AgentClient` whose ACP commands are read by the test.
pub struct TestClient {
    client: AgentClient,
    commands: async_channel::Receiver<Command>,
    /// Keeps the backend event channel open: the runtime reads it forever.
    _events: async_channel::Sender<BackendEvent>,
    /// The runtime this harness drives. It is only owned when the caller is not
    /// already inside one, which is how a test without an executor uses it.
    runtime: Option<Runtime>,
}

impl TestClient {
    pub fn start() -> Self {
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
        let (acp_commands, commands_rx) = async_channel::unbounded();
        let (events_tx, events_rx) = async_channel::unbounded();
        let backend = Backend::from_sender(acp_commands);
        let providers = Providers::new(backend.clone());
        let queue = PermissionQueue::new();
        let permissions = queue.handle(commands.clone());
        let (client_events, _) = broadcast::channel(32);
        let actor = AgentRuntime::for_testing(
            backend,
            commands.clone(),
            providers.clone(),
            queue,
            client_events.clone(),
        );
        handle.spawn(actor.run(mailbox, crate::acp::BackendEvents { events: events_rx }));
        Self {
            client: AgentClient::from_parts(
                commands,
                providers,
                permissions,
                client_events,
                handle.clone(),
            ),
            commands: commands_rx,
            runtime,
            _events: events_tx,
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

    pub async fn open_session_with(
        &self,
        id: &str,
        options: Vec<agent_client_protocol::schema::v1::SessionConfigOption>,
    ) -> Agent {
        let agent = self.request_session(id).await;
        let request = self.load_request().await;
        self.feed(BackendEvent::Session(SessionEvent::Loaded {
            request,
            id: agent_client_protocol::schema::v1::SessionId::new(id.to_owned()),
            options,
        }))
        .await;
        self.wait_status(&agent, AgentStatus::Idle).await;
        agent
    }

    /// Asks for a stored session and leaves the load outstanding.
    pub async fn request_session(&self, id: &str) -> Agent {
        self.client.open(id.to_owned()).await.expect("an agent")
    }

    pub async fn prompt(&self, agent: &Agent, text: &str) {
        agent
            .prompt(Prompt::text(text))
            .await
            .expect("the prompt is accepted");
    }

    /// Sends a prompt with the blocks a viewer would build.
    pub async fn prompt_blocks(
        &self,
        agent: &Agent,
        content: Vec<agent_client_protocol::schema::v1::ContentBlock>,
    ) {
        agent
            .prompt(Prompt::new(content))
            .await
            .expect("the prompt is accepted");
    }

    /// Delivers one backend event and waits until the runtime handled it.
    pub async fn feed(&self, event: BackendEvent) {
        let (reply, handled) = tokio::sync::oneshot::channel();
        self.client
            .commands_for_tests()
            .send(crate::client::ClientCommand::TestEvent { event, reply })
            .await
            .expect("the runtime is alive");
        handled.await.expect("the event was handled");
    }

    /// The blocking form of [`Self::feed`], for tests without an executor.
    pub fn feed_blocking(&self, event: BackendEvent) {
        self.block_on(self.feed(event));
    }

    pub fn commands(&self) -> &async_channel::Receiver<Command> {
        &self.commands
    }

    /// The next command the runtime sent, waiting for it to arrive.
    pub async fn next(&self) -> Command {
        tokio::time::timeout(Duration::from_secs(2), self.commands.recv())
            .await
            .expect("a command within 2s")
            .expect("the command channel is open")
    }

    /// The blocking form of [`Self::next`], for tests without an executor.
    pub fn next_blocking(&self) -> Command {
        self.block_on(self.next())
    }

    pub async fn create_request(&self) -> RequestId {
        match self.next().await {
            Command::New { request, .. } => request,
            other => panic!("expected a create request, got {other:?}"),
        }
    }

    pub async fn load_request(&self) -> RequestId {
        match self.next().await {
            Command::Load { request, .. } => request,
            other => panic!("expected a load request, got {other:?}"),
        }
    }

    /// The blocking form of [`Self::load_request`], for tests without an executor.
    pub fn load_request_blocking(&self) -> RequestId {
        self.block_on(self.load_request())
    }

    /// The blocking form of [`Self::create_request`], for tests without an executor.
    pub fn create_request_blocking(&self) -> RequestId {
        self.block_on(self.create_request())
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

/// The prose of a prompt as it crossed the command channel.
pub fn prompt_text(content: &[agent_client_protocol::schema::v1::ContentBlock]) -> String {
    use agent_client_protocol::schema::v1::ContentBlock;
    content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text(text) => Some(text.text.clone()),
            _ => None,
        })
        .collect()
}
