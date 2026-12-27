use crate::acp::Connection;
use crate::chat::ChatId;
use crate::permission::PendingPermission;
use crate::workspace::Workspace;
use agent_client_protocol::v1::schema as acp;
use agent_client_protocol::v1::{ActiveSession, SessionMessage};
use agent_client_protocol::{Agent as AgentRole, Error};
use async_channel::Receiver;
use futures::FutureExt;
use gpui_kit::{AsyncApp, WeakEntity};
use std::fmt;
use std::task::{Context as TaskContext, Poll, Waker};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TurnId(u64);

impl TurnId {
    pub(crate) fn next() -> Self {
        static TURNS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        Self(TURNS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ChatStatus {
    Loading,
    #[default]
    Idle,
    Configuring,
    Executing,
    Cancelling,
    Disconnected,
}

impl ChatStatus {
    pub fn is_turn_active(self) -> bool {
        matches!(self, Self::Executing | Self::Cancelling)
    }

    pub fn is_ready_to_send(self) -> bool {
        matches!(self, Self::Idle | Self::Disconnected)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentError(String);

impl AgentError {
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }

    pub fn message(&self) -> &str {
        &self.0
    }

    pub(crate) fn from_any(error: impl fmt::Display) -> Self {
        Self::new(error.to_string())
    }
}

impl fmt::Display for AgentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for AgentError {}

#[derive(Debug)]
pub(crate) enum SessionCommand {
    Prompt {
        turn: TurnId,
        content: Vec<acp::ContentBlock>,
    },
    SetConfigOption {
        config_id: acp::SessionConfigId,
        value: acp::SessionConfigOptionValue,
    },
    Cancel {
        turn: TurnId,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SessionKind {
    New,
    Loaded,
    Resumed,
}

pub(crate) struct SessionSetup {
    pub(crate) session: ActiveSession<'static, AgentRole>,
    pub(crate) connection: Connection,
    pub(crate) config_options: Option<Vec<acp::SessionConfigOption>>,
    pub(crate) kind: SessionKind,
}

pub(crate) struct ActiveTurn {
    pub(crate) id: TurnId,
    pub(crate) chat: ChatId,
    pub(crate) unsent: Option<Vec<acp::ContentBlock>>,
}

pub(crate) enum DispatchItem {
    Update(acp::SessionUpdate),
    Permission(PendingPermission),
}

pub(crate) struct SessionTask {
    pub(crate) session: ActiveSession<'static, AgentRole>,
}

impl SessionTask {
    pub(crate) fn new(session: ActiveSession<'static, AgentRole>) -> Self {
        Self { session }
    }

    pub(crate) fn session_id(&self) -> &acp::SessionId {
        self.session.session_id()
    }
}

type ConfigResult = Result<Vec<acp::SessionConfigOption>, Error>;
type ConfigAck = async_channel::Sender<()>;

enum Selected {
    Message(Box<Result<SessionMessage, Error>>),
    Config((ConfigResult, ConfigAck)),
    Command(Option<SessionCommand>),
    Terminated,
}

impl SessionTask {
    pub(crate) async fn run(
        self,
        connection: Connection,
        commands_rx: Receiver<SessionCommand>,
        workspace: WeakEntity<Workspace>,
        generation: u64,
        cx: &mut AsyncApp,
    ) {
        let mut task = self;
        let (config_tx, config_rx) = async_channel::unbounded::<(ConfigResult, ConfigAck)>();
        let session_id = task.session_id().clone();
        loop {
            let selected = {
                let read = task.session.read_update().fuse();
                futures::pin_mut!(read);
                let config = config_rx.recv().fuse();
                futures::pin_mut!(config);
                let command = commands_rx.recv().fuse();
                futures::pin_mut!(command);
                let terminated = connection.terminated().fuse();
                futures::pin_mut!(terminated);
                futures::select_biased! {
                    message = read => Selected::Message(Box::new(message)),
                    received = config => Selected::Config(received.expect("config channel")),
                    command = command => Selected::Command(command.ok()),
                    _ = terminated => Selected::Terminated,
                }
            };
            match selected {
                Selected::Message(message) => {
                    if !handle_session_message(*message, &workspace, generation, cx).await {
                        return;
                    }
                }
                Selected::Config((result, ack)) => {
                    loop {
                        let Some(message) = try_read_update(&mut task.session) else {
                            break;
                        };
                        if !handle_session_message(message, &workspace, generation, cx).await {
                            return;
                        }
                    }
                    if !update_workspace(&workspace, generation, cx, |workspace, cx| match result {
                        Ok(options) => workspace.on_config_response(options, cx),
                        Err(error) => workspace.on_config_failure(error.to_string(), cx),
                    }) {
                        return;
                    }
                    let _ = ack.send(()).await;
                }
                Selected::Terminated => {
                    update_workspace(&workspace, generation, cx, |workspace, cx| {
                        workspace.on_disconnected(None, cx);
                    });
                    return;
                }
                Selected::Command(Some(SessionCommand::Prompt { turn, content })) => {
                    match task.session.send_prompt_blocks(content) {
                        Ok(()) => {
                            if !update_workspace(&workspace, generation, cx, |workspace, cx| {
                                workspace.mark_prompt_sent(turn, cx);
                            }) {
                                return;
                            }
                        }
                        Err(error) => {
                            let error = AgentError::from_any(error);
                            update_workspace(&workspace, generation, cx, |workspace, cx| {
                                if workspace.active_turn_id() == Some(turn) {
                                    workspace.on_disconnected(Some(error), cx);
                                }
                            });
                            return;
                        }
                    }
                }
                Selected::Command(Some(SessionCommand::SetConfigOption { config_id, value })) => {
                    let request = acp::SetSessionConfigOptionRequest::new(
                        session_id.clone(),
                        config_id,
                        value,
                    );
                    let connection = task.session.connection().clone();
                    let sender = config_tx.clone();
                    if let Err(error) = connection.prepare_request(request).on_receiving_result(
                        async move |result| {
                            let result = result.map(|response| response.config_options);
                            let (ack_tx, ack_rx) = async_channel::bounded(1);
                            if sender.send((result, ack_tx)).await.is_ok() {
                                let _ = ack_rx.recv().await;
                            }
                            Ok(())
                        },
                    ) && !update_workspace(&workspace, generation, cx, |workspace, cx| {
                        workspace.on_config_failure(error.to_string(), cx);
                    }) {
                        return;
                    }
                }
                Selected::Command(Some(SessionCommand::Cancel { turn })) => {
                    if let Err(error) = task
                        .session
                        .connection()
                        .send_notification(acp::CancelNotification::new(session_id.clone()))
                    {
                        let error = AgentError::from_any(error);
                        if !update_workspace(&workspace, generation, cx, |workspace, cx| {
                            workspace.cancel_failure(error, turn, cx);
                        }) {
                            return;
                        }
                    }
                }
                Selected::Command(None) => return,
            }
        }
    }
}

fn update_workspace(
    workspace: &WeakEntity<Workspace>,
    generation: u64,
    cx: &mut AsyncApp,
    update: impl FnOnce(&mut Workspace, &mut gpui_kit::Context<Workspace>),
) -> bool {
    let Some(workspace) = workspace.upgrade() else {
        return false;
    };
    let mut matched = false;
    workspace.update(cx, |workspace, cx| {
        if workspace.task_generation == generation {
            matched = true;
            update(workspace, cx);
        }
    });
    matched
}

async fn handle_session_message(
    message: Result<SessionMessage, Error>,
    workspace: &WeakEntity<Workspace>,
    generation: u64,
    cx: &mut AsyncApp,
) -> bool {
    match message {
        Ok(SessionMessage::Message(dispatch)) => match dispatch_item(dispatch).await {
            Ok(Some(item)) => update_workspace(workspace, generation, cx, |workspace, cx| {
                workspace.apply_session_event(item, cx);
            }),
            Ok(None) => true,
            Err(_) => {
                update_workspace(workspace, generation, cx, |workspace, cx| {
                    workspace.on_disconnected(None, cx);
                });
                false
            }
        },
        Ok(SessionMessage::PromptResponse(result)) => {
            update_workspace(workspace, generation, cx, |workspace, cx| {
                if let Some(turn) = workspace.active_turn_id() {
                    workspace.finish_turn(turn, result, cx);
                }
            })
        }
        Ok(_) => true,
        Err(_) => {
            update_workspace(workspace, generation, cx, |workspace, cx| {
                workspace.on_disconnected(None, cx);
            });
            false
        }
    }
}

pub(crate) fn try_read_update(
    session: &mut ActiveSession<'static, AgentRole>,
) -> Option<Result<SessionMessage, Error>> {
    let mut read = std::pin::pin!(session.read_update());
    let mut cx = TaskContext::from_waker(Waker::noop());
    match read.as_mut().poll(&mut cx) {
        Poll::Ready(result) => Some(result),
        Poll::Pending => None,
    }
}

pub(crate) async fn dispatch_item(
    dispatch: agent_client_protocol::v1::Dispatch,
) -> Result<Option<DispatchItem>, Error> {
    use agent_client_protocol::util::MatchDispatch;
    let mut item = None;
    MatchDispatch::new(dispatch.into_raw())
        .if_notification(async |notification: acp::SessionNotification| {
            item = Some(DispatchItem::Update(notification.update));
            Ok::<_, Error>(())
        })
        .await
        .if_request(
            async |request: acp::RequestPermissionRequest,
                   responder: agent_client_protocol::Responder<acp::RequestPermissionResponse>| {
                item = Some(DispatchItem::Permission(PendingPermission::new(
                    request, responder,
                )));
                Ok::<_, Error>(())
            },
        )
        .await
        .otherwise_ignore()?;
    Ok(item)
}
