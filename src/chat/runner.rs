use crate::acp::{Connection, DispatchItem, PendingPermission, dispatch_items};
use crate::chat::session::{AgentError, TurnId};
use agent_client_protocol::v1::schema::*;
use agent_client_protocol::v1::{ActiveSession, SessionMessage};
use agent_client_protocol::{Agent as AgentRole, Error};
use async_channel::{Receiver, Sender};
use std::sync::Arc;

pub(crate) enum RunnerCommand {
    Prompt {
        turn: TurnId,
        content: Vec<ContentBlock>,
    },
    SetConfigOption {
        config_id: SessionConfigId,
        value: SessionConfigOptionValue,
    },
    Cancel,
}

pub(crate) enum RunnerEvent {
    Update(SessionUpdate),
    Permission(PendingPermission),
    PromptAccepted {
        turn: TurnId,
        content: Vec<ContentBlock>,
    },
    PromptRejected {
        turn: TurnId,
        error: AgentError,
    },
    PromptFinished(Result<PromptResponse, Error>),
    ConfigFinished(Result<Vec<SessionConfigOption>, Error>),
    CancelFailed(AgentError),
    Disconnected,
}

enum Selected {
    Message(Box<Result<SessionMessage, Error>>),
    Command(Option<RunnerCommand>),
    Terminated,
}

pub(crate) fn spawn_runner(
    runtime: tokio::runtime::Handle,
    connection: Arc<Connection>,
    mut session: ActiveSession<'static, AgentRole>,
    events: Sender<RunnerEvent>,
) -> Sender<RunnerCommand> {
    let (commands_tx, commands_rx) = async_channel::unbounded();
    let session_id = session.session_id().clone();
    runtime.spawn(async move {
        loop {
            let selected = {
                let read = session.read_update();
                tokio::pin!(read);
                tokio::select! {
                    biased;
                    message = &mut read => Selected::Message(Box::new(message)),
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
                Selected::Terminated => {
                    let _ = events.send(RunnerEvent::Disconnected).await;
                    return;
                }
                Selected::Command(Some(RunnerCommand::Prompt { turn, content })) => {
                    let event = match session.send_prompt_blocks(content.clone()) {
                        Ok(()) => RunnerEvent::PromptAccepted { turn, content },
                        Err(error) => RunnerEvent::PromptRejected {
                            turn,
                            error: AgentError::from_any(error),
                        },
                    };
                    if events.send(event).await.is_err() {
                        return;
                    }
                }
                Selected::Command(Some(RunnerCommand::SetConfigOption { config_id, value })) => {
                    let request =
                        SetSessionConfigOptionRequest::new(session_id.clone(), config_id, value);
                    let result = session
                        .connection()
                        .send_request(request)
                        .block_task()
                        .await
                        .map(|response| response.config_options);
                    if events
                        .send(RunnerEvent::ConfigFinished(result))
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
                Selected::Command(Some(RunnerCommand::Cancel)) => {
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

pub(crate) async fn next_event(receiver: &Receiver<RunnerEvent>) -> Option<RunnerEvent> {
    receiver.recv().await.ok()
}
