use crate::chat::options::AgentOptions;
use crate::chat::runner::{DispatchItem, RunnerEvent, spawn_runner};
use crate::chat::schema::{
    AgentCapabilities, ContentBlock, ContentChunk, ListSessionsRequest, ListSessionsResponse,
    McpServer, SessionConfigOptionValue, SessionId, SessionInfo, SessionNotification,
    SessionUpdate,
};
use crate::chat::session::{SessionCommand, SessionKind};
use crate::chat::testing::{BackendEvent, Command, SessionEvent, TestClient};
use std::path::PathBuf;

#[gpui_kit::test]
async fn capabilities_and_create_session_use_options(_cx: &mut gpui_kit::TestAppContext) {
    let executor = _cx.background_executor.clone();
    let backend = TestClient::start(executor.clone());
    let caps = backend.client().capabilities().await.unwrap();
    assert!(caps.prompt_capabilities.image);
    assert!(backend.commands().is_empty());

    let working_dir = PathBuf::from("/tmp/wings-project");
    let server: McpServer = serde_json::from_value(serde_json::json!({
        "name": "tools", "command": "/bin/tools", "args": [], "env": []
    }))
    .unwrap();
    let client = backend.client().clone();
    let options = AgentOptions {
        working_dir: Some(working_dir.clone()),
        mcp_servers: vec![server.clone()],
        ..Default::default()
    };
    let created = executor
        .clone()
        .spawn(async move { client.create_session(options).await });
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
    let started = created.await.unwrap();
    assert_eq!(started.session.session_id(), &SessionId::new("created"));
    backend.client().shutdown().await.unwrap();
}

#[gpui_kit::test]
async fn open_session_loads_and_collects_replay(_cx: &mut gpui_kit::TestAppContext) {
    let executor = _cx.background_executor.clone();
    let backend = TestClient::start(executor.clone());
    let client = backend.client().clone();
    let opened = executor
        .clone()
        .spawn(async move { client.open_session(SessionId::new("one")).await });
    let Command::Load { session, .. } = backend.next().await else {
        panic!("expected load")
    };
    assert_eq!(session, SessionId::new("one"));
    backend
        .feed(BackendEvent::Session(SessionEvent::Update(Box::new(
            SessionNotification::new(
                session,
                SessionUpdate::AgentMessageChunk(ContentChunk::new("history".into())),
            ),
        ))))
        .await;
    backend
        .feed(BackendEvent::Session(SessionEvent::Loaded {
            id: SessionId::new("one"),
            options: vec![],
        }))
        .await;
    let reloaded = opened.await.unwrap();
    assert_eq!(reloaded.kind, SessionKind::Loaded);
    assert!(reloaded.replay.iter().any(|item| matches!(
        item,
        DispatchItem::Update(SessionUpdate::AgentMessageChunk(_))
    )));
    backend.client().shutdown().await.unwrap();
}

#[gpui_kit::test]
async fn open_session_reports_missing_load_capability(_cx: &mut gpui_kit::TestAppContext) {
    let executor = _cx.background_executor.clone();
    let backend = TestClient::with_capabilities(executor.clone(), AgentCapabilities::new());
    let error = backend
        .client()
        .open_session(SessionId::new("one"))
        .await
        .err()
        .expect("load is unavailable");
    assert!(error.message().contains("loading"), "{error}");
    assert!(backend.commands().is_empty());
}

#[gpui_kit::test]
async fn reload_prefers_resume_and_loads_with_replay_when_resume_is_missing(
    _cx: &mut gpui_kit::TestAppContext,
) {
    let executor = _cx.background_executor.clone();
    let backend = TestClient::start(executor.clone());
    let client = backend.client().clone();
    let cwd = PathBuf::from("/tmp/wings-project");
    let reloaded = executor.clone().spawn({
        let cwd = cwd.clone();
        async move {
            client
                .reload_session(SessionId::new("one"), cwd, Vec::new())
                .await
        }
    });
    let Command::Resume { session, .. } = backend.next().await else {
        panic!("expected resume")
    };
    assert_eq!(session, SessionId::new("one"));
    backend
        .feed(BackendEvent::Session(SessionEvent::Resumed {
            id: SessionId::new("one"),
            options: vec![],
        }))
        .await;
    let reloaded = reloaded.await.unwrap();
    assert_eq!(reloaded.kind, SessionKind::Resumed);
    assert!(reloaded.replay.is_empty());

    let load_only = TestClient::with_capabilities(
        executor.clone(),
        AgentCapabilities::new().load_session(true),
    );
    let client = load_only.client().clone();
    let cwd = PathBuf::from("/tmp/wings-project");
    let reloaded = executor.clone().spawn({
        let cwd = cwd.clone();
        async move {
            client
                .reload_session(SessionId::new("two"), cwd, Vec::new())
                .await
        }
    });
    let Command::Load { session, .. } = load_only.next().await else {
        panic!("expected load fallback")
    };
    assert_eq!(session, SessionId::new("two"));
    load_only
        .feed(BackendEvent::Session(SessionEvent::Update(Box::new(
            SessionNotification::new(
                session,
                SessionUpdate::AgentMessageChunk(ContentChunk::new("old".into())),
            ),
        ))))
        .await;
    load_only
        .feed(BackendEvent::Session(SessionEvent::Loaded {
            id: SessionId::new("two"),
            options: vec![],
        }))
        .await;
    let reloaded = reloaded.await.unwrap();
    assert_eq!(reloaded.kind, SessionKind::Loaded);
    assert_eq!(reloaded.replay.len(), 1);
    backend.client().shutdown().await.unwrap();
    load_only.client().shutdown().await.unwrap();
}

