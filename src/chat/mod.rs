//! Chat business logic: the session the window is showing, the model a new
//! conversation starts on, and the composer draft around it.
//!
//! A blank conversation owns no agent session until its first prompt is sent.

#[cfg(test)]
pub(crate) mod api_tests;
pub(crate) mod model;
pub(crate) mod options;
pub(crate) mod permission;
pub(crate) mod runner;
pub(crate) mod session;
#[cfg(test)]
pub(crate) mod session_and_capabilities;
pub(crate) mod submission;
#[cfg(test)]
pub(crate) mod testing;
pub(crate) mod transcript;

pub(crate) use crate::acp::{AcpConnection, Launch};
pub use agent_client_protocol::v1::schema;
pub use model::ModelConfig;
pub use permission::{PermissionId, PermissionView};
pub use session::{AgentError, AgentStatus};
pub use submission::Submission;
#[cfg(test)]
pub use transcript::MessageId;
pub use transcript::{Message, MessageContent, Role, TranscriptChange};

use crate::acp::{Connection, DispatchItem, PendingPermission, SessionReload, SessionStart};
use crate::chat::options::AgentOptions;
use crate::chat::permission::PermissionQueue;
use crate::chat::runner::{RunnerCommand, RunnerEvent, next_event, spawn_runner};
use crate::chat::schema::{
    AgentCapabilities, McpServer, PermissionOptionId, SessionConfigId, SessionConfigKind,
    SessionConfigOption, SessionConfigOptionValue, SessionConfigSelectOptions, SessionId,
};
use crate::chat::session::{
    ActiveTurn, ConfigStep, PendingConfigChoice, Request, SubmissionRejection, Transition,
};
use crate::chat::submission::Submission as ChatSubmission;
use crate::chat::transcript::Transcript;
use agent_client_protocol::Agent as AgentRole;
use gpui_kit::*;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

/// What Chat reports after the fact: a prompt that never reached the agent goes
/// back to the composer, and a transcript change names the one message a screen
/// has to touch.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ChatEvent {
    RestoreDraft(String),
    Transcript(TranscriptChange),
}

impl EventEmitter<ChatEvent> for Chat {}

struct RunnerHandle {
    commands: async_channel::Sender<RunnerCommand>,
}

pub(crate) struct Chat {
    client: AcpConnection,
    /// The model the next conversation starts on when the agent reports no
    /// options of its own: what `model.json` said.
    model: ModelConfig,

    session_id: Option<SessionId>,
    working_dir: PathBuf,
    mcp_servers: Vec<McpServer>,
    requested: ModelConfig,
    session_model: ModelConfig,
    model_refused: Option<AgentError>,
    config_options: Vec<SessionConfigOption>,
    capabilities: Option<Arc<AgentCapabilities>>,
    permission: Option<PermissionView>,
    status: AgentStatus,
    transcript: Transcript,
    active_turn: Option<ActiveTurn>,
    pending_config: Vec<ConfigStep>,
    pending_config_choice: Option<PendingConfigChoice>,
    error: Option<AgentError>,
    rejection: Option<SubmissionRejection>,
    permission_queue: PermissionQueue,
    loading: bool,
    creating: bool,

    /// Why the last picked session or created session could not be shown.
    load_error: Option<AgentError>,
    connection: Option<Arc<Connection>>,
    runner: Option<RunnerHandle>,
    runner_generation: u64,
    session_epoch: u64,
    _events: Option<Task<()>>,
    _loading: Option<Task<()>>,
}

impl Chat {
    pub(crate) fn new(client: AcpConnection, model: ModelConfig, _cx: &mut Context<Self>) -> Self {
        let working_dir = client.working_dir().to_path_buf();
        Self {
            client,
            model: model.clone(),
            session_id: None,
            working_dir,
            mcp_servers: Vec::new(),
            requested: model,
            session_model: ModelConfig::default(),
            model_refused: None,
            config_options: Vec::new(),
            capabilities: None,
            permission: None,
            status: AgentStatus::Idle,
            transcript: Transcript::new(),
            active_turn: None,
            pending_config: Vec::new(),
            pending_config_choice: None,
            error: None,
            rejection: None,
            permission_queue: PermissionQueue::new(),
            loading: false,
            creating: false,
            load_error: None,
            connection: None,
            runner: None,
            runner_generation: 0,
            session_epoch: 0,
            _events: None,
            _loading: None,
        }
    }

