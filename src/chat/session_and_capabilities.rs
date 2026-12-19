use crate::chat::options::AgentOptions;
use crate::chat::schema::{
    ContentBlock, ListSessionsRequest, McpServer, SessionConfigId, SessionConfigOptionValue,
    SessionId, SessionInfo, StopReason,
};
use crate::chat::session::TurnOutcome;
use crate::chat::testing::{BackendEvent, Command, ConnectionEvent, SessionEvent, TestClient};
use crate::chat::{AgentStatus, Submission};
use agent_client_protocol::v1::schema::{
    AgentCapabilities, PromptResponse, StopReason as AcpStopReason,
};
use serde_json::json;
use std::path::PathBuf;

fn block(value: serde_json::Value) -> ContentBlock {
    serde_json::from_value(value).expect("valid content block")
}

fn option(value: serde_json::Value) -> crate::chat::schema::SessionConfigOption {
    serde_json::from_value(value).expect("valid config option")
}

#[tokio::test]
async fn capabilities_are_published_without_a_session_and_cleared_on_disconnect() {
    let backend = TestClient::start();
    let first = backend.create().await;
    let caps = backend.client().capabilities().await.unwrap();
    assert!(caps.prompt_capabilities.image);
    assert_eq!(first.snapshot().capabilities(), Some(&caps));
    let second = backend.create().await;
    assert_eq!(second.snapshot().capabilities(), Some(&caps));
    assert!(backend.commands().is_empty());

    backend
        .feed(BackendEvent::Connection(ConnectionEvent::Disconnected))
        .await;
    backend
        .wait(&first, |update| update.agent.capabilities().is_none())
        .await;
    let reconnected = backend.client().capabilities().await.unwrap();
    assert_eq!(second.snapshot().capabilities(), Some(&reconnected));
    backend.client().shutdown().await.unwrap();
    assert!(second.snapshot().capabilities().is_none());
}

#[tokio::test]
async fn unsupported_prompt_blocks_are_rejected_without_reaching_the_backend() {
    let backend = TestClient::with_capabilities(AgentCapabilities::new());
    let agent = backend.create().await;
    let image = block(json!({
        "type": "image", "data": "aW1hZ2U=", "mimeType": "image/png"
    }));
    let audio = block(json!({
        "type": "audio", "data": "YXVkaW8=", "mimeType": "audio/wav"
    }));
    let resource = block(json!({
        "type": "resource", "resource": {
            "uri": "file:///note", "text": "note", "mimeType": "text/plain"
        }
    }));
    for (kind, block) in [
        ("image", image),
        ("audio", audio),
        ("embedded resource", resource),
    ] {
        let submission = Submission::from("look at this").with_attachment(block);
        let result = agent.submit(submission.clone()).await.unwrap();
        assert!(result.messages.is_empty());
        assert!(result.answer().is_empty());
        let TurnOutcome::Rejected(rejection) = result.outcome else {
            panic!("{kind} should be rejected")
        };
        assert_eq!(rejection.submission, submission);
        assert!(rejection.error.message().contains(kind));
        assert_eq!(agent.snapshot().rejection(), Some(&rejection));
        assert_eq!(agent.status(), AgentStatus::Idle);
        assert!(backend.commands().is_empty());
    }
}

#[tokio::test]
async fn turn_result_carries_only_its_own_answer_and_filters_tool_and_thinking() {
    let backend = TestClient::start();
    let agent = backend.open_session("one").await;
    let submit = {
        let agent = agent.clone();
        tokio::spawn(async move { agent.submit("first").await })
    };
    let Command::Prompt { session, content } = backend.next().await else {
        panic!("expected prompt")
    };
    assert_eq!(session, SessionId::new("one"));
    assert_eq!(content, vec![ContentBlock::from("first".to_owned())]);
    let update = |update: crate::chat::schema::SessionUpdate| {
        BackendEvent::Session(SessionEvent::Update(Box::new(
            crate::chat::schema::SessionNotification::new(session.clone(), update),
        )))
    };
    backend
        .feed(update(
            crate::chat::schema::SessionUpdate::AgentThoughtChunk(
                crate::chat::schema::ContentChunk::new("hidden".into()),
            ),
        ))
        .await;
    backend
        .feed(update(
            crate::chat::schema::SessionUpdate::AgentMessageChunk(
                crate::chat::schema::ContentChunk::new("visible".into()),
            ),
        ))
        .await;
    backend.stream_then_finish(
        &[" answer"],
        Ok(PromptResponse::new(AcpStopReason::EndTurn)),
    );
    let result = submit.await.unwrap().unwrap();
    assert_eq!(result.outcome, TurnOutcome::Completed(StopReason::EndTurn));
    assert_eq!(result.answer(), "visible answer");
    assert!(
        result
            .messages
            .iter()
            .any(|message| message.role == crate::chat::Role::Assistant)
    );

    let agent2 = backend.open_session("two").await;
    assert_eq!(agent2.session_id(), &SessionId::new("two"));
    assert_ne!(agent.session_id(), agent2.session_id());
}

