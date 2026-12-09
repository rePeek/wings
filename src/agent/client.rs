use super::{Endpoint, Presentation, Question, QuestionId, Request, config::Config};
use agent_client_protocol::schema::{ProtocolVersion, v1::*};
use agent_client_protocol::{Agent, Client, ConnectionTo, Error, Responder};
use agent_client_protocol_http::HttpClient;
use std::sync::{Arc, Mutex};

type State = Arc<Mutex<Presentation>>;
fn publish(state: &State, tx: &async_channel::Sender<Presentation>) {
    // Unbounded channel: protocol deltas must never be dropped.
    let _ = tx.send_blocking(state.lock().unwrap().clone());
}

pub fn start() -> Endpoint {
    let (commands, rx) = async_channel::unbounded();
    let (tx, updates) = async_channel::unbounded();
    let (closed_tx, closed) = async_channel::bounded(1);
    std::thread::Builder::new()
        .name("wings-acp".into())
        .spawn(move || {
            let runtime = tokio::runtime::Runtime::new().expect("create Tokio runtime");
            runtime.block_on(async move {
                let state = Arc::new(Mutex::new(Presentation::default()));
                if let Err(error) = run(rx, tx.clone(), state.clone()).await {
                    let mut s = state.lock().unwrap();
                    s.ready = false;
                    s.busy = false;
                    s.activity = "Disconnected · turn status unknown".into();
                    s.notices.push(error.to_string());
                    drop(s);
                    publish(&state, &tx);
                }
                closed_tx.close();
            });
        })
        .expect("start ACP thread");
    Endpoint::new(updates, closed, move |request| {
        commands.send_blocking(request).is_ok()
    })
}

