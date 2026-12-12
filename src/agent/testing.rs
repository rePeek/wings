//! Test support for the agent module: a client wired to a channel instead of a
//! real Goose process, so an agent can be exercised without a window.

pub(crate) use super::acp::{
    Backend, BackendEvent, Command, ConnectionEvent, Defaults, ProviderAction, ProviderSetup,
    RequestId, SessionEvent, fixtures,
};
use super::agent::Agent;
use super::model::ModelConfig;
use super::{AgentClient, Prompt};
use agent_client_protocol::schema::v1::{SessionId, SessionInfo};
use gpui_kit::{AppContext, Entity, TestAppContext};

/// An `AgentClient` whose commands are read by the test.
pub(crate) struct TestClient {
    pub(crate) client: Entity<AgentClient>,
    pub(crate) commands: async_channel::Receiver<Command>,
}

impl TestClient {
    pub(crate) fn open(cx: &mut TestAppContext) -> Self {
        let (tx, commands) = async_channel::unbounded();
        let client = cx.new(|cx| AgentClient::new(Backend::from_sender(tx), cx));
        Self { client, commands }
    }

    /// A new agent, the way a business asks for one. It leaves the model to
    /// Goose unless the test names one.
    pub(crate) fn create(&self, cx: &mut TestAppContext) -> Agent {
        self.create_with(ModelConfig::default(), cx)
    }

    pub(crate) fn create_with(&self, model: ModelConfig, cx: &mut TestAppContext) -> Agent {
        self.client
            .update(cx, |client, cx| client.create(model, cx))
    }

    /// Asks the client for a stored session and answers the load.
    pub(crate) fn open_session(&self, id: &str, cx: &mut TestAppContext) -> Agent {
        let agent = self.request_session(id, cx);
        // The load command is not what these tests are about.
        let _ = self.commands.try_recv();
        let request = self.pending(cx);
        self.feed(
            BackendEvent::Session(SessionEvent::Loaded {
                request,
                id: SessionId::new(id.to_owned()),
                options: Vec::new(),
            }),
            cx,
        );
        agent
    }

    /// Asks for a stored session and leaves the request outstanding.
    pub(crate) fn request_session(&self, id: &str, cx: &mut TestAppContext) -> Agent {
        self.client.update(cx, |client, cx| {
            client.open(SessionId::new(id.to_owned()), cx)
        })
    }

    pub(crate) fn feed(&self, event: BackendEvent, cx: &mut TestAppContext) {
        self.client
            .update(cx, |client, cx| client.receive(event, cx));
    }

    pub(crate) fn pending(&self, cx: &mut TestAppContext) -> RequestId {
        self.client
            .read_with(cx, |client, _| client.pending_request())
    }

    pub(crate) fn next(&self) -> Command {
        self.commands.try_recv().expect("a command")
    }

    pub(crate) fn create_request(&self) -> RequestId {
        match self.next() {
            Command::New { request, .. } => request,
            other => panic!("expected a create request, got {other:?}"),
        }
    }

    pub(crate) fn prompt(&self, agent: &Agent, text: &str, cx: &mut TestAppContext) {
        let prompt = Prompt::text(text);
        let sent = cx.update(|cx| agent.prompt(prompt, cx));
        assert!(sent.is_ok(), "the prompt should be accepted");
    }

    pub(crate) fn listed(request: RequestId, ids: &[&str]) -> BackendEvent {
        BackendEvent::Session(SessionEvent::Listed {
            request,
            sessions: ids
                .iter()
                .map(|id| {
                    SessionInfo::new(
                        SessionId::new((*id).to_owned()),
                        std::path::PathBuf::from("/"),
                    )
                })
                .collect(),
        })
    }
}

/// The prose of a prompt as it crossed the command channel.
pub(crate) fn prompt_text(content: &[agent_client_protocol::schema::v1::ContentBlock]) -> String {
    use agent_client_protocol::schema::v1::ContentBlock;
    content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text(text) => Some(text.text.clone()),
            _ => None,
        })
        .collect()
}

impl TestClient {
    /// Sends a prompt with the blocks a viewer would build.
    pub(crate) fn prompt_blocks(
        &self,
        agent: &Agent,
        content: Vec<agent_client_protocol::schema::v1::ContentBlock>,
        cx: &mut TestAppContext,
    ) {
        let prompt = Prompt::new(content);
        let sent = cx.update(|cx| agent.prompt(prompt, cx));
        assert!(sent.is_ok(), "the prompt should be accepted");
    }
}

impl TestClient {
    /// Opens a stored session whose load reports these config options.
    pub(crate) fn open_session_with(
        &self,
        id: &str,
        options: Vec<agent_client_protocol::schema::v1::SessionConfigOption>,
        cx: &mut TestAppContext,
    ) -> Agent {
        let agent = self.request_session(id, cx);
        let _ = self.commands.try_recv();
        let request = self.pending(cx);
        self.feed(
            BackendEvent::Session(SessionEvent::Loaded {
                request,
                id: SessionId::new(id.to_owned()),
                options,
            }),
            cx,
        );
        agent
    }
}