#[tokio::test]
async fn create_uses_options_and_independent_agents_return_independent_results() {
    let backend = TestClient::start();
    let working_dir = PathBuf::from("/tmp/wings-project");
    let server: McpServer = serde_json::from_value(json!({
        "name": "tools", "command": "/bin/tools", "args": [], "env": []
    }))
    .unwrap();
    let client = backend.client().clone();
    let options = AgentOptions {
        working_dir: Some(working_dir.clone()),
        mcp_servers: vec![server.clone()],
        ..Default::default()
    };
    let created = tokio::spawn(async move { client.create_with(options).await });
    let Command::New {
        working_dir: dir,
        mcp_servers,
    } = backend.next().await
    else {
        panic!("expected new session")
    };
    assert_eq!(dir, working_dir);
    assert_eq!(mcp_servers, vec![server]);
    backend
        .feed(BackendEvent::Session(SessionEvent::Created {
            id: SessionId::new("created"),
            options: vec![],
        }))
        .await;
    let created = created.await.unwrap().unwrap();
    assert_eq!(created.session_id(), &SessionId::new("created"));

    let image = block(json!({
        "type": "image", "data": "iVBORw0KGgo=", "mimeType": "image/png"
    }));
    let first = backend.open_session("first").await;
    let second = backend.open_session("second").await;
    let first_submit = {
        let first = first.clone();
        let attachment = image.clone();
        tokio::spawn(async move {
            first
                .submit(Submission::from("describe").with_attachment(attachment))
                .await
        })
    };
    let Command::Prompt { session, content } = backend.next().await else {
        panic!("prompt")
    };
    assert_eq!(session, SessionId::new("first"));
    assert_eq!(
        content,
        vec![ContentBlock::from("describe".to_owned()), image]
    );
    let second_submit = {
        let second = second.clone();
        tokio::spawn(async move { second.submit("hello").await })
    };
    assert!(
        matches!(backend.next().await, Command::Prompt { session, .. } if session == SessionId::new("second"))
    );
    backend.stream_then_finish(
        &["first answer"],
        Ok(PromptResponse::new(AcpStopReason::EndTurn)),
    );
    let first_result = first_submit.await.unwrap().unwrap();
    assert_eq!(first_result.answer(), "first answer");
    assert_eq!(second.status(), AgentStatus::Executing);
    backend.stream_then_finish(
        &["second answer"],
        Ok(PromptResponse::new(AcpStopReason::EndTurn)),
    );
    let second_result = second_submit.await.unwrap().unwrap();
    assert_eq!(second_result.answer(), "second answer");
    assert_ne!(first_result.id, second_result.id);
}

#[tokio::test]
async fn config_options_are_typed_and_reported_in_snapshots() {
    let backend = TestClient::start();
    let agent = backend
        .open_session_with(
            "cfg",
            vec![option(json!({
                "id": "model", "name": "Model", "type": "select", "currentValue": "a",
                "options": [
                    {"value": "a", "name": "A"},
                    {"value": "b", "name": "B"}
                ]
            }))],
        )
        .await;
    assert_eq!(
        agent.snapshot().config_options()[0].id,
        SessionConfigId::new("model")
    );
    let apply = {
        let agent = agent.clone();
        tokio::spawn(async move {
            agent
                .set_config_option(
                    SessionConfigId::new("model"),
                    SessionConfigOptionValue::value_id("b"),
                )
                .await
        })
    };
    let Command::SetConfigOption { session, id, value } = backend.next().await else {
        panic!("expected config option")
    };
    assert_eq!(session, SessionId::new("cfg"));
    assert_eq!(id, SessionConfigId::new("model"));
    assert_eq!(value, SessionConfigOptionValue::value_id("b"));
    backend
        .feed(BackendEvent::Session(SessionEvent::ConfigOptions {
            id: SessionId::new("cfg"),
            options: vec![option(json!({
                "id": "model", "name": "Model", "type": "select", "currentValue": "b",
                "options": [{"value": "a", "name": "A"}, {"value": "b", "name": "B"}]
            }))],
        }))
        .await;
    apply.await.unwrap().unwrap();
    backend
        .wait(&agent, |update| {
            matches!(
                update.agent.config_options()[0].kind,
                crate::chat::schema::SessionConfigKind::Select(_)
            )
        })
        .await;
}

