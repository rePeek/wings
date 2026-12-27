mod component;
pub(crate) mod conversation;
mod permission;
pub(crate) mod session;
mod view;

pub use crate::permission::PermissionId;
pub use session::{AgentError, ChatStatus};

use self::component::{Composer, ComposerEvent, ComposerProps, ConversationView};
use self::conversation::{Conversation, storage};
use self::permission::ActivePermission;
use crate::acp::{Acp, Connection};
use crate::chat::session::{
    ActiveTurn, DispatchItem, SessionCommand, SessionKind, SessionSetup, SessionTask,
};
use crate::permission::{PendingPermission, PermissionQueue};
use crate::workspace::Workspace;
use agent_client_protocol::Agent as AgentRole;
use agent_client_protocol::v1::schema as acp;
use agent_client_protocol::v1::schema::{
    McpServer, PermissionOptionId, SessionConfigOption, SessionId,
};
use gpui_kit::*;

struct RunningSession {
    connection: Connection,
    commands: async_channel::Sender<SessionCommand>,
    _task: Task<()>,
}

pub(crate) struct Chat {
    acp: Acp,

    workspace: Option<Workspace>,
    mcp_servers: Vec<McpServer>,
    config_options: Vec<SessionConfigOption>,
    status: ChatStatus,
    conversation: Conversation,
    conversation_ready: bool,
    conversation_error: Option<AgentError>,
    active_turn: Option<ActiveTurn>,
    error: Option<AgentError>,
    permission_queue: PermissionQueue,
    active_permission: Option<ActivePermission>,

    running: Option<RunningSession>,
    task_generation: u64,
    setup_generation: u64,
    turn_incomplete: bool,

    viewer: Entity<ConversationView>,
    composer: Entity<Composer>,
    _composer: Subscription,
    window: AnyWindowHandle,
}

impl Chat {
    pub(crate) fn new(acp: Acp, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let viewer = cx.new(ConversationView::new);
        let composer = cx.new(|cx| Composer::new(window, cx));
        let composer_subscription = cx.subscribe_in(
            &composer,
            window,
            |this, _, event, window, cx| match event {
                ComposerEvent::Submit(text) => this.submit_prompt(text.clone(), window, cx),
                ComposerEvent::Stop => this.cancel_turn(cx),
                ComposerEvent::ConfigSelected { id, value } => {
                    this.set_config_choice(id.clone(), value.clone(), cx)
                }
            },
        );
        Self {
            acp,
            workspace: None,
            mcp_servers: Vec::new(),
            config_options: Vec::new(),
            status: ChatStatus::Idle,
            conversation: Conversation::new(),
            conversation_ready: true,
            conversation_error: None,
            active_turn: None,
            error: None,
            permission_queue: PermissionQueue::new(),
            active_permission: None,
            running: None,
            task_generation: 0,
            setup_generation: 0,
            turn_incomplete: false,
            viewer,
            composer,
            _composer: composer_subscription,
            window: window.window_handle(),
        }
    }

    pub(crate) fn workspace(&self) -> Option<&Workspace> {
        self.workspace.as_ref()
    }

    fn session_id(&self) -> Option<&SessionId> {
        self.workspace.as_ref()?.session_id()
    }

    pub(crate) fn can_switch_workspace(&self) -> bool {
        !self.status.is_turn_active()
            && !matches!(self.status, ChatStatus::Loading | ChatStatus::Configuring)
    }

    pub(crate) fn has_draft(&self, cx: &App) -> bool {
        !self.composer.read(cx).draft_text(cx).trim().is_empty()
    }

    pub(crate) fn discard_draft(&mut self, cx: &mut Context<Self>) {
        self.composer
            .update(cx, |composer, cx| composer.clear_draft(cx));
    }

