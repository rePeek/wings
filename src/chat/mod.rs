//! Chat business logic and view: the session the window is showing and the
//! composer draft around it.
//!
//! A blank conversation owns no agent session until its first prompt is sent.

pub(crate) mod messages;
pub(crate) mod session;
#[cfg(test)]
pub(crate) mod tests;
mod view;

pub use crate::permission::{PermissionId, PermissionView};
#[cfg(test)]
pub use messages::MessageId;
pub use messages::{Message, MessageContent, Role, TranscriptChange};
pub use session::{AgentError, ChatStatus};

use crate::acp::{Acp, Connection};
use crate::chat::messages::Transcript;
use crate::chat::session::{
    ActiveTurn, DispatchItem, SessionCommand, SessionKind, SessionSetup, SessionTask,
};
use crate::permission::{PendingPermission, PermissionQueue};
use crate::screen::message::MessageView;
use agent_client_protocol::Agent as AgentRole;
use agent_client_protocol::v1::schema as acp;
use agent_client_protocol::v1::schema::{
    McpServer, PermissionOptionId, SessionConfigOption, SessionId,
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

    session_id: Option<SessionId>,
    working_dir: PathBuf,
    mcp_servers: Vec<McpServer>,
    config_options: Vec<SessionConfigOption>,
    status: ChatStatus,
    transcript: Transcript,
    active_turn: Option<ActiveTurn>,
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
    restoring: bool,

    input: Entity<TextareaState>,
    views: Rc<Vec<Entity<MessageView>>>,
    scroll: Entity<MessageScrollerState>,
    window: AnyWindowHandle,
    _input: Subscription,
}

impl Chat {
    pub(crate) fn new(
        acp: Acp,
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
            session_id: None,
            working_dir,
            mcp_servers: Vec::new(),
            config_options: Vec::new(),
            status: ChatStatus::Idle,
            transcript: Transcript::new(),
            active_turn: None,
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
            restoring: false,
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
    pub(crate) fn send(
        &mut self,
        text: String,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !matches!(self.status(), ChatStatus::Idle | ChatStatus::Disconnected)
            || text.trim().is_empty()
            || self.configuring()
        {
            return false;
        }
        self.load_error = None;
        let content = vec![acp::ContentBlock::Text(acp::TextContent::new(text))];
        self.start_turn(content);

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
                        chat.on_setup(started, epoch, cx);
                    });
                }
            })
            .detach();
            return true;
        }

        if self.status == ChatStatus::Disconnected {
            self.status = ChatStatus::Loading;
            let session = self.session_id.clone().expect("session id");
            self.spawn_reload(session, cx);
        } else {
            self.prepare_prompt(cx);
        }
        cx.notify();
        true
    }

    fn on_setup(
        &mut self,
        setup: Result<SessionSetup, AgentError>,
        epoch: u64,
        cx: &mut Context<Self>,
    ) {
        if epoch != self.session_epoch {
            if let Ok(start) = setup {
                self.close_abandoned_setup(start);
            }
            return;
        }
        self.switching = false;
        match setup {
            Ok(setup) => {
                self.load_error = None;
                self.adopt_setup(setup, cx);
            }
            Err(error) => {
                if self.session_id.is_some() {
                    self.abandon_load(error, cx);
                } else {
                    self.load_error = Some(error.clone());
                    self.status = ChatStatus::Idle;
                    self.reject_unsent(error, cx);
                }
            }
        }
    }

    fn adopt_setup(&mut self, setup: SessionSetup, cx: &mut Context<Self>) {
        let SessionSetup {
            session,
            connection,
            config_options,
            kind,
            replay,
        } = setup;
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
        self.session_epoch = self.session_epoch.wrapping_add(1);
        self.session_id = Some(session_id);
        self.status = ChatStatus::Loading;
        self.transcript = transcript;
        self.config_options = config_options;
        self.error = None;
        self.restoring = true;
        if kind == SessionKind::New {
            self.permission_queue = PermissionQueue::new();
        }
        for item in replay {
            self.apply_replay_item(item, cx);
        }
        self.install_runner(connection, session, cx);
        self.restoring = false;
        self.apply_transcript_change(TranscriptChange::Reset, cx);
        self.status = ChatStatus::Idle;
        self.prepare_prompt(cx);
        cx.notify();
    }

    /// A new blank conversation on the agent's defaults.
    pub(crate) fn new_conversation(&mut self, cx: &mut Context<Self>) {
        if matches!(self.state(), ChatStatus::Executing | ChatStatus::Cancelling) {
            return;
        }
        self.stop_runner(None);
        self.session_epoch = self.session_epoch.wrapping_add(1);
        self.session_id = None;
        self.status = ChatStatus::Idle;
        self.config_options.clear();
        self.transcript = Transcript::new();
        self.active_turn = None;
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

    pub(crate) fn apply_replay_item(&mut self, item: DispatchItem, cx: &mut Context<Self>) {
        match item {
            DispatchItem::Update(update) => self.apply_update(update, cx),
            DispatchItem::Permission(permission) => self.enqueue_permission(permission, cx),
        }
    }

    /// The transcript as the session published it.
    #[cfg(test)]
    pub(crate) fn messages(&self) -> Arc<Vec<Arc<Message>>> {
        self.transcript.shared()
    }

    #[cfg(test)]
    pub(crate) fn config_ids(&self) -> Vec<String> {
        self.config_options
            .iter()
            .map(|option| option.id.to_string())
            .collect()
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

    fn dispatch_command(&mut self, command: SessionCommand, cx: &mut Context<Self>) {
        let mut is_config = false;
        let mut cancel_turn = None;
        match &command {
            SessionCommand::SetConfigOption { .. } => is_config = true,
            SessionCommand::Cancel { turn } => cancel_turn = Some(*turn),
            SessionCommand::Prompt { .. } => {}
        }
        if let Some(commands) = &self.commands
            && commands.try_send(command).is_ok()
        {
            return;
        }
        let error = AgentError::new("the agent is not connected");
        if is_config {
            self.on_config_failure(error.message().to_owned(), cx);
        } else if let Some(turn) = cancel_turn {
            self.cancel_failure(error, turn, cx);
        } else {
            self.disconnect(Some(error), cx);
        }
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
                    chat.on_setup(reloaded, epoch, cx);
                });
            }
        })
        .detach();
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
            SessionTask::new(session)
                .run(connection, commands_rx, chat, generation, cx)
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
        if self.status == ChatStatus::Loading {
            self.abandon_load(AgentError::new("the connection dropped"), cx);
        } else if matches!(self.status, ChatStatus::Idle | ChatStatus::Disconnected) {
            self.disconnect(None, cx);
        } else {
            self.disconnect(Some(AgentError::new("the connection dropped")), cx);
        }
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