#[tokio::test]
async fn listing_preserves_cursor_directory_and_failures() {
    let backend = TestClient::start();
    let directory = PathBuf::from("/tmp/wings-stored-project");
    let request = ListSessionsRequest::new().cwd(directory.clone());
    let client = backend.client().clone();
    let fetch_request = request.clone();
    let fetch = tokio::spawn(async move { client.list_sessions(fetch_request).await });
    assert_eq!(backend.next().await, Command::List(request.clone()));
    backend
        .feed(BackendEvent::Session(SessionEvent::Listed(
            crate::chat::schema::ListSessionsResponse::new(vec![SessionInfo::new(
                SessionId::new("one"),
                directory.clone(),
            )])
            .next_cursor(Some("page-2".to_owned())),
        )))
        .await;
    let page = fetch.await.unwrap().unwrap();
    assert_eq!(page.sessions.len(), 1);
    assert_eq!(page.next_cursor.as_deref(), Some("page-2"));

    let client = backend.client().clone();
    let request = request.cursor(page.next_cursor.clone());
    let fetch_request = request.clone();
    let fetch = tokio::spawn(async move { client.list_sessions(fetch_request).await });
    assert_eq!(backend.next().await, Command::List(request));
    backend
        .feed(BackendEvent::Session(SessionEvent::ListFailed {
            message: "listing down".into(),
        }))
        .await;
    assert!(fetch.await.unwrap().is_err());

    let caps = AgentCapabilities::new();
    let backend = TestClient::with_capabilities(caps);
    let request = ListSessionsRequest::new();
    assert!(backend.client().list_sessions(request).await.is_err());
    assert!(backend.commands().is_empty());
}

#[tokio::test]
async fn open_loads_with_directory_and_failure_reports_to_open() {
    let backend = TestClient::start();
    let client = backend.client().clone();
    let open = tokio::spawn(async move { client.open(SessionId::new("broken")).await });
    let Command::Load { session, .. } = backend.next().await else {
        panic!("expected load")
    };
    assert_eq!(session, SessionId::new("broken"));
    backend
        .feed(BackendEvent::Session(SessionEvent::LoadFailed {
            id: SessionId::new("broken"),
            message: "gone".into(),
        }))
        .await;
    let error = open.await.unwrap().expect_err("load failed");
    assert!(error.message().contains("gone"));

    let backend = TestClient::start();
    let agent = backend.open_session("loaded").await;
    assert_eq!(agent.session_id(), &SessionId::new("loaded"));
    assert_eq!(agent.status(), AgentStatus::Idle);
}

#[tokio::test]
async fn close_detaches_local_agent_and_reopen_starts_a_fresh_lifetime() {
    let backend = TestClient::start();
    let first = backend.open_session("shared").await;
    assert_eq!(first.session_id(), &SessionId::new("shared"));
    first.close().await.unwrap();
    assert_eq!(
        backend.next().await,
        Command::Close(SessionId::new("shared"))
    );
    assert_eq!(first.status(), AgentStatus::Closed);

    drop(first);
    let reopened = backend.open_session("shared").await;
    assert_eq!(reopened.session_id(), &SessionId::new("shared"));
    assert_eq!(reopened.status(), AgentStatus::Idle);
}

