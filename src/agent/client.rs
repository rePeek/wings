//! The agent service an application starts once.
//!
//! The client owns the ACP connection, the agents it has handed out, and the
//! requests that create or load their sessions. It is the only place that reads
//! backend events; a screen never routes protocol traffic.
//!
//! Applications depend on two things here. [`Agent`] is the object a business
//! holds and executes with.

use super::acp::{
    Backend, BackendEvent, BackendEvents, BackendResult, ConnectionEvent, PendingPermission,
    ProviderEvent, RequestId, SessionEvent,
};
use super::agent::{Agent, AgentError, AgentId, AgentState, AgentStatus};
use super::conversation::Conversation;
use super::model::ModelConfig;
use super::permission::Permissions;
use super::provider::Providers;
use agent_client_protocol::schema::v1::{SessionId, SessionInfo, SessionNotification};
use gpui_kit::{App, AppContext, Context, Entity, EventEmitter, Subscription, Task};
use std::collections::HashMap;
use std::path::PathBuf;

/// What the client reports to the application itself, rather than to one agent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AgentClientEvent {
    /// The sessions Goose has stored, for the picker.
    Listed(Vec<SessionInfo>),
    /// A listing failed. The connection is unaffected.
    ListFailed(String),
}

impl EventEmitter<AgentClientEvent> for AgentClient {}

/// A create or load request Goose has not answered yet.
struct PendingRequest {
    agent: AgentId,
    kind: PendingKind,
    /// History streamed while loading, committed only if the load succeeds.
    conversation: Conversation,
}

enum PendingKind {
    New,
    Load(SessionId),
}

impl PendingKind {
    fn is_new(&self) -> bool {
        matches!(self, Self::New)
    }

    fn is_loading(&self, id: &SessionId) -> bool {
        matches!(self, Self::Load(loading) if loading == id)
    }
}

/// The shared agent service: one per application, independent of any window.
pub(crate) struct AgentClient {
    backend: Backend,
    /// Where a new session works. A business does not have to know this.
    working_dir: std::path::PathBuf,
    /// The agents this client handed out.
    agents: HashMap<AgentId, Entity<AgentState>>,
    /// Goose's session id for each agent that has one. An index, not a second
    /// copy of the agent state.
    sessions: HashMap<SessionId, AgentId>,
    pending: HashMap<RequestId, PendingRequest>,
    /// The listing request whose answer is still wanted.
    listing: Option<RequestId>,
    providers: Entity<Providers>,
    permissions: Entity<Permissions>,
    requests: u64,
    agents_issued: u64,
    _events: Option<Task<()>>,
    _quit: Option<Subscription>,
}

impl AgentClient {
    pub(crate) fn new(backend: Backend, cx: &mut Context<Self>) -> Self {
        let providers = cx.new(|_| Providers::new(backend.clone()));
        let permissions = cx.new(|_| Permissions::new());
        Self {
            backend,
            working_dir: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            agents: HashMap::new(),
            sessions: HashMap::new(),
            pending: HashMap::new(),
            listing: None,
            providers,
            permissions,
            requests: 0,
            agents_issued: 0,
            _events: None,
            _quit: None,
        }
    }

    /// Starts the client at the application level: it reads backend events for
    /// as long as the app runs, and stops the agent runtime when the app quits.
    pub(crate) fn start(backend: Backend, events: BackendEvents, cx: &mut App) -> Entity<Self> {
        let BackendEvents { events, closed } = events;
        let client = cx.new(|cx| Self::new(backend, cx));

        let events_task = cx.spawn({
            let client = client.downgrade();
            async move |cx| {
                while let Ok(event) = events.recv().await {
                    let handled = client.update(cx, |client, cx| client.receive(event, cx));
                    if handled.is_err() {
                        return;
                    }
                }
                // The runtime is gone without saying so; treat it as a drop.
                let _ = client.update(cx, |client, cx| client.connection_lost(None, cx));
            }
        });

        let quit = cx.on_app_quit({
            let client = client.downgrade();
            let closed = closed.clone();
            move |cx| {
                if let Some(client) = client.upgrade() {
                    client.update(cx, |client, _| client.shutdown());
                }
                let closed = closed.clone();
                async move {
                    let _ = closed.recv().await;
                }
            }
        });

        client.update(cx, |client, _| {
            client._events = Some(events_task);
            client._quit = Some(quit);
        });
        client
    }

