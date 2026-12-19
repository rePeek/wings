use crate::acp::Connection;
use crate::chat::permission::PendingPermission;
use crate::chat::session::{AgentError, SessionCommand, TurnId};
use agent_client_protocol::v1::schema::*;
use agent_client_protocol::v1::{ActiveSession, SessionMessage};
use agent_client_protocol::{Agent as AgentRole, Error};
use async_channel::Sender;
use std::future::Future;
use std::pin::Pin;

pub(crate) enum DispatchItem {
    Update(SessionUpdate),
    Permission(PendingPermission),
}

pub(crate) enum RunnerEvent {
    Update(SessionUpdate),
    Permission(PendingPermission),
    PromptAccepted { turn: TurnId },
    PromptRejected { turn: TurnId, error: AgentError },
    PromptFinished(Result<PromptResponse, Error>),
    ConfigFinished(Result<Vec<SessionConfigOption>, Error>),
    CancelFailed(AgentError),
    Disconnected,
}

enum Selected {
    Message(Box<Result<SessionMessage, Error>>),
    Config(Result<Vec<SessionConfigOption>, Error>),
    Command(Option<SessionCommand>),
    Terminated,
}

type ConfigFuture = Pin<Box<dyn Future<Output = Result<Vec<SessionConfigOption>, Error>> + Send>>;

pub(crate) fn spawn_runner(
    runtime: tokio::runtime::Handle,
    connection: Connection,
    mut session: ActiveSession<'static, AgentRole>,
    events: Sender<RunnerEvent>,
) -> Sender<SessionCommand> {
    let (commands_tx, commands_rx) = async_channel::unbounded();
    let session_id = session.session_id().clone();
    runtime.spawn(async move {
        let mut pending_config: Option<ConfigFuture> = None;
        loop {
            let selected = {
                let read = session.read_update();
                tokio::pin!(read);
                let has_config = pending_config.is_some();
                tokio::select! {
                    biased;
                    message = &mut read => Selected::Message(Box::new(message)),
                    result = async { pending_config.as_mut().expect("pending config").await }, if has_config => Selected::Config(result),
                    command = commands_rx.recv() => Selected::Command(command.ok()),
                    _ = connection.terminated() => Selected::Terminated,
                }
            };
            match selected {
                Selected::Message(message) => match *message {
                    Ok(SessionMessage::Message(dispatch)) => match dispatch_items(dispatch).await {
                        Ok(items) => {
                            for item in items {
                                let event = match item {
                                    DispatchItem::Update(update) => RunnerEvent::Update(update),
                                    DispatchItem::Permission(permission) => {
                                        RunnerEvent::Permission(permission)
                                    }
                                };
                                if events.send(event).await.is_err() {
                                    return;
                                }
                            }
                        }
                        Err(_) => {
                            let _ = events.send(RunnerEvent::Disconnected).await;
                            return;
                        }
                    },
                    Ok(SessionMessage::PromptResponse(result)) => {
                        if events
                            .send(RunnerEvent::PromptFinished(result))
                            .await
                            .is_err()
                        {
                            return;
                        }
                    }
                    Ok(_) => {}
                    Err(_) => {
                        let _ = events.send(RunnerEvent::Disconnected).await;
                        return;
                    }
                },
                Selected::Config(result) => {
                    pending_config = None;
                    if events
                        .send(RunnerEvent::ConfigFinished(result))
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
                Selected::Terminated => {
                    let _ = events.send(RunnerEvent::Disconnected).await;
                    return;
                }
                Selected::Command(Some(SessionCommand::Prompt { turn, content })) => {
                    let event = match session.send_prompt_blocks(content) {
                        Ok(()) => RunnerEvent::PromptAccepted { turn },
                        Err(error) => RunnerEvent::PromptRejected {
                            turn,
                            error: AgentError::from_any(error),
                        },
                    };
                    if events.send(event).await.is_err() {
                        return;
                    }
                }
                Selected::Command(Some(SessionCommand::SetConfigOption { config_id, value })) => {
                    let request =
                        SetSessionConfigOptionRequest::new(session_id.clone(), config_id, value);
                    let connection = session.connection().clone();
                    pending_config = Some(Box::pin(async move {
                        connection
                            .send_request(request)
                            .block_task()
                            .await
                            .map(|response| response.config_options)
                    }));
                }
                Selected::Command(Some(SessionCommand::Cancel)) => {
                    if let Err(error) = session
                        .connection()
                        .send_notification(CancelNotification::new(session_id.clone()))
                    {
                        let event = RunnerEvent::CancelFailed(AgentError::from_any(error));
                        if events.send(event).await.is_err() {
                            return;
                        }
                    }
                }
                Selected::Command(None) => return,
            }
        }
    });
    commands_tx
}

pub(crate) async fn dispatch_items(
    dispatch: agent_client_protocol::v1::Dispatch,
) -> Result<Vec<DispatchItem>, Error> {
    use agent_client_protocol::util::MatchDispatch;
    let mut items = Vec::new();
    let mut permission = None;
    MatchDispatch::new(dispatch.into_raw())
        .if_notification(async |notification: SessionNotification| {
            items.push(DispatchItem::Update(notification.update));
            Ok::<_, Error>(())
        })
        .await
        .if_request(
            async |request: RequestPermissionRequest,
                   responder: agent_client_protocol::Responder<RequestPermissionResponse>| {
                permission = Some((request, responder));
                Ok::<_, Error>(())
            },
        )
        .await
        .otherwise_ignore()?;
    if let Some((request, responder)) = permission {
        items.push(DispatchItem::Permission(PendingPermission::new(
            request, responder,
        )));
    }
    Ok(items)
}