    /// Accepts the draft and sends it. A blank conversation creates its agent
    /// asynchronously; an agent that will not take the prompt says so, and the
    /// text comes back.
    pub(crate) fn send(&mut self, text: String, cx: &mut Context<Self>) -> bool {
        if !matches!(self.state(), AgentStatus::Idle | AgentStatus::Disconnected)
            || text.trim().is_empty()
            || self.configuring()
        {
            return false;
        }
        self.load_error = None;
        let submission = ChatSubmission::from(text.clone());

        if self.session_id.is_none() {
            self.creating = true;
            cx.notify();
            let client = self.client.clone();
            let model = self.next_model();
            let options = AgentOptions {
                model,
                working_dir: Some(self.working_dir.clone()),
                mcp_servers: Vec::new(),
            };
            let chat = cx.weak_entity();
            cx.spawn(async move |_, cx| {
                let started = cx
                    .background_spawn(async move { client.create_session(options).await })
                    .await;
                if let Some(chat) = chat.upgrade() {
                    chat.update(cx, |chat, cx| {
                        chat.on_started(started, submission, text, cx);
                    });
                }
            })
            .detach();
            return true;
        }

        match self.submit_state(submission) {
            Ok(transition) => self.apply_transition(transition, cx),
            Err(_) => {
                cx.emit(ChatEvent::RestoreDraft(text));
                cx.notify();
            }
        }
        true
    }

    fn on_started(
        &mut self,
        started: Result<SessionStart, AgentError>,
        submission: ChatSubmission,
        text: String,
        cx: &mut Context<Self>,
    ) {
        self.creating = false;
        match started {
            Err(error) => {
                self.load_error = Some(error);
                cx.emit(ChatEvent::RestoreDraft(text));
                cx.notify();
            }
            Ok(start) => {
                self.stop_runner();
                self.session_epoch = self.session_epoch.wrapping_add(1);
                let model = self.next_model();
                let options = AgentOptions {
                    model,
                    working_dir: Some(self.working_dir.clone()),
                    mcp_servers: Vec::new(),
                };
                self.init_state(start.session.session_id().clone(), options);
                self.capabilities = Some(start.capabilities);
                self.connection = Some(start.connection.clone());
                let activation = self.activate_state(start.config_options, Vec::new());
                self.install_runner(start.connection, start.session, cx);
                self.apply_transition(activation, cx);
                match self.submit_state(submission) {
                    Ok(transition) => self.apply_transition(transition, cx),
                    Err(error) => {
                        self.error = Some(error);
                        cx.emit(ChatEvent::RestoreDraft(text));
                    }
                }
                cx.notify();
            }
        }
    }

    /// Stops the running turn. The agent drops the permission requests that
    /// belong to its session, so Escape and the composer's Stop agree.
    pub(crate) fn cancel(&mut self, cx: &mut Context<Self>) {
        if let Ok(transition) = self.cancel_state() {
            self.apply_transition(transition, cx);
        }
        cx.notify();
    }