    /// A new agent on a model. The session is created the first time the agent is
    /// asked to prompt, so nothing is spawned until a business needs it.
    pub(crate) fn create(&mut self, model: ModelConfig, cx: &mut Context<Self>) -> Agent {
        let id = self.next_agent();
        let state = self.spawn_agent(id, Some(model), false, cx);
        Agent::new(id, cx.entity(), state)
    }

    /// The agent for a stored session. It runs on the model and directory Goose
    /// saved with that session; one session id maps to one agent state, so a
    /// second caller gets the same handle instead of a second copy.
    pub(crate) fn open(&mut self, id: SessionId, cx: &mut Context<Self>) -> Agent {
        if let Some(agent) = self.agent_for_session(&id) {
            let state = self.agent_state(agent).expect("a registered agent");
            // A session that lost its connection is loaded again so it can
            // answer; one that is still live is shown as it is.
            if state.read(cx).status() == AgentStatus::Disconnected {
                let _ = self.resume_agent(agent, id);
            }
            return Agent::new(agent, cx.entity(), state);
        }

        let agent = self.next_agent();
        let state = self.spawn_agent(agent, None, true, cx);
        if let Err(error) = self.load_session(agent, id) {
            state.update(cx, |state, cx| state.abandon(error, cx));
        }
        Agent::new(agent, cx.entity(), state)
    }

    pub(crate) fn providers(&self) -> Entity<Providers> {
        self.providers.clone()
    }

    pub(crate) fn permissions(&self) -> Entity<Permissions> {
        self.permissions.clone()
    }

    pub(crate) fn list_sessions(&mut self) -> BackendResult<()> {
        let request = self.next_request();
        self.listing = Some(request);
        if let Err(error) = self.backend.list_sessions(request) {
            self.listing = None;
            return Err(error);
        }
        Ok(())
    }

    /// Stops the agent runtime. The application calls this once, on quit.
    pub(crate) fn shutdown(&self) {
        let _ = self.backend.shutdown();
    }

    // -----------------------------------------------------------------------
    // Requests an agent makes about itself.
    // -----------------------------------------------------------------------

    /// `session/new` for an agent that has no session yet. The client's working
    /// directory and the agent's provider go with the request.
    pub(crate) fn start_agent(
        &mut self,
        agent: AgentId,
        provider: Option<String>,
    ) -> Result<(), AgentError> {
        let working_dir = self.working_dir.clone();
        let request = self.next_request();
        self.pending.insert(
            request,
            PendingRequest {
                agent,
                kind: PendingKind::New,
                conversation: Conversation::new(),
            },
        );
        if let Err(error) = self.backend.new_session(request, working_dir, provider) {
            self.pending.remove(&request);
            return Err(AgentError::new(error));
        }
        Ok(())
    }

    /// `session/load` for an agent resuming the session it already had.
    pub(crate) fn resume_agent(&mut self, agent: AgentId, id: SessionId) -> Result<(), AgentError> {
        self.load_session(agent, id)
    }

    /// Stops the agent's turn and drops the permission requests that belong to
    /// its session, so Escape and the composer's Stop do the same thing.
    pub(crate) fn cancel_agent(&mut self, agent: AgentId, cx: &mut Context<Self>) {
        let Some(state) = self.agent_state(agent) else {
            return;
        };
        let session = state.read(cx).session_id().map(ToString::to_string);
        state.update(cx, |state, cx| state.cancel(cx));
        if let Some(session) = session {
            self.permissions.update(cx, |permissions, cx| {
                permissions.cancel_for_session(&session, cx)
            });
        }
    }
    // -----------------------------------------------------------------------
    // Event routing.
    // -----------------------------------------------------------------------

    /// Routes one backend event to the agent, provider or permission it belongs
    /// to. Events about sessions nobody holds are dropped here.
    pub(crate) fn receive(&mut self, event: BackendEvent, cx: &mut Context<Self>) {
        match event {
            BackendEvent::Session(event) => self.receive_session(event, cx),
            BackendEvent::Permission(permission) => self.request_permission(*permission, cx),
            BackendEvent::Connection(ConnectionEvent::Disconnected) => {
                self.connection_lost(None, cx)
            }
            BackendEvent::Connection(ConnectionEvent::Failed(message)) => {
                self.connection_lost(Some(message), cx);
            }
            BackendEvent::Provider(ProviderEvent::DeviceCode(code)) => {
                self.providers.update(cx, |providers, cx| {
                    providers.set_device_code(Some(code), cx)
                });
            }
        }
    }