#[tokio::test]
async fn cancellation_and_backend_failure_settle_the_turn() {
    let backend = TestClient::start();
    let agent = backend.open_session("cancel").await;
    let submit = {
        let agent = agent.clone();
        tokio::spawn(async move { agent.submit("work").await })
    };
    assert!(matches!(backend.next().await, Command::Prompt { .. }));
    agent.cancel().await.unwrap();
    assert_eq!(
        backend.next().await,
        Command::Cancel(SessionId::new("cancel"))
    );
    backend
        .feed(BackendEvent::Session(SessionEvent::Finished {
            id: SessionId::new("cancel"),
            result: Ok(PromptResponse::new(AcpStopReason::Cancelled)),
        }))
        .await;
    let result = submit.await.unwrap().unwrap();
    assert_eq!(result.outcome, TurnOutcome::Cancelled);
    assert_eq!(agent.status(), AgentStatus::Idle);

    let agent = backend.open_session("failure").await;
    let submit = {
        let agent = agent.clone();
        tokio::spawn(async move { agent.submit("work").await })
    };
    assert!(matches!(backend.next().await, Command::Prompt { .. }));
    backend
        .feed(BackendEvent::Session(SessionEvent::Finished {
            id: SessionId::new("failure"),
            result: Err(agent_client_protocol::Error::internal_error()),
        }))
        .await;
    let result = submit.await.unwrap().unwrap();
    assert!(matches!(result.outcome, TurnOutcome::Failed(_)));
    assert_eq!(agent.status(), AgentStatus::Idle);
}

fn identified_chunk(text: &str, id: &str) -> agent_client_protocol::v1::schema::ContentChunk {
    use agent_client_protocol::v1::schema::{ContentChunk, MessageId};
    ContentChunk::new(text.to_owned().into()).message_id(MessageId::new(id))
}

fn notification(
    session: &SessionId,
    update: agent_client_protocol::v1::schema::SessionUpdate,
) -> BackendEvent {
    BackendEvent::Session(SessionEvent::Update(Box::new(
        agent_client_protocol::v1::schema::SessionNotification::new(session.clone(), update),
    )))
}

#[tokio::test]
async fn reconnect_resumes_without_losing_the_transcript_and_replays_mcp_servers() {
    use agent_client_protocol::v1::schema::SessionUpdate;

    let backend = TestClient::start();
    let working_dir = PathBuf::from("/tmp/wings-project");
    let server: McpServer = serde_json::from_value(json!({
        "name": "tools", "command": "/bin/tools", "args": [], "env": []
    }))
    .unwrap();
    let agent = backend
        .create_with(AgentOptions {
            working_dir: Some(working_dir.clone()),
            mcp_servers: vec![server.clone()],
            ..Default::default()
        })
        .await;

    let first = {
        let agent = agent.clone();
        tokio::spawn(async move { agent.submit("first").await })
    };
    let Command::Prompt { session, .. } = backend.next().await else {
        panic!("expected prompt")
    };
    backend
        .feed(notification(
            &session,
            SessionUpdate::AgentMessageChunk(identified_chunk("answer one", "a1")),
        ))
        .await;
    backend.stream_then_finish(&[], Ok(PromptResponse::new(AcpStopReason::EndTurn)));
    let result = first.await.unwrap().unwrap();
    assert_eq!(result.answer(), "answer one");

    backend
        .feed(BackendEvent::Connection(ConnectionEvent::Disconnected))
        .await;
    backend.wait_status(&agent, AgentStatus::Disconnected).await;

    let second = {
        let agent = agent.clone();
        tokio::spawn(async move { agent.submit("second").await })
    };
    let Command::Resume {
        session: resumed,
        working_dir: dir,
        mcp_servers,
    } = backend.next().await
    else {
        panic!("expected resume")
    };
    assert_eq!(resumed, session);
    assert_eq!(dir, working_dir);
    assert_eq!(mcp_servers, vec![server]);
    backend
        .feed(BackendEvent::Session(SessionEvent::Resumed {
            id: resumed,
            options: vec![],
        }))
        .await;
    let Command::Prompt {
        session: prompted, ..
    } = backend.next().await
    else {
        panic!("expected prompt after resume")
    };
    assert_eq!(prompted, session);
    backend
        .feed(notification(
            &session,
            SessionUpdate::AgentMessageChunk(identified_chunk("answer two", "a2")),
        ))
        .await;
    backend.stream_then_finish(&[], Ok(PromptResponse::new(AcpStopReason::EndTurn)));
    let result = second.await.unwrap().unwrap();
    assert_eq!(result.answer(), "answer two");

    let texts: Vec<_> = agent
        .current()
        .messages()
        .iter()
        .map(|message| message.text())
        .collect();
    assert_eq!(texts, ["first", "answer one", "second", "answer two"]);
}