    /// A new blank conversation on the model the agent is set to.
    pub(crate) fn new_conversation(&mut self, cx: &mut Context<Self>) {
        if matches!(
            self.state(),
            AgentStatus::Executing | AgentStatus::Cancelling
        ) {
            return;
        }
        self.model = self.next_model();
        self.stop_runner();
        self.session_epoch = self.session_epoch.wrapping_add(1);
        self.session_id = None;
        self.status = AgentStatus::Idle;
        self.requested = self.model.clone();
        self.session_model = ModelConfig::default();
        self.model_refused = None;
        self.config_options.clear();
        self.capabilities = None;
        self.permission = None;
        self.transcript = Transcript::new();
        self.active_turn = None;
        self.pending_config.clear();
        self.pending_config_choice = None;
        self.error = None;
        self.rejection = None;
        self.permission_queue = PermissionQueue::new();
        self.loading = false;
        self.creating = false;
        self.load_error = None;
        self.connection = None;
        self._events = None;
        self._loading = None;
        cx.emit(ChatEvent::Transcript(TranscriptChange::Reset));
        cx.notify();
    }

    /// Shows a stored session. It keeps the model and directory Goose saved with
    /// it, and replaces what is shown only once its history is there.
    pub(crate) fn load_conversation(&mut self, session: String, cx: &mut Context<Self>) {
        if !self.state().is_ready() {
            return;
        }
        self.loading = true;
        let client = self.client.clone();
        let session = SessionId::new(session);
        let epoch = self.session_epoch;
        let chat = cx.weak_entity();
        self._loading = Some(cx.spawn(async move |_, cx| {
            let opened = cx
                .background_spawn(async move { client.open_session(session).await })
                .await;
            if let Some(chat) = chat.upgrade() {
                chat.update(cx, |chat, cx| {
                    chat.on_opened(opened, epoch, cx);
                });
            }
        }));
        cx.notify();
    }

    fn on_opened(
        &mut self,
        opened: Result<SessionReload, AgentError>,
        epoch: u64,
        cx: &mut Context<Self>,
    ) {
        if epoch != self.session_epoch {
            return;
        }
        self.loading = false;
        match opened {
            Err(error) => {
                self.load_error = Some(error);
                cx.notify();
            }
            Ok(reload) => {
                self.load_error = None;
                self.adopt_opened(reload, cx);
            }
        }
    }

    fn adopt_opened(&mut self, reload: SessionReload, cx: &mut Context<Self>) {
        self.stop_runner();
        self.session_epoch = self.session_epoch.wrapping_add(1);
        let session_id = reload.session.session_id().clone();
        let working_dir = self.working_dir.clone();
        self.init_state(
            session_id,
            AgentOptions {
                working_dir: Some(working_dir),
                ..Default::default()
            },
        );
        self.loading = false;
        self.creating = false;
        self.load_error = None;
        self.capabilities = Some(reload.capabilities);
        self.connection = Some(reload.connection.clone());
        self.begin_restore_state(reload.config_options, Transcript::new());
        for item in reload.replay {
            self.apply_replay_item(item, cx);
        }
        self.install_runner(reload.connection, reload.session, cx);
        let transition = self.finish_restore_state();
        self.apply_transition(transition, cx);
        cx.notify();
    }

    fn apply_replay_item(&mut self, item: DispatchItem, cx: &mut Context<Self>) {
        match item {
            DispatchItem::Update(update) => {
                let transition = self.apply_update_state(update);
                self.apply_transition(transition, cx);
            }
            DispatchItem::Permission(permission) => self.enqueue_permission(permission, cx),
        }
    }

    /// Model, thinking effort and whatever else the agent offers for this session.
    pub(crate) fn config_options(&self) -> Rc<Vec<ConfigOption>> {
        Rc::new(options(&self.config_options))
    }

    pub(crate) fn set_config_choice(
        &mut self,
        config_id: String,
        value: String,
        cx: &mut Context<Self>,
    ) {
        if self.state() != AgentStatus::Idle || self.session_id.is_none() {
            return;
        }
        let option = self
            .config_options
            .iter()
            .find(|option| option.id.to_string() == config_id)
            .cloned();
        let value = match option.as_ref().map(|option| &option.kind) {
            Some(SessionConfigKind::Boolean(_)) => {
                SessionConfigOptionValue::boolean(value == "true")
            }
            _ => SessionConfigOptionValue::value_id(value),
        };
        let id = SessionConfigId::new(config_id);
        if let Ok(transition) = self.set_config_option_state(id, value) {
            self.apply_transition(transition, cx);
        }
        cx.notify();
    }

