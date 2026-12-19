use crate::chat::Chat;
use crate::chat::runner::{DispatchItem, RunnerEvent, run_session};
use crate::chat::session::{SessionCommand, SessionKind};
use crate::chat::testing::{BackendEvent, Command, SessionEvent, TestClient};
use agent_client_protocol::v1::schema::{
    AgentCapabilities, ContentBlock, ContentChunk, McpServer, SessionCapabilities,
    SessionConfigOptionValue, SessionId, SessionNotification, SessionResumeCapabilities,
    SessionUpdate,
};
use std::path::PathBuf;

#[gpui_kit::test]
async fn capabilities_and_create_session_use_options(_cx: &mut gpui_kit::TestAppContext) {
    let executor = _cx.background_executor.clone();
    let backend = TestClient::start(executor.clone());
    let caps = backend.client().connection().await.unwrap().capabilities();
    assert!(caps.prompt_capabilities.image);
    assert!(backend.commands().is_empty());

    let working_dir = PathBuf::from("/tmp/wings-project");
    let server: McpServer = serde_json::from_value(serde_json::json!({
        "name": "tools", "command": "/bin/tools", "args": [], "env": []
    }))
    .unwrap();
    let client = backend.client().clone();
    let dir = working_dir.clone();
    let servers = vec![server.clone()];
    let created = executor
        .clone()
        .spawn(async move { Chat::create_setup(&client, dir, servers).await });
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
    backend.client().shutdown().await;
}

#[gpui_kit::test]
async fn open_session_loads_and_collects_replay(_cx: &mut gpui_kit::TestAppContext) {
    let executor = _cx.background_executor.clone();
    let backend = TestClient::start(executor.clone());
    let client = backend.client().clone();
    let dir = std::env::current_dir().unwrap_or_else(|_| "/".into());
    let opened = executor
        .clone()
        .spawn(async move { Chat::open_setup(&client, SessionId::new("one"), dir).await });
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
    backend.client().shutdown().await;
}

#[gpui_kit::test]
async fn open_session_reports_missing_load_capability(_cx: &mut gpui_kit::TestAppContext) {
    let executor = _cx.background_executor.clone();
    let backend = TestClient::with_capabilities(executor.clone(), AgentCapabilities::new());
    let dir = std::env::current_dir().unwrap_or_else(|_| "/".into());
    let error = Chat::open_setup(backend.client(), SessionId::new("one"), dir)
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
    let reloaded =
        executor.clone().spawn({
            let cwd = cwd.clone();
            async move {
                Chat::reload_setup(&client, SessionId::new("one"), cwd, Vec::new(), false).await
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
    let reloaded =
        executor.clone().spawn({
            let cwd = cwd.clone();
            async move {
                Chat::reload_setup(&client, SessionId::new("two"), cwd, Vec::new(), false).await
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
    backend.client().shutdown().await;
    load_only.client().shutdown().await;
}

#[gpui_kit::test]
async fn reload_loads_history_when_an_answer_was_interrupted_and_resumes_without_load(
    _cx: &mut gpui_kit::TestAppContext,
) {
    let executor = _cx.background_executor.clone();
    let both = TestClient::start(executor.clone());
    let client = both.client().clone();
    let cwd = PathBuf::from("/tmp/wings-project");
    let reloaded = executor.clone().spawn({
        let cwd = cwd.clone();
        async move {
            Chat::reload_setup(
                &client,
                SessionId::new("interrupted"),
                cwd,
                Vec::new(),
                true,
            )
            .await
        }
    });
    let Command::Load { session, .. } = both.next().await else {
        panic!("expected load after an interrupted answer")
    };
    assert_eq!(session, SessionId::new("interrupted"));
    both.feed(BackendEvent::Session(SessionEvent::Update(Box::new(
        SessionNotification::new(
            session,
            SessionUpdate::AgentMessageChunk(ContentChunk::new("saved".into())),
        ),
    ))))
    .await;
    both.feed(BackendEvent::Session(SessionEvent::Loaded {
        id: SessionId::new("interrupted"),
        options: vec![],
    }))
    .await;
    let reloaded = reloaded.await.unwrap();
    assert_eq!(reloaded.kind, SessionKind::Loaded);
    assert_eq!(reloaded.replay.len(), 1);
    both.client().shutdown().await;

    let resume_only = TestClient::with_capabilities(
        executor.clone(),
        AgentCapabilities::new().session_capabilities(
            SessionCapabilities::new().resume(SessionResumeCapabilities::new()),
        ),
    );
    let client = resume_only.client().clone();
    let cwd = PathBuf::from("/tmp/wings-project");
    let reloaded = executor.clone().spawn({
        let cwd = cwd.clone();
        async move {
            Chat::reload_setup(
                &client,
                SessionId::new("resume-only"),
                cwd,
                Vec::new(),
                true,
            )
            .await
        }
    });
    let Command::Resume { session, .. } = resume_only.next().await else {
        panic!("expected resume fallback without load capability")
    };
    assert_eq!(session, SessionId::new("resume-only"));
    resume_only
        .feed(BackendEvent::Session(SessionEvent::Resumed {
            id: SessionId::new("resume-only"),
            options: vec![],
        }))
        .await;
    let reloaded = reloaded.await.unwrap();
    assert_eq!(reloaded.kind, SessionKind::Resumed);
    assert!(reloaded.replay.is_empty());
    resume_only.client().shutdown().await;
}

#[gpui_kit::test]
async fn unsupported_prompt_blocks_are_rejected_before_reaching_the_backend(
    _cx: &mut gpui_kit::TestAppContext,
) {
    let executor = _cx.background_executor.clone();
    use crate::chat::testing::prompt_text;
    let backend = TestClient::start(executor.clone());
    let client = backend.client().clone();
    let dir = std::env::current_dir().unwrap_or_else(|_| "/".into());
    let created = executor.clone().spawn(async move {
        Chat::create_setup(&client, dir, Vec::new())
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
    backend.client().shutdown().await;
}

#[gpui_kit::test]
async fn an_update_arriving_before_a_config_response_is_applied_first(
    _cx: &mut gpui_kit::TestAppContext,
) {
    let executor = _cx.background_executor.clone();
    let backend = TestClient::start(executor.clone());
    let client = backend.client().clone();
    let dir = std::env::current_dir().unwrap_or_else(|_| "/".into());
    let created = executor.clone().spawn({
        let client = client.clone();
        async move { Chat::create_setup(&client, dir, Vec::new()).await.unwrap() }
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
    let (commands, commands_rx) = async_channel::unbounded();
    let task = executor.clone().spawn(run_session(
        setup.connection,
        setup.session,
        commands_rx,
        events_tx,
    ));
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
    drop(task);
    backend.client().shutdown().await;
}