    fn receive_session(&mut self, event: SessionEvent, cx: &mut Context<Self>) {
        match event {
            SessionEvent::Created {
                request,
                id,
                options,
            } => {
                if !self.expects(request, PendingKind::is_new) {
                    return;
                }
                let Some(pending) = self.pending.remove(&request) else {
                    return;
                };
                let agent = pending.agent;
                let Some(state) = self.agent_state(agent) else {
                    return;
                };
                self.sessions.insert(id.clone(), agent);
                state.update(cx, |state, cx| state.bind(id, options, cx));
            }
            SessionEvent::Loaded {
                request,
                id,
                options,
            } => {
                if !self.expects(request, |kind| kind.is_loading(&id)) {
                    return;
                }
                let Some(pending) = self.pending.remove(&request) else {
                    return;
                };
                let agent = pending.agent;
                let Some(state) = self.agent_state(agent) else {
                    return;
                };
                self.sessions.insert(id.clone(), agent);
                // A load commits the history streamed while it ran.
                state.update(cx, |state, cx| {
                    state.restore(id, pending.conversation, options, cx)
                });
            }
            SessionEvent::Update(notification) => self.apply(*notification, cx),
            SessionEvent::Finished { turn, id, result } => {
                if let Some(state) = self
                    .agent_for_session(&id)
                    .and_then(|a| self.agent_state(a))
                {
                    state.update(cx, |state, cx| state.finish(turn, result, cx));
                }
            }
            SessionEvent::CreateFailed { request, message } => {
                if !self.expects(request, PendingKind::is_new) {
                    return;
                }
                self.abandon(request, AgentError::new(message), cx);
            }
            SessionEvent::LoadFailed {
                request,
                id,
                message,
            } => {
                if !self.expects(request, |kind| kind.is_loading(&id)) {
                    return;
                }
                self.abandon(request, AgentError::new(message), cx);
            }
            SessionEvent::ListFailed { request, message } => {
                if self.listing != Some(request) {
                    return;
                }
                self.listing = None;
                cx.emit(AgentClientEvent::ListFailed(message));
            }
            SessionEvent::Listed { request, sessions } => {
                if self.listing != Some(request) {
                    return;
                }
                self.listing = None;
                cx.emit(AgentClientEvent::Listed(sessions));
            }
            SessionEvent::ConfigOptions { id, options } => {
                if let Some(state) = self
                    .agent_for_session(&id)
                    .and_then(|a| self.agent_state(a))
                {
                    state.update(cx, |state, cx| state.set_config_options(options, cx));
                }
            }
            SessionEvent::ConfigFailed { id, message } => {
                if let Some(state) = self
                    .agent_for_session(&id)
                    .and_then(|a| self.agent_state(a))
                {
                    state.update(cx, |state, cx| state.config_failed(message, cx));
                }
            }
        }
    }

    /// Collects history for a session that is still loading; the current
    /// transcript keeps rendering until the load succeeds.
    fn apply(&mut self, notification: SessionNotification, cx: &mut Context<Self>) {
        if let Some(pending) = self
            .pending
            .values_mut()
            .find(|pending| pending.kind.is_loading(&notification.session_id))
        {
            pending.conversation.apply(notification.update);
            return;
        }
        if let Some(state) = self
            .agent_for_session(&notification.session_id)
            .and_then(|agent| self.agent_state(agent))
        {
            state.update(cx, |state, cx| state.apply(notification.update, cx));
        }
    }

    /// A request is only accepted for a session an agent still holds; anything
    /// else is declined immediately.
    fn request_permission(&mut self, permission: PendingPermission, cx: &mut Context<Self>) {
        let id = SessionId::new(permission.session().to_owned());
        if self.agent_for_session(&id).is_some() {
            self.permissions
                .update(cx, |permissions, cx| permissions.request(permission, cx));
        } else {
            permission.select(None);
        }
    }