    /// The transcript as the session published it.
    pub(crate) fn messages(&self) -> Arc<Vec<Arc<Message>>> {
        self.transcript.shared()
    }

    pub(crate) fn permission(&self) -> Option<PermissionView> {
        self.permission.clone()
    }

    pub(crate) fn resolve_permission(
        &mut self,
        id: PermissionId,
        selection: Option<PermissionOptionId>,
        cx: &mut Context<Self>,
    ) -> bool {
        let resolved = self.permission_queue.resolve(id, selection);
        self.sync_permission(cx);
        resolved
    }

    pub(crate) fn sync_permission(&mut self, cx: &mut Context<Self>) {
        let view = self.permission_queue.view();
        if view != self.permission {
            self.permission = view;
            cx.notify();
        }
    }

    pub(crate) fn state(&self) -> AgentStatus {
        self.status()
    }

    #[cfg(test)]
    pub(crate) fn id(&self) -> Option<SessionId> {
        self.session_id.clone()
    }

    pub(crate) fn error(&self) -> Option<AgentError> {
        self.load_error.clone().or_else(|| self.error.clone())
    }

    /// True while a config change is on its way to the agent.
    pub(crate) fn configuring(&self) -> bool {
        self.status == AgentStatus::Configuring
    }

    /// What a conversation created now would run on: the agent's confirmed
    /// choices when it reports them, otherwise the model Wings started with.
    fn next_model(&self) -> ModelConfig {
        let choice =
            |id: &str| current(&self.config_options, id).filter(|current| !current.is_empty());
        ModelConfig {
            provider_id: choice("provider").unwrap_or_else(|| self.model.provider_id.clone()),
            model_id: choice("model").unwrap_or_else(|| self.model.model_id.clone()),
            thinking_effort: choice("thinking_effort")
                .or_else(|| self.model.thinking_effort.clone()),
        }
    }

    fn apply_transition(&mut self, mut transition: Transition, cx: &mut Context<Self>) {
        for change in transition.transcript.drain(..) {
            cx.emit(ChatEvent::Transcript(change));
        }
        if let Some(text) = transition.restore_draft.take() {
            cx.emit(ChatEvent::RestoreDraft(text));
        }
        if let Some(request) = transition.request.take() {
            self.dispatch_request(request, cx);
        }
        if transition.state_changed {
            cx.notify();
        }
    }

    fn dispatch_request(&mut self, request: Request, cx: &mut Context<Self>) {
        match &request {
            Request::Prompt { turn, content, .. } => {
                if let Some(runner) = &self.runner
                    && runner
                        .commands
                        .try_send(RunnerCommand::Prompt {
                            turn: *turn,
                            content: content.clone(),
                        })
                        .is_ok()
                {
                    return;
                }
            }
            Request::SetConfigOption {
                config_id, value, ..
            } => {
                if let Some(runner) = &self.runner
                    && runner
                        .commands
                        .try_send(RunnerCommand::SetConfigOption {
                            config_id: config_id.clone(),
                            value: value.clone(),
                        })
                        .is_ok()
                {
                    return;
                }
            }
            Request::Cancel { .. } => {
                if let Some(runner) = &self.runner
                    && runner.commands.try_send(RunnerCommand::Cancel).is_ok()
                {
                    return;
                }
            }
            Request::LoadSession { session } => {
                self.spawn_reload(session.clone(), cx);
                return;
            }
        }
        let error = AgentError::new("the agent is not connected");
        let transition = if matches!(request, Request::SetConfigOption { .. }) {
            self.on_config_failure_state(error.message().to_owned())
        } else {
            self.on_dispatch_failure_state(&request, error)
        };
        self.apply_transition(transition, cx);
    }