#[tokio::test]
async fn load_fallback_replaces_local_history_with_the_replayed_transcript() {
    use agent_client_protocol::v1::schema::{AgentCapabilities, SessionUpdate};

    let backend = TestClient::with_capabilities(AgentCapabilities::new().load_session(true));
    let agent = backend.open_session("session").await;
    let first = {
        let agent = agent.clone();
        tokio::spawn(async move { agent.submit("first").await })
    };
    let Command::Prompt { session, .. } = backend.next().await else {
        panic!("expected prompt")
    };
    backend
        .feed(notification(
            &session,
            SessionUpdate::AgentMessageChunk(identified_chunk("answer one", "a1")),
        ))
        .await;
    backend.stream_then_finish(&[], Ok(PromptResponse::new(AcpStopReason::EndTurn)));
    first.await.unwrap().unwrap();

    backend
        .feed(BackendEvent::Connection(ConnectionEvent::Disconnected))
        .await;
    backend.wait_status(&agent, AgentStatus::Disconnected).await;

    let second = {
        let agent = agent.clone();
        tokio::spawn(async move { agent.submit("second").await })
    };
    let Command::Load {
        session: loaded,
        mcp_servers,
        ..
    } = backend.next().await
    else {
        panic!("expected load")
    };
    assert_eq!(loaded, session);
    assert!(mcp_servers.is_empty());
    backend
        .feed(notification(
            &session,
            SessionUpdate::UserMessageChunk(identified_chunk("first", "u1")),
        ))
        .await;
    backend
        .feed(notification(
            &session,
            SessionUpdate::AgentMessageChunk(identified_chunk("answer one", "a1")),
        ))
        .await;
    backend
        .feed(BackendEvent::Session(SessionEvent::Loaded {
            id: session.clone(),
            options: vec![],
        }))
        .await;
    let Command::Prompt { .. } = backend.next().await else {
        panic!("expected prompt after load")
    };
    backend
        .feed(notification(
            &session,
            SessionUpdate::AgentMessageChunk(identified_chunk("answer two", "a2")),
        ))
        .await;
    backend.stream_then_finish(&[], Ok(PromptResponse::new(AcpStopReason::EndTurn)));
    let result = second.await.unwrap().unwrap();
    assert_eq!(result.answer(), "answer two");

    let texts: Vec<_> = agent
        .current()
        .messages()
        .iter()
        .map(|message| message.text())
        .collect();
    assert_eq!(texts, ["first", "answer one", "second", "answer two"]);
}

#[tokio::test]
async fn a_rejected_config_option_is_reported_to_the_caller() {
    let backend = TestClient::start();
    let agent = backend
        .open_session_with(
            "cfg",
            vec![option(json!({
                "id": "model", "name": "Model", "type": "select", "currentValue": "a",
                "options": [
                    {"value": "a", "name": "A"},
                    {"value": "b", "name": "B"}
                ]
            }))],
        )
        .await;
    let apply = {
        let agent = agent.clone();
        tokio::spawn(async move {
            agent
                .set_config_option(
                    SessionConfigId::new("model"),
                    SessionConfigOptionValue::value_id("b"),
                )
                .await
        })
    };
    let Command::SetConfigOption { session, .. } = backend.next().await else {
        panic!("expected config option")
    };
    backend
        .feed(BackendEvent::Session(SessionEvent::ConfigFailed {
            id: session,
            message: "rejected".into(),
        }))
        .await;
    let error = apply.await.unwrap().expect_err("config rejected");
    assert!(error.message().contains("rejected"));
    assert_eq!(agent.status(), AgentStatus::Idle);
}

#[tokio::test]
async fn a_rejected_close_keeps_the_session_open() {
    let backend = TestClient::start();
    let agent = backend.open_session("close").await;
    backend.fail_next_close("busy");
    let error = agent.close().await.expect_err("close rejected");
    assert!(error.message().contains("busy"));
    assert_eq!(agent.status(), AgentStatus::Idle);
}
