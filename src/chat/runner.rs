use crate::acp::Connection;
use crate::chat::permission::PendingPermission;
use crate::chat::session::{AgentError, SessionCommand, TurnId};
use agent_client_protocol::v1::schema::*;
use agent_client_protocol::v1::{ActiveSession, SessionMessage};
use agent_client_protocol::{Agent as AgentRole, Error};
use async_channel::Sender;
use futures::FutureExt;
use gpui_kit::BackgroundExecutor;
use std::future::Future;
use std::task::{Context, Poll, Waker};

pub(crate) enum DispatchItem {
    Update(SessionUpdate),
    Permission(PendingPermission),
}

pub(crate) enum RunnerEvent {
    Item(Box<DispatchItem>),
    PromptAccepted { turn: TurnId },
    PromptRejected { turn: TurnId, error: AgentError },
    PromptFinished(Result<PromptResponse, Error>),
    ConfigFinished(Result<Vec<SessionConfigOption>, Error>),
    CancelFailed(AgentError),
    Disconnected,
}

type ConfigResult = Result<Vec<SessionConfigOption>, Error>;
type ConfigAck = Sender<()>;

enum Selected {
    Message(Box<Result<SessionMessage, Error>>),
    Config((ConfigResult, ConfigAck)),
    Command(Option<SessionCommand>),
    Terminated,
}

pub(crate) fn spawn_runner(
    executor: BackgroundExecutor,
    connection: Connection,
    mut session: ActiveSession<'static, AgentRole>,
    events: Sender<RunnerEvent>,
) -> Sender<SessionCommand> {
    let (commands_tx, commands_rx) = async_channel::unbounded();
    let (config_tx, config_rx) = async_channel::unbounded::<(ConfigResult, ConfigAck)>();
    let session_id = session.session_id().clone();
    executor
        .spawn(async move {
            loop {
                let selected = {
                    let read = session.read_update().fuse();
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
                        if !handle_session_message(*message, &events).await {
                            return;
                        }
                    }
                    Selected::Config((result, ack)) => {
                        // The SDK holds the dispatch loop while this response is
                        // handled, so drain updates routed before it before
                        // releasing the event and acknowledging the response.
                        loop {
                            let Some(message) = try_read_update(&mut session) else {
                                break;
                            };
                            if !handle_session_message(message, &events).await {
                                return;
                            }
                        }
                        if events
                            .send(RunnerEvent::ConfigFinished(result))
                            .await
                            .is_err()
                        {
                            return;
                        }
                        let _ = ack.send(()).await;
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
                    Selected::Command(Some(SessionCommand::SetConfigOption {
                        config_id,
                        value,
                    })) => {
                        let request = SetSessionConfigOptionRequest::new(
                            session_id.clone(),
                            config_id,
                            value,
                        );
                        let connection = session.connection().clone();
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
                        ) {
                            let event = RunnerEvent::ConfigFinished(Err(error));
                            if events.send(event).await.is_err() {
                                return;
                            }
                        }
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
        })
        .detach();
    commands_tx
}

async fn handle_session_message(
    message: Result<SessionMessage, Error>,
    events: &Sender<RunnerEvent>,
) -> bool {
    match message {
        Ok(SessionMessage::Message(dispatch)) => match dispatch_item(dispatch).await {
            Ok(Some(item)) => events.send(RunnerEvent::Item(Box::new(item))).await.is_ok(),
            Ok(None) => true,
            Err(_) => {
                let _ = events.send(RunnerEvent::Disconnected).await;
                false
            }
        },
        Ok(SessionMessage::PromptResponse(result)) => events
            .send(RunnerEvent::PromptFinished(result))
            .await
            .is_ok(),
        Ok(_) => true,
        Err(_) => {
            let _ = events.send(RunnerEvent::Disconnected).await;
            false
        }
    }
}

pub(crate) fn try_read_update(
    session: &mut ActiveSession<'static, AgentRole>,
) -> Option<Result<SessionMessage, Error>> {
    let mut read = std::pin::pin!(session.read_update());
    let mut cx = Context::from_waker(Waker::noop());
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
        .if_notification(async |notification: SessionNotification| {
            item = Some(DispatchItem::Update(notification.update));
            Ok::<_, Error>(())
        })
        .await
        .if_request(
            async |request: RequestPermissionRequest,
                   responder: agent_client_protocol::Responder<RequestPermissionResponse>| {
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