    fn spawn_reload(&mut self, session: SessionId, cx: &mut Context<Self>) {
        let client = self.client.clone();
        let working_dir = self.working_dir.clone();
        let mcp_servers = self.mcp_servers.clone();
        let epoch = self.session_epoch;
        let chat = cx.weak_entity();
        cx.spawn(async move |_, cx| {
            let reloaded = cx
                .background_spawn(async move {
                    client
                        .reload_session(session, working_dir, mcp_servers)
                        .await
                })
                .await;
            if let Some(chat) = chat.upgrade() {
                chat.update(cx, |chat, cx| {
                    chat.on_reloaded(reloaded, epoch, cx);
                });
            }
        })
        .detach();
    }

    fn on_reloaded(
        &mut self,
        reloaded: Result<SessionReload, AgentError>,
        epoch: u64,
        cx: &mut Context<Self>,
    ) {
        if epoch != self.session_epoch {
            return;
        }
        match reloaded {
            Err(error) => {
                let transition = self.abandon_load_state(error);
                self.apply_transition(transition, cx);
            }
            Ok(reload) => self.adopt_reloaded(reload, cx),
        }
    }

    fn adopt_reloaded(&mut self, reload: SessionReload, cx: &mut Context<Self>) {
        let resume = reload.resume;
        let transcript = if resume {
            self.transcript.clone()
        } else {
            Transcript::new()
        };
        self.stop_runner();
        self.capabilities = Some(reload.capabilities.clone());
        self.connection = Some(reload.connection.clone());
        self.begin_restore_state(reload.config_options, transcript);
        for item in reload.replay {
            self.apply_replay_item(item, cx);
        }
        self.install_runner(reload.connection, reload.session, cx);
        let transition = self.finish_restore_state();
        self.apply_transition(transition, cx);
        cx.notify();
    }

    fn install_runner(
        &mut self,
        connection: Arc<Connection>,
        session: agent_client_protocol::v1::ActiveSession<'static, AgentRole>,
        cx: &mut Context<Self>,
    ) {
        self.connection = Some(connection.clone());
        self.runner_generation = self.runner_generation.wrapping_add(1);
        let generation = self.runner_generation;
        let (events_tx, events_rx) = async_channel::unbounded();
        let commands = spawn_runner(
            self.client.runtime().clone(),
            connection,
            session,
            events_tx,
        );
        self.runner = Some(RunnerHandle { commands });
        let chat = cx.weak_entity();
        self._events = Some(cx.spawn(async move |_, cx| {
            while let Some(event) = next_event(&events_rx).await {
                let Some(chat) = chat.upgrade() else {
                    return;
                };
                let mut stale = false;
                chat.update(cx, |chat, cx| {
                    if chat.runner_generation != generation {
                        stale = true;
                        return;
                    }
                    chat.on_runner_event(event, cx);
                });
                if stale {
                    return;
                }
            }
        }));
    }

    fn on_runner_event(&mut self, event: RunnerEvent, cx: &mut Context<Self>) {
        match event {
            RunnerEvent::Update(update) => {
                let transition = self.apply_update_state(update);
                self.apply_transition(transition, cx);
            }
            RunnerEvent::Permission(permission) => {
                self.enqueue_permission(permission, cx);
            }
            RunnerEvent::PromptAccepted { turn, content } => {
                let Some(session) = self.session_id.clone() else {
                    return;
                };
                let request = Request::Prompt {
                    session,
                    turn,
                    content,
                };
                let transition = self.record_prompt_handoff_state(&request);
                self.apply_transition(transition, cx);
            }
            RunnerEvent::PromptRejected { turn, error } => {
                let Some(session) = self.session_id.clone() else {
                    return;
                };
                let request = Request::Prompt {
                    session,
                    turn,
                    content: Vec::new(),
                };
                let transition = self.on_dispatch_failure_state(&request, error);
                self.apply_transition(transition, cx);
            }
            RunnerEvent::PromptFinished(result) => {
                if let Some(turn) = self.active_turn_id() {
                    let transition = self.finish_state(turn, result);
                    self.apply_transition(transition, cx);
                }
            }
            RunnerEvent::ConfigFinished(result) => {
                let transition = match result {
                    Ok(options) => self.on_config_response_state(options),
                    Err(error) => self.on_config_failure_state(error.to_string()),
                };
                self.apply_transition(transition, cx);
            }
            RunnerEvent::CancelFailed(error) => {
                let Some(session) = self.session_id.clone() else {
                    return;
                };
                let request = Request::Cancel { session };
                let transition = self.on_dispatch_failure_state(&request, error);
                self.apply_transition(transition, cx);
            }
            RunnerEvent::Disconnected => self.on_disconnected(cx),
        }
    }

