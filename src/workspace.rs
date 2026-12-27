use crate::acp::{Acp, Connection};
use crate::chat::ChatId;
use crate::chat::component::permission::{PermissionDialog, PermissionEvent};
use crate::chat::session::{
    ActiveTurn, AgentError, ChatStatus, DispatchItem, SessionCommand, SessionKind, SessionSetup,
    SessionTask,
};
use crate::permission::{PendingPermission, PermissionId, PermissionQueue, PermissionView};
use agent_client_protocol::Agent as AgentRole;
use agent_client_protocol::Error;
use agent_client_protocol::v1::schema as acp;
use agent_client_protocol::v1::schema::SessionId;
use gpui_kit::component::WindowExt;
use gpui_kit::*;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Component, Path, PathBuf};

const CONFIG_FILE: &str = ".wings.config";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WorkspaceError(String);

impl WorkspaceError {
    fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl fmt::Display for WorkspaceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for WorkspaceError {}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct WorkspaceConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
}

#[derive(Debug, Clone)]
pub(crate) struct WorkspaceRecord {
    path: PathBuf,
    config: WorkspaceConfig,
}

impl WorkspaceRecord {
    pub fn root() -> Result<PathBuf, WorkspaceError> {
        let home = dirs::home_dir()
            .ok_or_else(|| WorkspaceError::new("Could not determine the home directory."))?;
        root_from_home(&home)
    }

    pub fn list() -> Result<Vec<PathBuf>, WorkspaceError> {
        let root = Self::root()?;
        Self::list_in(&root)
    }

    pub fn create(name: &str) -> Result<Self, WorkspaceError> {
        let root = Self::root()?;
        Self::create_in(&root, name)
    }

    pub fn open(path: PathBuf) -> Result<Self, WorkspaceError> {
        if !path.is_dir() {
            return Err(WorkspaceError::new(format!(
                "Workspace directory does not exist: {}",
                path.display()
            )));
        }

        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| WorkspaceError::new("Workspace has an invalid name."))?;
        validate_name(name)?;

        let config_path = path.join(CONFIG_FILE);
        let contents = fs::read_to_string(&config_path).map_err(|error| {
            WorkspaceError::new(format!(
                "Could not read workspace config {}: {error}",
                config_path.display()
            ))
        })?;
        let config = if contents.trim().is_empty() {
            WorkspaceConfig::default()
        } else {
            toml::from_str(&contents).map_err(|error| {
                WorkspaceError::new(format!(
                    "Invalid workspace config {}: {error}",
                    config_path.display()
                ))
            })?
        };

        Ok(Self { path, config })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn session_id(&self) -> Option<&SessionId> {
        self.config.session_id.as_ref()
    }

    pub fn set_session_id(&mut self, id: SessionId) -> Result<(), WorkspaceError> {
        let config = WorkspaceConfig {
            session_id: Some(id),
        };
        write_config(&self.path.join(CONFIG_FILE), &config)?;
        self.config = config;
        Ok(())
    }

    fn list_in(root: &Path) -> Result<Vec<PathBuf>, WorkspaceError> {
        let entries = fs::read_dir(root).map_err(|error| {
            WorkspaceError::new(format!(
                "Could not read workspace directory {}: {error}",
                root.display()
            ))
        })?;
        let mut workspaces = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|error| {
                WorkspaceError::new(format!(
                    "Could not read workspace directory {}: {error}",
                    root.display()
                ))
            })?;
            let file_type = entry.file_type().map_err(|error| {
                WorkspaceError::new(format!(
                    "Could not inspect workspace entry {}: {error}",
                    entry.path().display()
                ))
            })?;
            let path = entry.path();
            if file_type.is_dir() && path.join(CONFIG_FILE).is_file() {
                workspaces.push(path);
            }
        }
        workspaces.sort_by(|left, right| left.file_name().cmp(&right.file_name()));
        Ok(workspaces)
    }

    fn create_in(root: &Path, name: &str) -> Result<Self, WorkspaceError> {
        validate_name(name)?;
        fs::create_dir_all(root).map_err(|error| {
            WorkspaceError::new(format!(
                "Could not create workspace directory {}: {error}",
                root.display()
            ))
        })?;
        let path = root.join(name);
        if path.exists() {
            return Err(WorkspaceError::new(format!(
                "Workspace \"{name}\" already exists."
            )));
        }
        fs::create_dir(&path).map_err(|error| {
            WorkspaceError::new(format!("Could not create workspace \"{name}\": {error}"))
        })?;

        let workspace = Self {
            path,
            config: WorkspaceConfig::default(),
        };
        if let Err(error) = write_config(&workspace.path.join(CONFIG_FILE), &workspace.config) {
            let _ = fs::remove_dir(&workspace.path);
            return Err(error);
        }
        Ok(workspace)
    }
}