#[gpui_kit::test]
async fn listing_checks_capabilities_and_directory(_cx: &mut gpui_kit::TestAppContext) {
    let executor = _cx.background_executor.clone();
    let backend = TestClient::start(executor.clone());
    let relative = ListSessionsRequest::new().cwd(PathBuf::from("relative"));
    assert!(backend.client().list_sessions(relative).await.is_err());
    assert!(backend.commands().is_empty());

    let client = backend.client().clone();
    let listed = executor
        .clone()
        .spawn(async move { client.list_sessions(ListSessionsRequest::new()).await });
    let Command::List(request) = backend.next().await else {
        panic!("expected list")
    };
    assert_eq!(request, ListSessionsRequest::new());
    let info = SessionInfo::new(SessionId::new("one"), PathBuf::from("/tmp/wings-project"));
    backend
        .feed(BackendEvent::Session(SessionEvent::Listed(
            ListSessionsResponse::new(vec![info.clone()]),
        )))
        .await;
    let response = listed.await.unwrap();
    assert_eq!(response.sessions, vec![info]);
    backend.client().shutdown().await.unwrap();

    let no_list = TestClient::with_capabilities(executor.clone(), AgentCapabilities::new());
    let error = no_list
        .client()
        .list_sessions(ListSessionsRequest::new())
        .await
        .expect_err("listing is unavailable");
    assert!(error.message().contains("listing"), "{error}");
}

#[gpui_kit::test]
async fn unsupported_prompt_blocks_are_rejected_before_reaching_the_backend(
    _cx: &mut gpui_kit::TestAppContext,
) {
    let executor = _cx.background_executor.clone();
    use crate::chat::testing::prompt_text;
    let backend = TestClient::start(executor.clone());
    let client = backend.client().clone();
    let created = executor.clone().spawn(async move {
        client
            .create_session(AgentOptions::default())
            .await
            .expect("session")
    });
    backend.create_request().await;
    backend
        .feed(BackendEvent::Session(SessionEvent::Created {
            id: SessionId::new("one"),
            options: vec![],
        }))
        .await;
    let started = created.await;
    assert_eq!(
        prompt_text(&[ContentBlock::from("hello".to_owned())]),
        "hello"
    );
    assert_eq!(started.session.session_id(), &SessionId::new("one"));
    backend.client().shutdown().await.unwrap();
}

#[gpui_kit::test]
async fn an_update_arriving_before_a_config_response_is_applied_first(
    _cx: &mut gpui_kit::TestAppContext,
) {
    let executor = _cx.background_executor.clone();
    let backend = TestClient::start(executor.clone());
    let client = backend.client().clone();
    let created = executor.clone().spawn({
        let client = client.clone();
        async move {
            client
                .create_session(AgentOptions::default())
                .await
                .unwrap()
        }
    });
    backend.create_request().await;
    backend
        .feed(BackendEvent::Session(SessionEvent::Created {
            id: SessionId::new("one"),
            options: vec![],
        }))
        .await;
    let setup = created.await;
    let (events_tx, events_rx) = async_channel::unbounded();
    let commands = spawn_runner(executor.clone(), setup.connection, setup.session, events_tx);
    commands
        .try_send(SessionCommand::SetConfigOption {
            config_id: "model".into(),
            value: SessionConfigOptionValue::value_id("next"),
        })
        .unwrap();
    let Command::SetConfigOption { .. } = backend.next().await else {
        panic!("expected a config request");
    };
    backend
        .feed(BackendEvent::Session(SessionEvent::Update(Box::new(
            SessionNotification::new(
                SessionId::new("one"),
                SessionUpdate::AgentMessageChunk(ContentChunk::new("before".into())),
            ),
        ))))
        .await;
    backend
        .feed(BackendEvent::Session(SessionEvent::ConfigOptions {
            id: SessionId::new("one"),
            options: vec![],
        }))
        .await;
    let RunnerEvent::Item(item) = events_rx.recv().await.unwrap() else {
        panic!("expected update")
    };
    assert!(matches!(
        *item,
        DispatchItem::Update(SessionUpdate::AgentMessageChunk(_))
    ));
    assert!(matches!(
        events_rx.recv().await.unwrap(),
        RunnerEvent::ConfigFinished(Ok(_))
    ));
    drop(commands);
    backend.client().shutdown().await.unwrap();
}