    fn status_text(&self) -> Option<&'static str> {
        if self.workspace.is_none() {
            return Some("Select or create a workspace to start.");
        }
        match self.status {
            ChatStatus::Loading if self.session_id().is_none() => Some("Starting session…"),
            ChatStatus::Loading => Some("Restoring session…"),
            ChatStatus::Executing => Some("Generating…"),
            ChatStatus::Cancelling => Some("Stopping…"),
            ChatStatus::Disconnected => Some("Disconnected · send a message to reconnect"),
            ChatStatus::Configuring | ChatStatus::Idle => None,
        }
    }

    fn notify(&mut self, cx: &mut Context<Self>) {
        self.sync_views(cx);
        cx.notify();
    }

    fn sync_views(&mut self, cx: &mut Context<Self>) {
        let empty_text = self.status_text().map(SharedString::from);
        let error = self
            .error()
            .map(|error| SharedString::from(error.message().to_owned()));
        let status_text = if self.status.is_turn_active() && error.is_none() {
            self.status_text().map(SharedString::from)
        } else {
            None
        };
        let props = ComposerProps {
            config_options: self.config_options.clone(),
            config_enabled: self.status == ChatStatus::Idle,
            turn_active: self.status.is_turn_active(),
            can_send: self.status.is_ready_to_send()
                && self.workspace.is_some()
                && self.conversation_ready,
            cancelling: self.status == ChatStatus::Cancelling,
            status_text,
            error,
        };
        self.viewer
            .update(cx, |viewer, cx| viewer.set_empty_text(empty_text, cx));
        self.composer
            .update(cx, |composer, cx| composer.set_props(props, cx));
    }

    pub(crate) fn restore_draft_text(&mut self, text: String, cx: &mut Context<Self>) {
        self.composer
            .update(cx, |composer, cx| composer.restore_draft_text(text, cx));
        self.notify(cx);
    }

    pub(super) fn sync_pending_view(&mut self, cx: &mut Context<Self>) {
        let pending = self.conversation.pending().cloned();
        let streaming = self.turn_is_streaming();
        self.viewer.update(cx, |viewer, cx| match pending {
            Some(block) => viewer.update_pending(&block, streaming, cx),
            None => viewer.finish_pending(cx),
        });
    }

    pub(super) fn reset_conversation_view(&mut self, cx: &mut Context<Self>) {
        let blocks = self.conversation.blocks().to_vec();
        self.viewer
            .update(cx, |viewer, cx| viewer.reset(&blocks, cx));
    }

    pub(super) fn save_pending(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        let Some(pending) = self.conversation.pending().cloned() else {
            return Ok(());
        };
        let path = self
            .workspace
            .as_ref()
            .map(Workspace::conversation_path)
            .ok_or_else(|| "No workspace is selected.".to_owned())?;
        storage::append(&path, &pending).map_err(|error| error.to_string())?;
        self.conversation.commit();
        self.conversation_error = None;
        self.viewer
            .update(cx, |viewer, cx| viewer.push(&pending, cx));
        Ok(())
    }

    fn load_conversation(&mut self, path: &std::path::Path) {
        match storage::load(path) {
            Ok(loaded) => {
                self.conversation = Conversation::from_blocks(loaded.blocks);
                self.conversation_ready = true;
                self.conversation_error = loaded.warning.map(AgentError::new);
            }
            Err(error) => {
                self.conversation = Conversation::new();
                self.conversation_ready = false;
                self.conversation_error = Some(AgentError::new(format!(
                    "Could not load conversation: {error}"
                )));
            }
        }
    }

    fn submit_prompt(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        if !self.status.is_ready_to_send()
            || self.workspace.is_none()
            || !self.conversation_ready
            || text.trim().is_empty()
        {
            return;
        }
        if self.conversation.pending().is_some() {
            if let Err(error) = self.save_pending(cx) {
                self.conversation_error = Some(AgentError::new(format!(
                    "Could not save conversation: {error}"
                )));
                self.notify(cx);
                return;
            }
        }
        self.composer
            .update(cx, |composer, cx| composer.clear_input(window, cx));
        if !self.send_prompt(text.clone(), cx) {
            self.composer.update(cx, |composer, cx| {
                composer.restore_draft_in(text, window, cx)
            });
        }
    }

    fn send_prompt(&mut self, text: String, cx: &mut Context<Self>) -> bool {
        if !self.status.is_ready_to_send()
            || self.workspace.is_none()
            || !self.conversation_ready
            || text.trim().is_empty()
        {
            return false;
        }
        self.error = None;
        self.turn_incomplete = false;
        self.conversation.begin(text.clone());
        let content = vec![acp::ContentBlock::Text(acp::TextContent::new(text))];
        self.start_turn(content);
        self.sync_pending_view(cx);

        if self.session_id().is_none() || self.status == ChatStatus::Disconnected {
            self.start_session_setup(cx);
        } else {
            self.dispatch_pending_prompt(cx);
        }
        self.notify(cx);
        true
    }

    fn on_session_setup(
        &mut self,
        setup: Result<SessionSetup, AgentError>,
        generation: u64,
        cx: &mut Context<Self>,
    ) {
        if generation != self.setup_generation {
            if let Ok(start) = setup {
                self.close_abandoned_setup(start);
            }
            return;
        }
        match setup {
            Ok(setup) => self.activate_session(setup, cx),
            Err(error) => {
                if self.session_id().is_some() {
                    self.on_disconnected(Some(error), cx);
                } else {
                    self.status = ChatStatus::Idle;
                    self.restore_unsent_prompt(error, cx);
                }
            }
        }
    }

    fn activate_session(&mut self, setup: SessionSetup, cx: &mut Context<Self>) {
        let SessionSetup {
            session,
            connection,
            config_options,
            kind,
        } = setup;
        let session_id = session.session_id().clone();
        if kind == SessionKind::New {
            let save_error = match self.workspace.as_mut() {
                Some(workspace) => workspace
                    .set_session_id(session_id.clone())
                    .err()
                    .map(|error| error.to_string()),
                None => Some("No workspace is selected.".to_owned()),
            };
            if let Some(message) = save_error {
                if connection.supports_close() {
                    connection
                        .to()
                        .send_request(agent_client_protocol::v1::schema::CloseSessionRequest::new(
                            session_id,
                        ))
                        .detach();
                }
                drop(session);
                self.status = ChatStatus::Idle;
                self.restore_unsent_prompt(
                    AgentError::new(format!("Could not save workspace session: {message}")),
                    cx,
                );
                self.notify(cx);
                return;
            }
        }
        self.stop_session_task(Some(&session_id), cx);
        self.setup_generation = self.setup_generation.wrapping_add(1);
        self.status = ChatStatus::Loading;
        self.error = None;
        if let Some(options) = config_options {
            self.config_options = options;
        } else if kind == SessionKind::New {
            self.config_options.clear();
        }
        self.start_session_task(connection, session, cx);
        self.status = ChatStatus::Idle;
        self.dispatch_pending_prompt(cx);
        self.notify(cx);
    }

    fn reset_session(&mut self, cx: &mut Context<Self>) {
        self.stop_session_task(None, cx);
        self.setup_generation = self.setup_generation.wrapping_add(1);
        self.status = ChatStatus::Idle;
        self.config_options.clear();
        self.conversation = Conversation::new();
        self.conversation_ready = true;
        self.conversation_error = None;
        self.active_turn = None;
        self.error = None;
        self.turn_incomplete = false;
    }

    pub(crate) fn open_workspace(&mut self, workspace: Workspace, cx: &mut Context<Self>) -> bool {
        if !self.can_switch_workspace() {
            return false;
        }
        if self
            .workspace
            .as_ref()
            .is_some_and(|current| current.path() == workspace.path())
        {
            return true;
        }
        if self.conversation.pending().is_some() {
            if let Err(error) = self.save_pending(cx) {
                self.conversation_error = Some(AgentError::new(format!(
                    "Could not save conversation: {error}"
                )));
                self.notify(cx);
                return false;
            }
        }
        self.discard_draft(cx);
        self.reset_session(cx);
        let path = workspace.conversation_path();
        self.workspace = Some(workspace);
        self.load_conversation(&path);
        self.reset_conversation_view(cx);
        if self.session_id().is_some() {
            self.start_session_setup(cx);
        }
        self.notify(cx);
        true
    }

    fn apply_session_event(&mut self, item: DispatchItem, cx: &mut Context<Self>) {
        match item {
            DispatchItem::Update(update) => self.apply_update(update, cx),
            DispatchItem::Permission(permission) => self.enqueue_permission(permission, cx),
        }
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
            self.notify(cx);
        }
        resolved
    }

    pub(crate) fn error(&self) -> Option<AgentError> {
        let mut messages = Vec::new();
        if let Some(error) = &self.conversation_error {
            messages.push(error.message().to_owned());
        }
        if let Some(error) = &self.error {
            messages.push(error.message().to_owned());
        }
        if self.turn_incomplete {
            messages.push(
                "The connection dropped while the agent was responding. The answer may be incomplete."
                    .to_owned(),
            );
        }
        (!messages.is_empty()).then(|| AgentError::new(messages.join(" ")))
    }

    fn dispatch_command(&mut self, command: SessionCommand, cx: &mut Context<Self>) {
        if let Some(running) = &self.running
            && running.commands.try_send(command).is_ok()
        {
            return;
        }
        self.on_disconnected(Some(AgentError::new("The agent is not connected.")), cx);
    }

    fn start_session_setup(&mut self, cx: &mut Context<Self>) {
        let Some(working_dir) = self
            .workspace
            .as_ref()
            .map(|workspace| workspace.path().to_path_buf())
        else {
            return;
        };
        self.status = ChatStatus::Loading;
        let session_id = self.session_id().cloned();
        let acp = self.acp.clone();
        let mcp_servers = self.mcp_servers.clone();
        let generation = self.setup_generation;
        let chat = cx.weak_entity();
        cx.spawn(async move |_, cx| {
            let setup = match session_id {
                None => Chat::create_session(&acp, working_dir, mcp_servers).await,
                Some(id) => Chat::restore_session(&acp, id, working_dir, mcp_servers).await,
            };
            if let Some(chat) = chat.upgrade() {
                chat.update(cx, |chat, cx| {
                    chat.on_session_setup(setup, generation, cx);
                });
            }
        })
        .detach();
    }

    fn start_session_task(
        &mut self,
        connection: Connection,
        session: agent_client_protocol::v1::ActiveSession<'static, AgentRole>,
        cx: &mut Context<Self>,
    ) {
        self.task_generation = self.task_generation.wrapping_add(1);
        let generation = self.task_generation;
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
        if self.session_id() != Some(permission.session()) || self.status == ChatStatus::Cancelling
        {
            permission.select(None);
            return;
        }
        let before = self.permission_queue.view().map(|view| view.id);
        self.permission_queue.request(permission);
        if self.permission_queue.view().map(|view| view.id) != before {
            self.sync_permission_later(cx);
            self.notify(cx);
        }
    }

    fn close_abandoned_setup(&self, setup: SessionSetup) {
        if setup.kind != SessionKind::New {
            return;
        }
        let session = setup.session.session_id().clone();
        if self.session_id() == Some(&session) || !setup.connection.supports_close() {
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

    fn stop_session_task(&mut self, keep_session: Option<&SessionId>, cx: &mut Context<Self>) {
        let same_session = matches!(
            (self.session_id(), keep_session),
            (Some(old), Some(keep)) if old == keep
        );
        if !same_session
            && let Some(connection) = self.running.as_ref().map(|running| &running.connection)
            && connection.supports_close()
            && let Some(session) = self.session_id().cloned()
        {
            connection
                .to()
                .send_request(agent_client_protocol::v1::schema::CloseSessionRequest::new(
                    session,
                ))
                .detach();
        }
        self.cancel_permissions(cx);
        self.clear_session_task();
    }

    fn clear_session_task(&mut self) {
        self.running = None;
        self.task_generation = self.task_generation.wrapping_add(1);
    }
}

impl Focusable for Chat {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.composer.read(cx).focus_handle(cx)
    }
}
