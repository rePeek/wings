//! Chat business logic and view: the session the window is showing and the
//! composer draft around it.
//!
//! A blank conversation owns no agent session until its first prompt is sent.

mod message;
mod permission;
pub(crate) mod session;
#[cfg(test)]
pub(crate) mod tests;
pub(crate) mod transcript;
mod view;

pub use crate::permission::PermissionId;
#[cfg(test)]
use crate::permission::PermissionView;
pub use session::{AgentError, ChatStatus};
#[cfg(test)]
pub use transcript::MessageId;
pub use transcript::{Message, MessageContent, Role, TranscriptChange};

use self::message::MessageView;
use self::permission::ActivePermission;
use crate::acp::{Acp, Connection};
use crate::chat::session::{
    ActiveTurn, DispatchItem, SessionCommand, SessionKind, SessionSetup, SessionTask,
};
use crate::chat::transcript::Transcript;
use crate::permission::{PendingPermission, PermissionQueue};
use agent_client_protocol::Agent as AgentRole;
use agent_client_protocol::v1::schema as acp;
use agent_client_protocol::v1::schema::{
    McpServer, PermissionOptionId, SessionConfigOption, SessionId,
};
use gpui_kit::component::{
    dock::{BasePanel, Panel, PanelControl, PanelEvent},
    input::{InputEvent, TextareaState},
    message_scroller::MessageScrollerState,
};
use gpui_kit::*;
use std::path::PathBuf;
use std::rc::Rc;
#[cfg(test)]
use std::sync::Arc;

struct RunningSession {
    connection: Connection,
    commands: async_channel::Sender<SessionCommand>,
    _task: Task<()>,
}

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
    active_permission: Option<ActivePermission>,

    running: Option<RunningSession>,
    runner_generation: u64,
    session_epoch: u64,
    history_incomplete: bool,

    input: Entity<TextareaState>,
    views: Rc<Vec<Entity<MessageView>>>,
    scroll: Entity<MessageScrollerState>,
    window: AnyWindowHandle,
    pending_draft: Option<String>,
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
            active_permission: None,
            running: None,
            runner_generation: 0,
            session_epoch: 0,
            history_incomplete: false,
            input,
            views: Rc::new(Vec::new()),
            scroll,
            window: window.window_handle(),
            pending_draft: None,
            _input: input_subscription,
        }
    }

    /// Accepts the draft and sends it. A blank conversation creates its agent
    /// asynchronously; an agent that will not take the prompt says so, and the
    /// text comes back.
    pub(crate) fn send(&mut self, text: String, cx: &mut Context<Self>) -> bool {
        if !matches!(self.status, ChatStatus::Idle | ChatStatus::Disconnected)
            || text.trim().is_empty()
            || self.configuring()
        {
            return false;
        }
        self.error = None;
        let content = vec![acp::ContentBlock::Text(acp::TextContent::new(text))];
        self.start_turn(content);

        if self.session_id.is_none() {
            self.status = ChatStatus::Loading;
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
        match setup {
            Ok(setup) => self.adopt_setup(setup, cx),
            Err(error) => {
                if self.session_id.is_some() {
                    self.on_disconnected(Some(error), cx);
                } else {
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
        self.stop_runner(Some(&session_id), cx);
        self.session_epoch = self.session_epoch.wrapping_add(1);
        self.session_id = Some(session_id);
        self.status = ChatStatus::Loading;
        self.transcript = transcript;
        self.error = None;
        for item in replay {
            self.apply_replay_item(item, cx);
        }
        if let Some(options) = config_options {
            self.config_options = options;
        } else if kind == SessionKind::New {
            self.config_options.clear();
        }
        self.install_runner(connection, session, cx);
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
        self.stop_runner(None, cx);
        self.session_epoch = self.session_epoch.wrapping_add(1);
        self.session_id = None;
        self.status = ChatStatus::Idle;
        self.config_options.clear();
        self.transcript = Transcript::new();
        self.active_turn = None;
        self.error = None;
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

    #[cfg(test)]
    pub(crate) fn config_value(&self, id: &str) -> Option<String> {
        self.config_options
            .iter()
            .find(|option| option.id.to_string() == id)
            .and_then(|option| match &option.kind {
                acp::SessionConfigKind::Select(select) => Some(select.current_value.to_string()),
                acp::SessionConfigKind::Boolean(boolean) => Some(boolean.current_value.to_string()),
                _ => None,
            })
    }

    #[cfg(test)]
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
            self.sync_permission_later(cx);
            cx.notify();
        }
        resolved
    }

    pub(crate) fn state(&self) -> ChatStatus {
        self.status
    }

    #[cfg(test)]
    pub(crate) fn id(&self) -> Option<SessionId> {
        self.session_id.clone()
    }

    pub(crate) fn error(&self) -> Option<AgentError> {
        self.error.clone().or_else(|| {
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
        if let Some(running) = &self.running
            && running.commands.try_send(command).is_ok()
        {
            return;
        }
        self.on_disconnected(Some(AgentError::new("the agent is not connected")), cx);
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
        self.runner_generation = self.runner_generation.wrapping_add(1);
        let generation = self.runner_generation;
        let (commands_tx, commands_rx) = async_channel::unbounded();
        let chat = cx.weak_entity();
        let task_connection = connection.clone();
        let task = cx.spawn(async move |_, cx| {
            SessionTask::new(session)
                .run(task_connection, commands_rx, chat, generation, cx)
                .await;
        });
        self.running = Some(RunningSession {
            connection,
            commands: commands_tx,
            _task: task,
        });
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
            self.sync_permission_later(cx);
            cx.notify();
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

    fn stop_runner(&mut self, keep_session: Option<&SessionId>, cx: &mut Context<Self>) {
        let same_session = matches!(
            (&self.session_id, keep_session),
            (Some(old), Some(keep)) if old == keep
        );
        if !same_session
            && let Some(connection) = self.running.as_ref().map(|running| &running.connection)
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
        self.cancel_permissions(cx);
        self.clear_runner();
    }

    fn clear_runner(&mut self) {
        self.running = None;
        self.runner_generation = self.runner_generation.wrapping_add(1);
    }
}

impl Focusable for Chat {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.input.read(cx).focus_handle(cx)
    }
}

impl EventEmitter<PanelEvent> for Chat {}

impl BasePanel for Chat {
    fn panel_name(&self) -> &'static str {
        "Chat"
    }

    fn closable(&self, _: &App) -> bool {
        false
    }

    fn zoomable(&self, _: &App) -> bool {
        false
    }
}

impl Panel for Chat {
    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        "New Chat"
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        None
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }

    fn title_bar(&self, _: &App) -> bool {
        false
    }
}