    /// The runtime is gone: every agent loses its turn, and a prompt that never
    /// left goes back to the business that sent it.
    fn connection_lost(&mut self, failure: Option<String>, cx: &mut Context<Self>) {
        match &failure {
            Some(message) => self
                .providers
                .update(cx, |providers, cx| providers.on_failed(message.clone(), cx)),
            None => self
                .providers
                .update(cx, |providers, cx| providers.on_disconnected(cx)),
        }
        // Nothing can be approved over a connection that is gone.
        self.permissions
            .update(cx, |permissions, cx| permissions.clear(cx));

        let pending = std::mem::take(&mut self.pending);
        let agents: Vec<_> = self.agents.values().cloned().collect();
        for state in agents {
            let error = failure.clone().map(AgentError::new);
            state.update(cx, |state, cx| state.disconnect(error, cx));
        }
        for pending in pending.into_values() {
            let Some(state) = self.agent_state(pending.agent) else {
                continue;
            };
            let error = match &failure {
                Some(message) => AgentError::new(message.clone()),
                None => AgentError::new("the connection dropped"),
            };
            state.update(cx, |state, cx| state.abandon(error, cx));
        }
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // Internals.
    // -----------------------------------------------------------------------

    fn spawn_agent(
        &mut self,
        id: AgentId,
        model: Option<ModelConfig>,
        loading: bool,
        cx: &mut Context<Self>,
    ) -> Entity<AgentState> {
        let client = cx.entity().downgrade();
        let backend = self.backend.clone();
        let state = cx.new(|_| {
            if loading {
                AgentState::loading(id, client, backend)
            } else {
                AgentState::new(id, client, backend, model.unwrap_or_default())
            }
        });
        self.agents.insert(id, state.clone());
        state
    }

    fn load_session(&mut self, agent: AgentId, id: SessionId) -> Result<(), AgentError> {
        let working_dir = self.working_dir.clone();
        let request = self.next_request();
        self.pending.insert(
            request,
            PendingRequest {
                agent,
                kind: PendingKind::Load(id.clone()),
                conversation: Conversation::new(),
            },
        );
        if let Err(error) = self.backend.load_session(request, id, working_dir) {
            self.pending.remove(&request);
            return Err(AgentError::new(error));
        }
        Ok(())
    }

    /// Rejects the pending request and hands its agent the error.
    fn abandon(&mut self, request: RequestId, error: AgentError, cx: &mut Context<Self>) {
        let Some(pending) = self.pending.remove(&request) else {
            return;
        };
        let Some(state) = self.agent_state(pending.agent) else {
            return;
        };
        state.update(cx, |state, cx| state.abandon(error, cx));
    }

    fn expects(&self, request: RequestId, kind: impl Fn(&PendingKind) -> bool) -> bool {
        self.pending
            .get(&request)
            .is_some_and(|pending| kind(&pending.kind))
    }

    fn agent_state(&self, agent: AgentId) -> Option<Entity<AgentState>> {
        self.agents.get(&agent).cloned()
    }

    fn agent_for_session(&self, id: &SessionId) -> Option<AgentId> {
        self.sessions.get(id).copied().or_else(|| {
            self.pending
                .values()
                .find(|pending| pending.kind.is_loading(id))
                .map(|pending| pending.agent)
        })
    }

    fn next_agent(&mut self) -> AgentId {
        self.agents_issued += 1;
        AgentId::new(self.agents_issued)
    }

    fn next_request(&mut self) -> RequestId {
        self.requests += 1;
        RequestId::new(self.requests)
    }

    /// The request whose answer is still outstanding, for tests that answer it.
    #[cfg(test)]
    pub(crate) fn pending_request(&self) -> RequestId {
        self.pending
            .keys()
            .next()
            .copied()
            .or(self.listing)
            .expect("an outstanding request")
    }
}

#[cfg(test)]
mod tests {
    use crate::agent::testing::{
        BackendEvent, Command, ConnectionEvent, RequestId, SessionEvent, TestClient, fixtures,
    };
    use crate::agent::{AgentClientEvent, AgentStatus};
    use agent_client_protocol::schema::v1::{
        ConfigOptionUpdate, PromptResponse, SessionConfigOption, SessionConfigOptionValue,
        SessionConfigSelectOption, SessionId, SessionNotification, SessionUpdate, StopReason,
    };
    use gpui_kit::{Subscription, TestAppContext};
    use std::cell::RefCell;
    use std::rc::Rc;

    fn option() -> SessionConfigOption {
        SessionConfigOption::select(
            "thinking",
            "Thinking effort",
            "medium",
            vec![
                SessionConfigSelectOption::new("low", "Low"),
                SessionConfigSelectOption::new("medium", "Medium"),
            ],
        )
    }