    fn enqueue_permission(&mut self, permission: PendingPermission, cx: &mut Context<Self>) {
        if self.session_id.as_ref() != Some(permission.session()) {
            permission.select(None);
            return;
        }
        self.permission_queue.request(permission);
        self.sync_permission(cx);
    }

    fn on_disconnected(&mut self, cx: &mut Context<Self>) {
        self.permission_queue.cancel();
        self.set_permission(None);
        self.set_capabilities(None);
        let transition = if self.status == AgentStatus::Loading {
            self.abandon_load_state(AgentError::new("the connection dropped"))
        } else if matches!(self.status, AgentStatus::Idle | AgentStatus::Disconnected) {
            self.disconnect_state(None)
        } else {
            self.disconnect_state(Some(AgentError::new("the connection dropped")))
        };
        self.runner = None;
        self.runner_generation = self.runner_generation.wrapping_add(1);
        self.apply_transition(transition, cx);
    }

    fn stop_runner(&mut self) {
        if let Some(connection) = self.connection.clone()
            && self.status != AgentStatus::Closed
            && self.status != AgentStatus::Loading
            && connection.supports_close()
            && let Some(session) = self.session_id.clone()
        {
            connection
                .to()
                .send_request(crate::chat::schema::CloseSessionRequest::new(session))
                .detach();
        }
        self.permission_queue.cancel();
        self.permission = None;
        self.runner = None;
        self._events = None;
        self.runner_generation = self.runner_generation.wrapping_add(1);
    }
}

/// One configuration option as the composer shows it: a name, the value in
/// effect, and the choices the agent offers. This is presentation, so it lives
/// with the composer rather than with the agent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ConfigOption {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) current: String,
    pub(crate) choices: Vec<(String, String)>,
}

fn options(config_options: &[SessionConfigOption]) -> Vec<ConfigOption> {
    config_options
        .iter()
        .map(|option| {
            let (current, choices) = match &option.kind {
                SessionConfigKind::Select(select) => {
                    let values = match &select.options {
                        SessionConfigSelectOptions::Ungrouped(options) => options.clone(),
                        SessionConfigSelectOptions::Grouped(groups) => groups
                            .iter()
                            .flat_map(|group| group.options.iter().cloned())
                            .collect(),
                        _ => Vec::new(),
                    };
                    (
                        select.current_value.to_string(),
                        values
                            .into_iter()
                            .map(|value| (value.value.to_string(), value.name))
                            .collect(),
                    )
                }
                SessionConfigKind::Boolean(boolean) => (
                    boolean.current_value.to_string(),
                    vec![
                        ("true".to_owned(), "On".to_owned()),
                        ("false".to_owned(), "Off".to_owned()),
                    ],
                ),
                _ => (String::new(), Vec::new()),
            };
            ConfigOption {
                id: option.id.to_string(),
                name: option.name.clone(),
                current,
                choices,
            }
        })
        .collect()
}

/// The value an option is currently set to, by option id.
fn current(config_options: &[SessionConfigOption], id: &str) -> Option<String> {
    config_options
        .iter()
        .find(|option| option.id.to_string() == id)
        .and_then(|option| match &option.kind {
            SessionConfigKind::Select(select) => Some(select.current_value.to_string()),
            SessionConfigKind::Boolean(boolean) => Some(boolean.current_value.to_string()),
            _ => None,
        })
}
