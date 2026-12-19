//! Chat business logic and view: the session the window is showing, the model a
//! new conversation starts on, and the composer draft around it.
//!
//! A blank conversation owns no agent session until its first prompt is sent.

pub(crate) mod messages;
pub(crate) mod session;
#[cfg(test)]
pub(crate) mod tests;
mod view;

pub use crate::model::ModelConfig;
pub use crate::permission::{PermissionId, PermissionView};
#[cfg(test)]
pub use messages::MessageId;
pub use messages::{Message, MessageContent, Role, TranscriptChange};
pub use session::{AgentError, ChatStatus};

use crate::acp::{Acp, Connection};
use crate::chat::messages::Transcript;
use crate::chat::session::{
    ActiveTurn, DispatchItem, PendingConfigChoice, SessionCommand, SessionKind, SessionSetup,
    SessionTask, Transition, run_session,
};
use crate::model::ConfigStep;
use crate::permission::{PendingPermission, PermissionQueue};
use crate::screen::message::MessageView;
use agent_client_protocol::Agent as AgentRole;
use agent_client_protocol::v1::schema as acp;
use agent_client_protocol::v1::schema::{
    McpServer, PermissionOptionId, SessionConfigId, SessionConfigKind, SessionConfigOption,
    SessionConfigOptionValue, SessionId,
};
use gpui_kit::component::{
    input::{InputEvent, TextareaState},
    message_scroller::MessageScrollerState,
};
use gpui_kit::*;
use std::path::PathBuf;
use std::rc::Rc;
#[cfg(test)]
use std::sync::Arc;

pub(crate) struct Chat {
    acp: Acp,
    /// The model the next conversation starts on when the agent reports no
    /// options of its own: what `model.json` said.
    model: ModelConfig,

    session_id: Option<SessionId>,
    working_dir: PathBuf,
    mcp_servers: Vec<McpServer>,
    requested: ModelConfig,
    model_refused: Option<AgentError>,
    config_options: Vec<SessionConfigOption>,
    status: ChatStatus,
    transcript: Transcript,
    active_turn: Option<ActiveTurn>,
    pending_config: Vec<ConfigStep>,
    pending_config_choice: Option<PendingConfigChoice>,
    error: Option<AgentError>,
    permission_queue: PermissionQueue,
    switching: bool,

    /// Why the last picked session or created session could not be shown.
    load_error: Option<AgentError>,
    connection: Option<Connection>,
    commands: Option<async_channel::Sender<SessionCommand>>,
    session_task: Option<Task<()>>,
    runner_generation: u64,
    session_epoch: u64,
    history_incomplete: bool,

    input: Entity<TextareaState>,
    views: Rc<Vec<Entity<MessageView>>>,
    scroll: Entity<MessageScrollerState>,
    window: AnyWindowHandle,
    _input: Subscription,
}