fn root_from_home(home: &Path) -> Result<PathBuf, WorkspaceError> {
    let root = home.join(".wings").join("workspace");
    fs::create_dir_all(&root).map_err(|error| {
        WorkspaceError::new(format!(
            "Could not create workspace directory {}: {error}",
            root.display()
        ))
    })?;
    Ok(root)
}

fn validate_name(name: &str) -> Result<(), WorkspaceError> {
    if name.trim().is_empty() {
        return Err(WorkspaceError::new("Workspace name cannot be empty."));
    }
    if name != name.trim() {
        return Err(WorkspaceError::new(
            "Workspace name cannot start or end with whitespace.",
        ));
    }
    let mut components = Path::new(name).components();
    let valid = matches!(components.next(), Some(Component::Normal(_)))
        && components.next().is_none()
        && !name.contains(['/', '\\', '\0']);
    if !valid {
        return Err(WorkspaceError::new(
            "Workspace name must be a single valid directory name.",
        ));
    }
    Ok(())
}

fn write_config(path: &Path, config: &WorkspaceConfig) -> Result<(), WorkspaceError> {
    let contents = toml::to_string(config).map_err(|error| {
        WorkspaceError::new(format!("Could not encode workspace config: {error}"))
    })?;
    let temp_path = path.with_file_name(format!("{CONFIG_FILE}.tmp.{}", std::process::id()));

    let write_result = (|| -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(&temp_path)?;
        file.write_all(contents.as_bytes())?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp_path, path)
    })();

    if let Err(error) = write_result {
        let _ = fs::remove_file(&temp_path);
        return Err(WorkspaceError::new(format!(
            "Could not save workspace config {}: {error}",
            path.display()
        )));
    }
    Ok(())
}

struct RunningSession {
    connection: Connection,
    commands: async_channel::Sender<SessionCommand>,
    _task: Task<()>,
}

struct ActivePermission {
    id: PermissionId,
    _dialog: Entity<PermissionDialog>,
    resolving: bool,
    _subscription: Subscription,
}

#[derive(Clone)]
pub(crate) enum WorkspaceEvent {
    StateChanged,
    PromptSent { chat: ChatId },
    AnswerChunk { chat: ChatId, text: String },
    TurnFinished { chat: ChatId },
    Disconnected { chat: ChatId },
    PromptRestored { chat: ChatId, draft: String },
}

impl EventEmitter<WorkspaceEvent> for Workspace {}

pub(crate) struct Workspace {
    record: Option<WorkspaceRecord>,
    acp: Acp,
    mcp_servers: Vec<acp::McpServer>,
    config_options: Vec<acp::SessionConfigOption>,
    status: ChatStatus,
    active_turn: Option<ActiveTurn>,
    error: Option<AgentError>,
    turn_incomplete: bool,
    permission_queue: PermissionQueue,
    active_permission: Option<ActivePermission>,
    running: Option<RunningSession>,
    pub(crate) task_generation: u64,
    setup_generation: u64,
    window: AnyWindowHandle,
}

impl Workspace {
    pub(crate) fn new(acp: Acp, window: &mut Window, _cx: &mut Context<Self>) -> Self {
        Self {
            record: None,
            acp,
            mcp_servers: Vec::new(),
            config_options: Vec::new(),
            status: ChatStatus::Idle,
            active_turn: None,
            error: None,
            turn_incomplete: false,
            permission_queue: PermissionQueue::new(),
            active_permission: None,
            running: None,
            task_generation: 0,
            setup_generation: 0,
            window: window.window_handle(),
        }
    }