    #[gpui_kit::test]
    fn two_agents_keep_their_own_sessions_and_messages(cx: &mut TestAppContext) {
        let agents = TestClient::open(cx);
        let first = agents.create(cx);
        let second = agents.create(cx);

        agents.prompt(&first, "for one", cx);
        agents.prompt(&second, "for two", cx);
        let Command::New {
            request: first_new, ..
        } = agents.next()
        else {
            panic!("expected a create request");
        };
        let Command::New {
            request: second_new,
            ..
        } = agents.next()
        else {
            panic!("expected a create request");
        };

        agents.feed(
            BackendEvent::Session(SessionEvent::Created {
                request: first_new,
                id: SessionId::new("one"),
                options: Vec::new(),
            }),
            cx,
        );
        let Command::Prompt {
            session, content, ..
        } = agents.next()
        else {
            panic!("expected a prompt");
        };
        assert_eq!(session, "one");
        assert_eq!(crate::agent::testing::prompt_text(&content), "for one");

        agents.feed(
            BackendEvent::Session(SessionEvent::Created {
                request: second_new,
                id: SessionId::new("two"),
                options: Vec::new(),
            }),
            cx,
        );
        let Command::Prompt {
            session, content, ..
        } = agents.next()
        else {
            panic!("expected a prompt");
        };
        assert_eq!(session, "two");
        assert_eq!(crate::agent::testing::prompt_text(&content), "for two");

        // A chunk belongs to the session that produced it.
        agents.feed(history("two", "answer two"), cx);
        assert_eq!(cx.update(|cx| first.messages(cx).len()), 1);
        assert_eq!(cx.update(|cx| second.messages(cx).len()), 2);
        assert_eq!(cx.update(|cx| second.messages(cx)[1].text()), "answer two");
    }

    fn history(session: &str, text: &str) -> BackendEvent {
        BackendEvent::Session(SessionEvent::Update(Box::new(SessionNotification::new(
            SessionId::new(session.to_owned()),
            SessionUpdate::AgentMessageChunk(agent_client_protocol::schema::v1::ContentChunk::new(
                text.to_owned().into(),
            )),
        ))))
    }

    #[gpui_kit::test]
    fn a_create_answer_for_a_request_nobody_waits_on_opens_nothing(cx: &mut TestAppContext) {
        let agents = TestClient::open(cx);
        let agent = agents.create(cx);
        agents.prompt(&agent, "hello", cx);
        agents.create_request();

        agents.feed(
            BackendEvent::Session(SessionEvent::Created {
                request: RequestId::new(9999),
                id: SessionId::new("ghost"),
                options: Vec::new(),
            }),
            cx,
        );
        assert_eq!(cx.update(|cx| agent.status(cx)), AgentStatus::Creating);
        assert!(cx.update(|cx| agent.session_id(cx)).is_none());
        assert!(agents.commands.try_recv().is_err());
    }

    #[gpui_kit::test]
    fn config_options_follow_the_agent(cx: &mut TestAppContext) {
        let agents = TestClient::open(cx);
        let agent = agents.open_session("one", cx);
        assert!(cx.update(|cx| agent.config_options(cx).is_empty()));

        agents.feed(
            BackendEvent::Session(SessionEvent::Update(Box::new(SessionNotification::new(
                SessionId::new("one"),
                SessionUpdate::ConfigOptionUpdate(ConfigOptionUpdate::new(vec![option()])),
            )))),
            cx,
        );
        assert_eq!(cx.update(|cx| agent.config_options(cx).len()), 1);

        // The response to a change replaces the list as well.
        agents.feed(
            BackendEvent::Session(SessionEvent::ConfigOptions {
                id: SessionId::new("one"),
                options: Vec::new(),
            }),
            cx,
        );
        assert!(cx.update(|cx| agent.config_options(cx).is_empty()));
    }