impl Chat {
    pub(crate) fn new(
        acp: Acp,
        model: ModelConfig,
        working_dir: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder("Ask anything…")
                .submit_on_enter(true)
                .auto_grow(1, 8)
        });
        input.read(cx).focus_handle(cx).focus(window, cx);
        let input_subscription = cx.subscribe_in(&input, window, |this, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { shift: false, .. }) {
                this.submit_input(window, cx);
            }
        });
        let scroll = cx.new(|cx| MessageScrollerState::new(0, cx));
        Self {
            acp,
            model: model.clone(),
            session_id: None,
            working_dir,
            mcp_servers: Vec::new(),
            requested: model,
            model_refused: None,
            config_options: Vec::new(),
            status: ChatStatus::Idle,
            transcript: Transcript::new(),
            active_turn: None,
            pending_config: Vec::new(),
            pending_config_choice: None,
            error: None,
            permission_queue: PermissionQueue::new(),
            switching: false,
            load_error: None,
            connection: None,
            commands: None,
            session_task: None,
            runner_generation: 0,
            session_epoch: 0,
            history_incomplete: false,
            input,
            views: Rc::new(Vec::new()),
            scroll,
            window: window.window_handle(),
            _input: input_subscription,
        }
    }

    /// Accepts the draft and sends it. A blank conversation creates its agent
    /// asynchronously; an agent that will not take the prompt says so, and the
    /// text comes back.
    pub(crate) fn send(&mut self, text: String, cx: &mut Context<Self>) -> bool {
        if !matches!(self.state(), ChatStatus::Idle | ChatStatus::Disconnected)
            || text.trim().is_empty()
            || self.configuring()
        {
            return false;
        }
        self.load_error = None;
        let content = vec![acp::ContentBlock::Text(acp::TextContent::new(text.clone()))];

        if self.session_id.is_none() {
            self.switching = true;
            let epoch = self.session_epoch;
            cx.notify();
            let acp = self.acp.clone();
            let working_dir = self.working_dir.clone();
            let mcp_servers = self.mcp_servers.clone();
            let chat = cx.weak_entity();
            cx.spawn(async move |_, cx| {
                let started = Chat::create_setup(&acp, working_dir, mcp_servers).await;
                if let Some(chat) = chat.upgrade() {
                    chat.update(cx, |chat, cx| {
                        chat.on_started(started, content, text, epoch, cx);
                    });
                }
            })
            .detach();
            return true;
        }

        match self.submit_state(content) {
            Ok(transition) => self.apply_transition(transition, cx),
            Err(_) => {
                self.restore_draft_text(text, cx);
                cx.notify();
            }
        }
        true
    }

    fn on_started(
        &mut self,
        started: Result<SessionSetup, AgentError>,
        content: Vec<agent_client_protocol::v1::schema::ContentBlock>,
        text: String,
        epoch: u64,
        cx: &mut Context<Self>,
    ) {
        if epoch != self.session_epoch {
            if let Ok(start) = started {
                self.close_abandoned_setup(start);
            }
            return;
        }
        self.switching = false;
        match started {
            Err(error) => {
                self.load_error = Some(error);
                self.restore_draft_text(text, cx);
                cx.notify();
            }
            Ok(start) => {
                let SessionSetup {
                    session,
                    connection,
                    config_options,
                    ..
                } = start;
                self.stop_runner(Some(session.session_id()));
                self.session_epoch = self.session_epoch.wrapping_add(1);
                let model = self.next_model();
                self.init_state(
                    session.session_id().clone(),
                    model,
                    self.working_dir.clone(),
                    self.mcp_servers.clone(),
                );
                let activation = self.activate_state(config_options, Vec::new());
                self.install_runner(connection, session, cx);
                self.apply_transition(activation, cx);
                match self.submit_state(content) {
                    Ok(transition) => self.apply_transition(transition, cx),
                    Err(error) => {
                        self.error = Some(error);
                        self.restore_draft_text(text, cx);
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
        if matches!(self.state(), ChatStatus::Executing | ChatStatus::Cancelling) {
            return;
        }
        self.model = self.next_model();
        self.stop_runner(None);
        self.session_epoch = self.session_epoch.wrapping_add(1);
        self.session_id = None;
        self.status = ChatStatus::Idle;
        self.requested = self.model.clone();
        self.model_refused = None;
        self.config_options.clear();
        self.transcript = Transcript::new();
        self.active_turn = None;
        self.pending_config.clear();
        self.pending_config_choice = None;
        self.error = None;
        self.permission_queue.cancel();
        self.switching = false;
        self.load_error = None;
        self.connection = None;
        self.commands = None;
        self.session_task = None;
        self.history_incomplete = false;
        self.reload_messages(cx);
        cx.notify();
    }

    /// Shows a stored session. It keeps the model and directory Goose saved with
    /// it, and replaces what is shown only once its history is there.
    #[cfg(test)]
    pub(crate) fn load_conversation(&mut self, session: String, cx: &mut Context<Self>) {
        if !self.state().is_ready() {
            return;
        }
        self.switching = true;
        self.session_epoch = self.session_epoch.wrapping_add(1);
        let acp = self.acp.clone();
        let session = SessionId::new(session);
        let working_dir = self.working_dir.clone();
        let epoch = self.session_epoch;
        let chat = cx.weak_entity();
        cx.spawn(async move |_, cx| {
            let opened = Chat::open_setup(&acp, session, working_dir).await;
            if let Some(chat) = chat.upgrade() {
                chat.update(cx, |chat, cx| {
                    chat.on_opened(opened, epoch, cx);
                });
            }
        })
        .detach();
        cx.notify();
    }

    #[cfg(test)]
    fn on_opened(
        &mut self,
        opened: Result<SessionSetup, AgentError>,
        epoch: u64,
        cx: &mut Context<Self>,
    ) {
        if epoch != self.session_epoch {
            return;
        }
        self.switching = false;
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

    #[cfg(test)]
    fn adopt_opened(&mut self, reload: SessionSetup, cx: &mut Context<Self>) {
        let SessionSetup {
            session,
            connection,
            config_options,
            replay,
            ..
        } = reload;
        let session_id = session.session_id().clone();
        self.stop_runner(Some(&session_id));
        self.session_epoch = self.session_epoch.wrapping_add(1);
        let working_dir = self.working_dir.clone();
        self.init_state(
            session_id,
            ModelConfig::default(),
            working_dir,
            self.mcp_servers.clone(),
        );
        self.switching = false;
        self.load_error = None;
        self.begin_restore_state(config_options, Transcript::new());
        for item in replay {
            self.apply_replay_item(item, cx);
        }
        self.install_runner(connection, session, cx);
        let transition = self.finish_restore_state();
        self.apply_transition(transition, cx);
        cx.notify();
    }

    pub(crate) fn apply_replay_item(&mut self, item: DispatchItem, cx: &mut Context<Self>) {
        match item {
            DispatchItem::Update(update) => {
                let transition = self.apply_update_state(update);
                self.apply_transition(transition, cx);
            }
            DispatchItem::Permission(permission) => self.enqueue_permission(permission, cx),
        }
    }

    pub(crate) fn set_config_choice(
        &mut self,
        config_id: String,
        value: String,
        cx: &mut Context<Self>,
    ) {
        if self.state() != ChatStatus::Idle || self.session_id.is_none() {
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
    #[cfg(test)]
    pub(crate) fn messages(&self) -> Arc<Vec<Arc<Message>>> {
        self.transcript.shared()
    }

    pub(crate) fn permission(&self) -> Option<PermissionView> {
        self.permission_queue.view()
    }

    pub(crate) fn resolve_permission(
        &mut self,
        id: PermissionId,
        selection: Option<PermissionOptionId>,
        cx: &mut Context<Self>,
    ) -> bool {
        let resolved = self.permission_queue.resolve(id, selection);
        if resolved {
            cx.notify();
        }
        resolved
    }

    pub(crate) fn state(&self) -> ChatStatus {
        self.status()
    }

    #[cfg(test)]
    pub(crate) fn id(&self) -> Option<SessionId> {
        self.session_id.clone()
    }

    pub(crate) fn error(&self) -> Option<AgentError> {
        self.load_error
            .clone()
            .or_else(|| self.error.clone())
            .or_else(|| {
                self.history_incomplete.then(|| {
                    AgentError::new(
                        "the connection dropped while the agent was answering; the saved history may be incomplete",
                    )
                })
            })
    }

    /// True while a config change is on its way to the agent.
    pub(crate) fn configuring(&self) -> bool {
        self.status == ChatStatus::Configuring
    }

    /// What a conversation created now would run on: the agent's confirmed
    /// choices when it reports them, otherwise the model Wings started with.
    fn next_model(&self) -> ModelConfig {
        let choice = |id: &str| {
            crate::model::reported_option(&self.config_options, id)
                .filter(|current| !current.is_empty())
        };
        ModelConfig {
            provider_id: choice("provider").unwrap_or_else(|| self.model.provider_id.clone()),
            model_id: choice("model").unwrap_or_else(|| self.model.model_id.clone()),
            thinking_effort: choice("thinking_effort")
                .or_else(|| self.model.thinking_effort.clone()),
        }
    }

    pub(crate) fn apply_transition(&mut self, mut transition: Transition, cx: &mut Context<Self>) {
        for change in transition.transcript.drain(..) {
            self.apply_transcript_change(change, cx);
        }
        if let Some(text) = transition.restore_draft.take() {
            self.restore_draft_text(text, cx);
        }
        if let Some(session) = transition.reload_session.take() {
            self.spawn_reload(session, cx);
        }
        if let Some(command) = transition.command.take() {
            self.dispatch_command(command, cx);
        }
        cx.notify();
    }

    fn dispatch_command(&mut self, command: SessionCommand, cx: &mut Context<Self>) {
        let is_config = matches!(&command, SessionCommand::SetConfigOption { .. });
        let cancel_turn = match &command {
            SessionCommand::Cancel { turn } => Some(*turn),
            _ => None,
        };
        if let Some(commands) = &self.commands
            && commands.try_send(command).is_ok()
        {
            return;
        }
        let error = AgentError::new("the agent is not connected");
        let transition = if is_config {
            self.on_config_failure_state(error.message().to_owned())
        } else if let Some(turn) = cancel_turn {
            self.cancel_failure_state(error, turn)
        } else {
            self.disconnect_state(Some(error))
        };
        self.apply_transition(transition, cx);
    }

    fn spawn_reload(&mut self, session: SessionId, cx: &mut Context<Self>) {
        let acp = self.acp.clone();
        let working_dir = self.working_dir.clone();
        let mcp_servers = self.mcp_servers.clone();
        let history_incomplete = self.history_incomplete;
        let epoch = self.session_epoch;
        let chat = cx.weak_entity();
        cx.spawn(async move |_, cx| {
            let reloaded =
                Chat::reload_setup(&acp, session, working_dir, mcp_servers, history_incomplete)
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
        reloaded: Result<SessionSetup, AgentError>,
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

    fn adopt_reloaded(&mut self, reloaded: SessionSetup, cx: &mut Context<Self>) {
        let SessionSetup {
            session,
            connection,
            config_options,
            kind,
            replay,
        } = reloaded;
        let session_id = session.session_id().clone();
        let resumed = kind == SessionKind::Resumed;
        if !resumed {
            self.history_incomplete = false;
        }
        let transcript = if resumed {
            self.transcript.clone()
        } else {
            Transcript::new()
        };
        self.stop_runner(Some(&session_id));
        self.begin_restore_state(config_options, transcript);
        for item in replay {
            self.apply_replay_item(item, cx);
        }
        self.install_runner(connection, session, cx);
        let transition = self.finish_restore_state();
        self.apply_transition(transition, cx);
        cx.notify();
    }

    fn install_runner(
        &mut self,
        connection: Connection,
        session: agent_client_protocol::v1::ActiveSession<'static, AgentRole>,
        cx: &mut Context<Self>,
    ) {
        self.connection = Some(connection.clone());
        self.runner_generation = self.runner_generation.wrapping_add(1);
        let generation = self.runner_generation;
        let (commands_tx, commands_rx) = async_channel::unbounded();
        self.commands = Some(commands_tx);
        let chat = cx.weak_entity();
        self.session_task = Some(cx.spawn(async move |_, cx| {
            run_session(
                connection,
                SessionTask::new(session),
                commands_rx,
                chat,
                generation,
                cx,
            )
            .await;
        }));
    }

    fn enqueue_permission(&mut self, permission: PendingPermission, cx: &mut Context<Self>) {
        if self.session_id.as_ref() != Some(permission.session())
            || self.status == ChatStatus::Cancelling
        {
            permission.select(None);
            return;
        }
        let before = self.permission_queue.view().map(|view| view.id);
        self.permission_queue.request(permission);
        if self.permission_queue.view().map(|view| view.id) != before {
            cx.notify();
        }
    }

    pub(crate) fn on_disconnected(&mut self, cx: &mut Context<Self>) {
        self.permission_queue.cancel();
        self.connection = None;
        self.commands = None;
        self.session_task = None;
        self.runner_generation = self.runner_generation.wrapping_add(1);
        if matches!(self.status, ChatStatus::Executing | ChatStatus::Cancelling) {
            self.history_incomplete = true;
        }
        let transition = if self.status == ChatStatus::Loading {
            self.abandon_load_state(AgentError::new("the connection dropped"))
        } else if matches!(self.status, ChatStatus::Idle | ChatStatus::Disconnected) {
            self.disconnect_state(None)
        } else {
            self.disconnect_state(Some(AgentError::new("the connection dropped")))
        };
        self.apply_transition(transition, cx);
    }

    fn close_abandoned_setup(&self, setup: SessionSetup) {
        if setup.kind != SessionKind::New {
            return;
        }
        let session = setup.session.session_id().clone();
        if self.session_id.as_ref() == Some(&session) || !setup.connection.supports_close() {
            return;
        }
        let connection = setup.connection.clone();
        drop(setup);
        connection
            .to()
            .send_request(agent_client_protocol::v1::schema::CloseSessionRequest::new(
                session,
            ))
            .detach();
    }

    fn stop_runner(&mut self, keep_session: Option<&SessionId>) {
        let same_session = matches!(
            (&self.session_id, keep_session),
            (Some(old), Some(keep)) if old == keep
        );
        if !same_session
            && let Some(connection) = self.connection.clone()
            && connection.supports_close()
            && let Some(session) = self.session_id.clone()
        {
            connection
                .to()
                .send_request(agent_client_protocol::v1::schema::CloseSessionRequest::new(
                    session,
                ))
                .detach();
        }
        self.permission_queue.cancel();
        self.commands = None;
        self.session_task = None;
        self.runner_generation = self.runner_generation.wrapping_add(1);
    }
}