    pub(crate) fn path(&self) -> Option<&Path> {
        self.record.as_ref().map(WorkspaceRecord::path)
    }

    pub(crate) fn has_workspace(&self) -> bool {
        self.record.is_some()
    }

    pub(crate) fn session_id(&self) -> Option<&SessionId> {
        self.record.as_ref()?.session_id()
    }

    pub(crate) fn status(&self) -> ChatStatus {
        self.status
    }

    pub(crate) fn config_options(&self) -> &[acp::SessionConfigOption] {
        &self.config_options
    }

    pub(crate) fn error_message(&self) -> Option<String> {
        let mut messages = Vec::new();
        if let Some(error) = &self.error {
            messages.push(error.message().to_owned());
        }
        if self.turn_incomplete {
            messages.push(
                "The connection dropped while the agent was responding. The answer may be incomplete."
                    .to_owned(),
            );
        }
        (!messages.is_empty()).then(|| messages.join(" "))
    }

    pub(crate) fn status_text(&self) -> Option<&'static str> {
        if !self.has_workspace() {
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

    pub(crate) fn can_switch_workspace(&self) -> bool {
        !self.status.is_turn_active()
            && !matches!(self.status, ChatStatus::Loading | ChatStatus::Configuring)
    }

    pub(crate) fn is_streaming_for(&self, chat: ChatId) -> bool {
        matches!(self.status, ChatStatus::Executing | ChatStatus::Cancelling)
            && self
                .active_turn
                .as_ref()
                .is_some_and(|turn| turn.chat == chat && turn.unsent.is_none())
    }

    pub(crate) fn is_turn_active_for(&self, chat: ChatId) -> bool {
        self.status.is_turn_active()
            && self
                .active_turn
                .as_ref()
                .is_some_and(|turn| turn.chat == chat)
    }

    fn emit_state(&mut self, cx: &mut Context<Self>) {
        cx.emit(WorkspaceEvent::StateChanged);
        cx.notify();
    }

    pub(crate) fn open(&mut self, record: WorkspaceRecord, cx: &mut Context<Self>) -> bool {
        if !self.can_switch_workspace() {
            return false;
        }
        if self
            .record
            .as_ref()
            .is_some_and(|current| current.path() == record.path())
        {
            return true;
        }
        self.reset_session(cx);
        self.record = Some(record);
        if self.session_id().is_some() {
            self.start_session_setup(cx);
        }
        self.emit_state(cx);
        true
    }

    pub(crate) fn prompt(
        &mut self,
        chat: ChatId,
        content: Vec<acp::ContentBlock>,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.status.is_ready_to_send() || !self.has_workspace() || self.active_turn.is_some() {
            return false;
        }
        self.error = None;
        self.turn_incomplete = false;
        self.active_turn = Some(ActiveTurn {
            id: crate::chat::session::TurnId::next(),
            chat,
            unsent: Some(content),
        });
        if self.session_id().is_none() || self.status == ChatStatus::Disconnected {
            self.start_session_setup(cx);
        } else {
            self.dispatch_pending_prompt(cx);
        }
        true
    }

    pub(crate) fn cancel_turn(&mut self, chat: ChatId, cx: &mut Context<Self>) {
        if self.status == ChatStatus::Executing
            && let Some(turn) = self.active_turn.as_ref()
            && turn.chat == chat
        {
            let turn_id = turn.id;
            self.cancel_permissions(cx);
            self.status = ChatStatus::Cancelling;
            self.dispatch_command(SessionCommand::Cancel { turn: turn_id }, cx);
            self.emit_state(cx);
        }
    }

    pub(crate) fn set_config_choice(
        &mut self,
        config_id: acp::SessionConfigId,
        value: acp::SessionConfigOptionValue,
        cx: &mut Context<Self>,
    ) {
        if self.status != ChatStatus::Idle || self.session_id().is_none() {
            return;
        }
        let Some(option) = self
            .config_options
            .iter()
            .find(|option| option.id == config_id)
        else {
            return;
        };
        let valid = matches!(
            (&option.kind, &value),
            (
                acp::SessionConfigKind::Boolean(_),
                acp::SessionConfigOptionValue::Boolean { .. }
            ) | (
                acp::SessionConfigKind::Select(_),
                acp::SessionConfigOptionValue::ValueId { .. }
            )
        );
        if !valid {
            return;
        }
        self.error = None;
        self.status = ChatStatus::Configuring;
        self.dispatch_command(SessionCommand::SetConfigOption { config_id, value }, cx);
        self.emit_state(cx);
    }

    pub(crate) fn dismiss_permission_or_cancel_turn(
        &mut self,
        chat: ChatId,
        cx: &mut Context<Self>,
    ) {
        if let Some(request) = self.active_permission.as_ref().map(|active| active.id) {
            self.on_permission_selected(request, None, cx);
            return;
        }
        self.cancel_turn(chat, cx);
    }

    pub(crate) fn resolve_permission(
        &mut self,
        id: PermissionId,
        selection: Option<acp::PermissionOptionId>,
        cx: &mut Context<Self>,
    ) -> bool {
        let resolved = self.permission_queue.resolve(id, selection);
        if resolved {
            self.sync_permission_later(cx);
            cx.notify();
        }
        resolved
    }

    fn dispatch_pending_prompt(&mut self, cx: &mut Context<Self>) {
        let Some(active) = &self.active_turn else {
            return;
        };
        let Some(content) = &active.unsent else {
            return;
        };
        let command = SessionCommand::Prompt {
            turn: active.id,
            content: content.clone(),
        };
        self.error = None;
        self.status = ChatStatus::Executing;
        self.dispatch_command(command, cx);
        self.emit_state(cx);
    }

    fn dispatch_command(&mut self, command: SessionCommand, cx: &mut Context<Self>) {
        if let Some(running) = &self.running
            && running.commands.try_send(command).is_ok()
        {
            return;
        }
        self.on_disconnected(Some(AgentError::new("The agent is not connected.")), cx);
    }

    pub(crate) fn active_turn_id(&self) -> Option<crate::chat::session::TurnId> {
        self.active_turn.as_ref().map(|turn| turn.id)
    }

    pub(crate) fn on_config_response(
        &mut self,
        options: Vec<acp::SessionConfigOption>,
        cx: &mut Context<Self>,
    ) {
        self.config_options = options;
        self.error = None;
        self.status = ChatStatus::Idle;
        self.emit_state(cx);
    }

    pub(crate) fn on_config_failure(&mut self, message: String, cx: &mut Context<Self>) {
        self.error = Some(AgentError::new(message));
        self.status = ChatStatus::Idle;
        self.emit_state(cx);
    }

    fn apply_update(&mut self, update: acp::SessionUpdate, cx: &mut Context<Self>) {
        match update {
            acp::SessionUpdate::ConfigOptionUpdate(update) => {
                self.config_options = update.config_options;
                self.emit_state(cx);
            }
            acp::SessionUpdate::AgentMessageChunk(chunk) => {
                let Some(turn) = self.active_turn.as_ref() else {
                    return;
                };
                if !self.is_streaming_for(turn.chat) {
                    return;
                }
                if let acp::ContentBlock::Text(text) = chunk.content {
                    cx.emit(WorkspaceEvent::AnswerChunk {
                        chat: turn.chat,
                        text: text.text,
                    });
                }
            }
            _ => {}
        }
    }

    pub(crate) fn apply_session_event(&mut self, item: DispatchItem, cx: &mut Context<Self>) {
        match item {
            DispatchItem::Update(update) => self.apply_update(update, cx),
            DispatchItem::Permission(permission) => self.enqueue_permission(permission, cx),
        }
    }

    pub(crate) fn finish_turn(
        &mut self,
        turn: crate::chat::session::TurnId,
        result: Result<acp::PromptResponse, Error>,
        cx: &mut Context<Self>,
    ) {
        if self.active_turn_id() != Some(turn) {
            return;
        }
        let chat = self
            .active_turn
            .as_ref()
            .map(|active| active.chat)
            .expect("checked active turn");
        self.cancel_permissions(cx);
        self.error = match result {
            Err(error) => Some(AgentError::from_any(error)),
            Ok(_) => None,
        };
        self.status = ChatStatus::Idle;
        self.clear_active_turn();
        cx.emit(WorkspaceEvent::TurnFinished { chat });
        self.emit_state(cx);
    }

    pub(crate) fn cancel_failure(
        &mut self,
        error: AgentError,
        turn: crate::chat::session::TurnId,
        cx: &mut Context<Self>,
    ) {
        if self.active_turn_id() == Some(turn) && self.status == ChatStatus::Cancelling {
            self.error = Some(error);
            self.status = ChatStatus::Executing;
            self.emit_state(cx);
        }
    }

    pub(crate) fn mark_prompt_sent(
        &mut self,
        turn: crate::chat::session::TurnId,
        cx: &mut Context<Self>,
    ) {
        let Some(active) = self.active_turn.as_mut().filter(|active| active.id == turn) else {
            return;
        };
        active.unsent.take();
        let chat = active.chat;
        cx.emit(WorkspaceEvent::PromptSent { chat });
        self.emit_state(cx);
    }

    pub(crate) fn on_disconnected(&mut self, error: Option<AgentError>, cx: &mut Context<Self>) {
        let was_loading = self.status == ChatStatus::Loading;
        self.cancel_permissions(cx);
        self.clear_session_task();

        let active = self
            .active_turn
            .as_ref()
            .map(|turn| (turn.chat, turn.unsent.is_some()));
        let answer_in_flight = matches!(self.status, ChatStatus::Cancelling)
            || (self.status == ChatStatus::Executing && active.is_some_and(|(_, unsent)| !unsent));
        if answer_in_flight {
            self.turn_incomplete = true;
        }
        self.status = ChatStatus::Disconnected;
        match active {
            Some((_, true)) => {
                let reason = error.unwrap_or_else(|| AgentError::new("The connection dropped."));
                self.restore_unsent_prompt(reason, cx);
            }
            Some((chat, false)) => {
                let reason = error.unwrap_or_else(|| AgentError::new("The connection dropped."));
                self.error = Some(AgentError::new(format!(
                    "{reason} The agent may still be processing your message."
                )));
                self.clear_active_turn();
                cx.emit(WorkspaceEvent::Disconnected { chat });
            }
            None => {
                if let Some(error) = error {
                    self.error = Some(error);
                } else if was_loading {
                    self.error = Some(AgentError::new("The connection dropped."));
                }
            }
        }
        self.emit_state(cx);
    }

    fn restore_unsent_prompt(&mut self, error: AgentError, cx: &mut Context<Self>) {
        self.error = Some(error);
        let Some((chat, content)) = self
            .active_turn
            .as_mut()
            .and_then(|turn| turn.unsent.take().map(|content| (turn.chat, content)))
        else {
            return;
        };
        let draft = content_text(&content);
        self.active_turn = None;
        cx.emit(WorkspaceEvent::PromptRestored { chat, draft });
    }

    fn clear_active_turn(&mut self) {
        self.active_turn = None;
        self.cancel_permissions_internal();
    }

    fn reset_session(&mut self, cx: &mut Context<Self>) {
        self.stop_session_task(None, cx);
        self.setup_generation = self.setup_generation.wrapping_add(1);
        self.status = ChatStatus::Idle;
        self.config_options.clear();
        self.active_turn = None;
        self.error = None;
        self.turn_incomplete = false;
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
                    self.emit_state(cx);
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
            let save_error = match self.record.as_mut() {
                Some(record) => record
                    .set_session_id(session_id.clone())
                    .err()
                    .map(|error| error.to_string()),
                None => Some("No workspace is selected.".to_owned()),
            };
            if let Some(message) = save_error {
                if connection.supports_close() {
                    connection
                        .to()
                        .send_request(acp::CloseSessionRequest::new(session_id))
                        .detach();
                }
                drop(session);
                self.status = ChatStatus::Idle;
                self.restore_unsent_prompt(
                    AgentError::new(format!("Could not save workspace session: {message}")),
                    cx,
                );
                self.emit_state(cx);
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
        self.emit_state(cx);
    }

    fn start_session_setup(&mut self, cx: &mut Context<Self>) {
        let Some(working_dir) = self.record.as_ref().map(|record| record.path.clone()) else {
            return;
        };
        self.status = ChatStatus::Loading;
        self.emit_state(cx);
        let session_id = self.session_id().cloned();
        let acp = self.acp.clone();
        let mcp_servers = self.mcp_servers.clone();
        let generation = self.setup_generation;
        let workspace = cx.weak_entity();
        cx.spawn(async move |_, cx| {
            let setup = match session_id {
                None => create_session(&acp, working_dir, mcp_servers).await,
                Some(id) => restore_session(&acp, id, working_dir, mcp_servers).await,
            };
            if let Some(workspace) = workspace.upgrade() {
                workspace.update(cx, |workspace, cx| {
                    workspace.on_session_setup(setup, generation, cx);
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
        let workspace = cx.weak_entity();
        let task_connection = connection.clone();
        let task = cx.spawn(async move |_, cx| {
            SessionTask::new(session)
                .run(task_connection, commands_rx, workspace, generation, cx)
                .await;
        });
        self.running = Some(RunningSession {
            connection,
            commands: commands_tx,
            _task: task,
        });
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
            .send_request(acp::CloseSessionRequest::new(session))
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
                .send_request(acp::CloseSessionRequest::new(session))
                .detach();
        }
        self.cancel_permissions(cx);
        self.clear_session_task();
    }

    fn clear_session_task(&mut self) {
        self.running = None;
        self.task_generation = self.task_generation.wrapping_add(1);
    }

    // Permissions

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
            cx.notify();
        }
    }

    fn sync_permission_later(&self, cx: &mut Context<Self>) {
        let window = self.window;
        let workspace = cx.weak_entity();
        cx.spawn(async move |_, cx| {
            let _ = window.update(cx, |_, window, cx| {
                workspace
                    .update(cx, |workspace, cx| workspace.sync_permission(window, cx))
                    .ok();
            });
        })
        .detach();
    }

    fn sync_permission(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let permission = self.permission_queue.view();
        if permission.as_ref().map(|request| request.id)
            == self.active_permission.as_ref().map(|active| active.id)
        {
            return;
        }
        self.close_permission(window, cx);
        if let Some(permission) = permission {
            self.show_permission(permission, window, cx);
        }
    }

    fn show_permission(
        &mut self,
        permission: PermissionView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let request_id = permission.id;
        let description = permission
            .request
            .tool_call
            .fields
            .title
            .clone()
            .or_else(|| {
                permission
                    .request
                    .tool_call
                    .fields
                    .kind
                    .map(|kind| format!("{kind:?}"))
            })
            .unwrap_or_else(|| "The agent needs permission".to_owned());
        let options = permission
            .request
            .options
            .iter()
            .map(|option| (option.option_id.to_string(), option.name.clone()))
            .collect();
        let dialog = cx.new(|_| PermissionDialog::new(description.into(), options));
        let subscription = cx.subscribe_in(&dialog, window, move |workspace, _, event, _, cx| {
            let selection = match event {
                PermissionEvent::Select(id) => Some(acp::PermissionOptionId::new(id.clone())),
                PermissionEvent::Cancel => None,
            };
            workspace.on_permission_selected(request_id, selection, cx);
        });
        let weak = cx.weak_entity();
        PermissionDialog::open(dialog.clone(), window, cx, move |_, cx| {
            if let Some(workspace) = weak.upgrade() {
                workspace.update(cx, |workspace, cx| {
                    workspace.on_permission_selected(request_id, None, cx);
                });
            }
        });
        self.active_permission = Some(ActivePermission {
            id: request_id,
            _dialog: dialog,
            resolving: false,
            _subscription: subscription,
        });
    }

    fn close_permission(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_permission.take().is_some() {
            window.close_dialog(cx);
        }
    }

    fn on_permission_selected(
        &mut self,
        request: PermissionId,
        selection: Option<acp::PermissionOptionId>,
        cx: &mut Context<Self>,
    ) {
        if self
            .active_permission
            .as_ref()
            .is_none_or(|active| active.id != request || active.resolving)
        {
            return;
        }
        if let Some(active) = self.active_permission.as_mut() {
            active.resolving = true;
        }
        let resolved = self.resolve_permission(request, selection, cx);
        if !resolved && let Some(active) = self.active_permission.as_mut() {
            active.resolving = false;
        }
    }

    fn cancel_permissions(&mut self, cx: &mut Context<Self>) {
        self.cancel_permissions_internal();
        self.sync_permission_later(cx);
    }

    fn cancel_permissions_internal(&mut self) {
        self.permission_queue.cancel();
    }
}

fn content_text(content: &[acp::ContentBlock]) -> String {
    content
        .iter()
        .filter_map(|block| match block {
            acp::ContentBlock::Text(text) => Some(text.text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

async fn create_session(
    acp: &Acp,
    working_dir: PathBuf,
    mcp_servers: Vec<acp::McpServer>,
) -> Result<SessionSetup, AgentError> {
    let connection = acp.connection().await.map_err(AgentError::new)?;
    let request = acp::NewSessionRequest::new(working_dir).mcp_servers(mcp_servers);
    let setup = connection
        .to()
        .build_session_from(request)
        .block_task()
        .start_session()
        .await
        .map_err(AgentError::from_any)?;
    Ok(SessionSetup {
        session: setup.session,
        connection,
        config_options: setup.response.config_options,
        kind: SessionKind::New,
    })
}

async fn restore_session(
    acp: &Acp,
    session: SessionId,
    working_dir: PathBuf,
    mcp_servers: Vec<acp::McpServer>,
) -> Result<SessionSetup, AgentError> {
    let connection = acp.connection().await.map_err(AgentError::new)?;
    let can_load = connection.supports_load();
    let can_resume = connection.supports_resume();
    if !can_load && !can_resume {
        return Err(AgentError::new(
            "The agent does not support loading this session.",
        ));
    }
    let resume = can_resume;
    let (mut active, mut config_options) = if resume {
        let setup = connection
            .to()
            .resume_session_from(
                acp::ResumeSessionRequest::new(session, working_dir).mcp_servers(mcp_servers),
            )
            .block_task()
            .start_session()
            .await
            .map_err(AgentError::from_any)?;
        (setup.session, setup.response.config_options)
    } else {
        let setup = connection
            .to()
            .load_session_from(
                acp::LoadSessionRequest::new(session, working_dir).mcp_servers(mcp_servers),
            )
            .block_task()
            .start_session()
            .await
            .map_err(AgentError::from_any)?;
        (setup.session, setup.response.config_options)
    };
    if !resume {
        consume_replay(&mut active, &mut config_options)
            .await
            .map_err(AgentError::from_any)?;
    }
    Ok(SessionSetup {
        session: active,
        connection,
        config_options,
        kind: if resume {
            SessionKind::Resumed
        } else {
            SessionKind::Loaded
        },
    })
}

async fn consume_replay(
    session: &mut agent_client_protocol::v1::ActiveSession<'static, AgentRole>,
    config_options: &mut Option<Vec<acp::SessionConfigOption>>,
) -> Result<(), Error> {
    while let Some(message) = crate::chat::session::try_read_update(session) {
        if let agent_client_protocol::v1::SessionMessage::Message(dispatch) = message? {
            match crate::chat::session::dispatch_item(dispatch).await? {
                Some(DispatchItem::Update(acp::SessionUpdate::ConfigOptionUpdate(update))) => {
                    *config_options = Some(update.config_options);
                }
                Some(DispatchItem::Permission(permission)) => permission.select(None),
                _ => {}
            }
        }
    }
    Ok(())
}