    #[gpui_kit::test]
    fn a_config_change_is_sent_to_the_agent(cx: &mut TestAppContext) {
        let agents = TestClient::open(cx);
        let agent = agents.open_session("one", cx);
        agents.feed(
            BackendEvent::Session(SessionEvent::ConfigOptions {
                id: SessionId::new("one"),
                options: vec![option()],
            }),
            cx,
        );

        cx.update(|cx| agent.set_config_choice("thinking".into(), "low".into(), cx));
        assert_eq!(
            agents.next(),
            Command::SetConfigOption {
                session: "one".into(),
                config_id: "thinking".into(),
                value: SessionConfigOptionValue::value_id("low"),
            }
        );
        assert_eq!(cx.update(|cx| agent.status(cx)), AgentStatus::Configuring);

        agents.feed(
            BackendEvent::Session(SessionEvent::ConfigFailed {
                id: SessionId::new("one"),
                message: "not allowed".into(),
            }),
            cx,
        );
        assert_eq!(cx.update(|cx| agent.status(cx)), AgentStatus::Idle);
        assert!(cx.update(|cx| agent.error(cx)).is_some());
    }

    #[gpui_kit::test]
    fn permissions_are_queued_only_for_sessions_an_agent_holds(cx: &mut TestAppContext) {
        let agents = TestClient::open(cx);
        let permissions = agents
            .client
            .read_with(cx, |client, _| client.permissions());
        let (unknown, mut unknown_reply) = fixtures::permission("nobody");
        agents.feed(unknown, cx);
        unknown_reply.assert_cancelled();

        agents.open_session("one", cx);
        let (known, mut known_reply) = fixtures::permission("one");
        agents.feed(known, cx);
        let id = permissions
            .read_with(cx, |permissions, _| permissions.active().map(|p| p.id()))
            .expect("the request is on screen");
        known_reply.assert_pending();
        permissions.update(cx, |permissions, cx| {
            permissions.resolve(id, Some("allow".into()), cx)
        });
        known_reply.assert_selected("allow");
    }

    #[gpui_kit::test]
    fn a_listing_is_reported_to_the_application(cx: &mut TestAppContext) {
        let agents = TestClient::open(cx);
        let seen = Rc::new(RefCell::new(Vec::new()));
        let sink = seen.clone();
        let _subscription: Subscription = cx.update(|cx| {
            cx.subscribe(&agents.client, move |_, event: &AgentClientEvent, _| {
                sink.borrow_mut().push(event.clone())
            })
        });

        cx.update(|cx| agents.client.update(cx, |client, _| client.list_sessions()))
            .expect("the backend channel is open");
        let Command::List { request } = agents.next() else {
            panic!("expected a listing request");
        };
        agents.feed(TestClient::listed(request, &["one"]), cx);
        assert!(matches!(
            seen.borrow().first(),
            Some(AgentClientEvent::Listed(sessions)) if sessions.len() == 1
        ));

        cx.update(|cx| agents.client.update(cx, |client, _| client.list_sessions()))
            .expect("the backend channel is open");
        let Command::List { request } = agents.next() else {
            panic!("expected a listing request");
        };
        agents.feed(
            BackendEvent::Session(SessionEvent::ListFailed {
                request,
                message: "offline".into(),
            }),
            cx,
        );
        assert!(matches!(
            seen.borrow().last(),
            Some(AgentClientEvent::ListFailed(message)) if message == "offline"
        ));
    }

    #[gpui_kit::test]
    fn a_dropped_connection_returns_a_prompt_that_never_left(cx: &mut TestAppContext) {
        let agents = TestClient::open(cx);
        let agent = agents.create(cx);
        agents.prompt(&agent, "keep me", cx);
        agents.create_request();

        agents.feed(BackendEvent::Connection(ConnectionEvent::Disconnected), cx);
        assert_eq!(cx.update(|cx| agent.status(cx)), AgentStatus::Ready);
        assert!(cx.update(|cx| agent.error(cx)).is_some());
        assert!(cx.update(|cx| agent.session_id(cx)).is_none());
    }

    #[gpui_kit::test]
    fn a_late_turn_result_is_still_routed_after_a_reload(cx: &mut TestAppContext) {
        let agents = TestClient::open(cx);
        let agent = agents.open_session("one", cx);
        agents.prompt(&agent, "hello", cx);
        let Command::Prompt { turn, .. } = agents.next() else {
            panic!("expected a prompt");
        };
        agents.feed(
            BackendEvent::Session(SessionEvent::Finished {
                turn,
                id: SessionId::new("one"),
                result: Ok(PromptResponse::new(StopReason::EndTurn)),
            }),
            cx,
        );
        assert_eq!(cx.update(|cx| agent.status(cx)), AgentStatus::Idle);
    }
}