async fn run(
    rx: async_channel::Receiver<Request>,
    tx: async_channel::Sender<Presentation>,
    state: State,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let config = Config::load()?;
    let key = std::env::var(&config.auth_env)
        .map_err(|_| format!("Set {} before starting Wings", config.auth_env))?;
    let mut headers = reqwest::header::HeaderMap::new();
    let mut secret = reqwest::header::HeaderValue::from_str(&key)?;
    secret.set_sensitive(true);
    headers.insert("X-Secret-Key", secret);
    let http = reqwest::Client::builder()
        .default_headers(headers)
        .build()?;
    let transport = HttpClient::with_endpoint_and_client(&config.endpoint, http)?;
    let notify_state = state.clone();
    let notify_tx = tx.clone();
    let (permission_tx, permission_rx) = async_channel::unbounded::<Option<usize>>();
    let permission_state = state.clone();
    let permission_updates = tx.clone();
    Client
        .builder()
        .on_receive_notification(
            async move |notification: SessionNotification, _cx| {
                let mut s = notify_state.lock().unwrap();
                if s.session == notification.session_id.to_string() {
                    super::session::update(&mut s, notification.update);
                }
                drop(s);
                publish(&notify_state, &notify_tx);
                Ok(())
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .on_receive_request(
            async move |request: RequestPermissionRequest,
                        responder: Responder<RequestPermissionResponse>,
                        _cx| {
                {
                    let mut s = permission_state.lock().unwrap();
                    s.question = Some(Question {
                        id: QuestionId(0),
                        title: "Agent permission".into(),
                        body: request.tool_call.fields.title.clone().unwrap_or_default(),
                        choices: request.options.iter().map(|o| o.name.clone()).collect(),
                        free_text: false,
                        multiple: false,
                        secret: false,
                    });
                }
                publish(&permission_state, &permission_updates);
                let selected = permission_rx.recv().await.ok().flatten();
                let outcome = selected
                    .and_then(|ix| request.options.get(ix))
                    .map(|o| {
                        RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(
                            o.option_id.clone(),
                        ))
                    })
                    .unwrap_or(RequestPermissionOutcome::Cancelled);
                permission_state.lock().unwrap().question = None;
                publish(&permission_state, &permission_updates);
                responder.respond(RequestPermissionResponse::new(outcome))
            },
            agent_client_protocol::on_receive_request!(),
        )
        .connect_with(
            transport,
            move |connection: ConnectionTo<Agent>| async move {
                let init = connection
                    .send_request(InitializeRequest::new(ProtocolVersion::V1))
                    .block_task()
                    .await?;
                let cwd = std::env::current_dir().map_err(Error::into_internal_error)?;
                let created = connection
                    .send_request(NewSessionRequest::new(cwd.clone()))
                    .block_task()
                    .await?;
                let mut id = created.session_id;
                {
                    let mut s = state.lock().unwrap();
                    s.session = id.to_string();
                    s.ready = true;
                    s.activity = "Connected to Goose".into();
                }
                publish(&state, &tx);
                while let Ok(command) = rx.recv().await {
                    match command {
                        Request::Quit => break,
                        Request::Pick(_, choice) => {
                            let _ = permission_tx
                                .send(choice.and_then(|c| c.items.first().copied()))
                                .await;
                        }
                        Request::Stop => {
                            if state.lock().unwrap().question.is_some() {
                                let _ = permission_tx.send(None).await;
                            }
                            connection.send_notification(CancelNotification::new(id.clone()))?;
                        }
                        Request::Send(text) => {
                            if state.lock().unwrap().busy {
                                continue;
                            }
                            {
                                let mut s = state.lock().unwrap();
                                s.busy = true;
                                let row_id = format!("user-{}", s.rows.len());
                                s.rows.push(super::Row {
                                    id: row_id,
                                    kind: super::RowKind::User,
                                    text: text.clone(),
                                });
                            }
                            publish(&state, &tx);
                            let future = connection
                                .send_request(PromptRequest::new(id.clone(), vec![text.into()]));
                            let state = state.clone();
                            let tx = tx.clone();
                            tokio::spawn(async move {
                                let result = future.block_task().await;
                                {
                                    let mut s = state.lock().unwrap();
                                    s.busy = false;
                                    s.activity = "Idle".into();
                                    match result {
                                        Err(e) => s.notices.push(e.to_string()),
                                        Ok(response)
                                            if response.stop_reason == StopReason::Cancelled =>
                                        {
                                            let row_id = format!("stopped-{}", s.rows.len());
                                            s.rows.push(super::Row {
                                                id: row_id,
                                                text: String::new(),
                                                kind: super::RowKind::Stopped { replied: true },
                                            });
                                        }
                                        _ => {}
                                    }
                                }
                                publish(&state, &tx);
                            });
                        }
                        Request::New | Request::Switch(_) if state.lock().unwrap().busy => {}
                        Request::New => {
                            let response = connection
                                .send_request(NewSessionRequest::new(cwd.clone()))
                                .block_task()
                                .await?;
                            id = response.session_id;
                            *state.lock().unwrap() = Presentation {
                                session: id.to_string(),
                                ready: true,
                                ..Default::default()
                            };
                            publish(&state, &tx);
                        }
                        Request::Switch(session) if init.agent_capabilities.load_session => {
                            id = SessionId::new(session);
                            *state.lock().unwrap() = Presentation {
                                session: id.to_string(),
                                ..Default::default()
                            };
                            connection
                                .send_request(LoadSessionRequest::new(id.clone(), cwd.clone()))
                                .block_task()
                                .await?;
                            state.lock().unwrap().ready = true;
                            publish(&state, &tx);
                        }
                        _ => {
                            state
                                .lock()
                                .unwrap()
                                .notices
                                .push("This operation is not available on this backend yet".into());
                            publish(&state, &tx);
                        }
                    }
                }
                Ok(())
            },
        )
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // Run explicitly against `just agent`; never calls a model.
    #[tokio::test]
    #[ignore = "requires a running Goose server and GOOSE_SERVER__SECRET_KEY"]
    async fn goose_initialize() {
        let key = std::env::var("GOOSE_SERVER__SECRET_KEY").unwrap();
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert("X-Secret-Key", key.parse().unwrap());
        let http = reqwest::Client::builder()
            .default_headers(headers)
            .build()
            .unwrap();
        let transport =
            HttpClient::with_endpoint_and_client("http://127.0.0.1:3284/acp", http).unwrap();
        Client
            .builder()
            .connect_with(transport, |connection: ConnectionTo<Agent>| async move {
                let response = connection
                    .send_request(InitializeRequest::new(ProtocolVersion::V1))
                    .block_task()
                    .await?;
                assert!(response.agent_info.is_some());
                Ok(())
            })
            .await
            .unwrap();
    }
}
