#![cfg(feature = "testing")]

use agent_client_protocol::schema::v1::{
    AgentCapabilities, PromptResponse, SessionCapabilities as AcpSessionCapabilities,
    StopReason as AcpStopReason,
};
use std::{path::PathBuf, time::Duration};
use wings_agent::testing::{BackendEvent, Command, ConnectionEvent, SessionEvent, TestClient};
use wings_agent::{
    AgentOptions, AgentStatus, Audio, Content, Image, McpServerConfig, ModelConfig, Resource,
    ResourceKind, ResourceLink, SessionId, SessionInfo, SessionQuery, StopReason, Submission, Turn,
    TurnOutcome,
};

const DEADLINE: Duration = Duration::from_secs(5);

async fn result(turn: Turn) -> TurnOutcome {
    tokio::time::timeout(DEADLINE, turn.result())
        .await
        .unwrap()
        .unwrap()
        .outcome
}

#[tokio::test]
async fn capabilities_are_published_without_a_session_and_cleared_on_disconnect() {
    let backend = TestClient::start();
    let first = backend.create().await;
    assert!(first.snapshot().capabilities().is_none());
    let caps = backend.client().capabilities().await.unwrap();
    assert!(caps.prompt.image);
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
async fn unsupported_prompt_blocks_are_returned_intact_without_creating_a_session() {
    let backend = TestClient::with_capabilities(AgentCapabilities::new());
    let agent = backend.create().await;
    let cases = [
        (
            "image",
            Content::Image(Image {
                data: "aW1hZ2U=".into(),
                mime_type: "image/png".into(),
                uri: None,
            }),
        ),
        (
            "audio",
            Content::Audio(Audio {
                data: "YXVkaW8=".into(),
                mime_type: "audio/wav".into(),
            }),
        ),
        (
            "embedded resource",
            Content::Resource(Resource {
                resource: ResourceKind::Text {
                    text: "note".into(),
                    uri: "file:///note".into(),
                    mime_type: None,
                },
            }),
        ),
    ];
    for (kind, block) in cases {
        let submission = Submission {
            input: vec!["look at this".into()],
            attachments: vec![block],
        };
        let outcome = result(agent.submit(submission.clone()).await.unwrap()).await;
        let TurnOutcome::Rejected(rejection) = outcome else {
            panic!("{kind} should be rejected")
        };
        assert_eq!(rejection.submission, submission);
        assert!(rejection.error.message().contains(kind));
        assert_eq!(agent.snapshot().rejection(), Some(&rejection));
        assert_eq!(agent.status(), AgentStatus::Ready);
        assert!(backend.commands().is_empty());
    }

    let link = Content::ResourceLink(ResourceLink {
        name: "note".into(),
        uri: "file:///note".into(),
        description: None,
        mime_type: None,
        size: None,
        title: None,
    });
    let turn = agent
        .submit(Submission {
            input: vec![link.clone()],
            attachments: vec![],
        })
        .await
        .unwrap();
    backend.create_request().await;
    backend
        .feed(BackendEvent::Session(SessionEvent::Created {
            id: SessionId::new("linked"),
            options: vec![],
        }))
        .await;
    let Command::Prompt { content, .. } = backend.next().await else {
        panic!("expected the link prompt")
    };
    assert_eq!(content, vec![link]);
    backend.stream_then_finish(&["done"], Ok(PromptResponse::new(AcpStopReason::EndTurn)));
    assert_eq!(
        result(turn).await,
        TurnOutcome::Completed(StopReason::EndTurn)
    );
    assert!(
        backend
            .client()
            .list_sessions_page(SessionQuery::new())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn independent_agents_accept_multimodal_turns_and_return_independent_results() {
    let backend = TestClient::start();
    let image_agent = backend.open_session("image").await;
    let text_agent = backend.open_session("text").await;
    let image = Content::Image(Image {
        data: "iVBORw0KGgo=".into(),
        mime_type: "image/png".into(),
        uri: None,
    });
    let resource = Content::Resource(Resource {
        resource: ResourceKind::Text {
            text: "image context".into(),
            uri: "file:///context.txt".into(),
            mime_type: None,
        },
    });
    let image_turn = image_agent
        .submit(Submission {
            input: vec!["describe".into()],
            attachments: vec![image.clone(), resource.clone()],
        })
        .await
        .unwrap();
    assert_eq!(
        backend.next().await,
        Command::Prompt {
            session: SessionId::new("image"),
            content: vec!["describe".into(), image, resource],
        }
    );
    let text_turn = text_agent.submit(Submission::text("hello")).await.unwrap();
    assert_ne!(image_turn.id(), text_turn.id());
    assert!(
        matches!(backend.next().await, Command::Prompt { session, .. } if session == SessionId::new("text"))
    );
    backend.stream_then_finish(
        &["image answer"],
        Ok(PromptResponse::new(AcpStopReason::EndTurn)),
    );
    assert_eq!(
        result(image_turn).await,
        TurnOutcome::Completed(StopReason::EndTurn)
    );
    assert_eq!(
        image_agent.transcript().messages()[1].text(),
        "image answer"
    );
    assert_eq!(text_agent.status(), AgentStatus::Executing);
    backend.stream_then_finish(
        &["text answer"],
        Ok(PromptResponse::new(AcpStopReason::EndTurn)),
    );
    assert_eq!(
        result(text_turn).await,
        TurnOutcome::Completed(StopReason::EndTurn)
    );
    assert_eq!(text_agent.transcript().messages()[1].text(), "text answer");
}

#[tokio::test]
async fn filtered_listing_preserves_cursors_and_the_directory_used_to_resume() {
    let backend = TestClient::start();
    let directory = std::env::temp_dir().join("wings-stored-project");
    let request = SessionQuery::new().cwd(directory.clone());
    let first = {
        let fetch = backend.client().list_sessions_page(request.clone());
        let answer = async {
            assert_eq!(backend.next().await, Command::ListPage(request.clone()));
            backend
                .feed(BackendEvent::Session(SessionEvent::ListedPage(
                    wings_agent::SessionPage {
                        sessions: vec![],
                        next_cursor: Some("opaque:page-2".to_owned()),
                    },
                )))
                .await;
        };
        let (page, ()) = tokio::time::timeout(DEADLINE, async { tokio::join!(fetch, answer) })
            .await
            .unwrap();
        page.unwrap()
    };
    assert_eq!(first.next_cursor.as_deref(), Some("opaque:page-2"));
    let request = request.cursor(first.next_cursor);
    let id = SessionId::new("stored-2");
    let info = SessionInfo::new(id.clone(), directory.clone());
    let fetch = backend.client().list_sessions_page(request.clone());
    let answer = async {
        assert_eq!(backend.next().await, Command::ListPage(request));
        backend
            .feed(BackendEvent::Session(SessionEvent::Listed {
                sessions: vec![info.clone()],
            }))
            .await;
    };
    let (page, ()) = tokio::time::timeout(DEADLINE, async { tokio::join!(fetch, answer) })
        .await
        .unwrap();
    assert_eq!(page.unwrap().sessions, vec![info]);

    let agent = backend.request_session("stored-2").await;
    assert_eq!(
        backend.next().await,
        Command::Load {
            id,
            working_dir: directory,
            mcp_servers: Vec::new(),
        }
    );
    assert!(
        agent.close().await.is_err(),
        "loading sessions may not be closed"
    );
    assert!(
        backend
            .client()
            .list_sessions_page(SessionQuery::new().cwd(PathBuf::from("relative")))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn close_releases_a_binding_without_deleting_the_session() {
    let backend = TestClient::start();
    let agent = backend.open_session("stored").await;
    let clone = agent.clone();
    let session = SessionId::new("stored");
    let turn = agent.submit(Submission::text("hello")).await.unwrap();
    assert!(matches!(backend.next().await, Command::Prompt { .. }));
    assert!(agent.close().await.is_err());
    backend.stream_then_finish(&["answer"], Ok(PromptResponse::new(AcpStopReason::EndTurn)));
    assert_eq!(
        result(turn).await,
        TurnOutcome::Completed(StopReason::EndTurn)
    );
    agent.close().await.unwrap();
    assert_eq!(backend.next().await, Command::Close(session));
    assert_eq!(clone.status(), AgentStatus::Ready);
    assert!(clone.session_id().is_none());
    assert!(clone.transcript().messages().is_empty());
    clone.close().await.unwrap();
    assert!(backend.commands().is_empty());

    let reopened = backend.open_session("stored").await;
    assert_ne!(reopened.id(), agent.id());
    let _new_turn = agent.submit(Submission::text("new session")).await.unwrap();
    assert!(matches!(backend.next().await, Command::New { .. }));
}

#[tokio::test]
async fn close_is_local_when_the_backend_cannot_close_sessions() {
    let backend = TestClient::with_capabilities(
        AgentCapabilities::new()
            .load_session(true)
            .session_capabilities(AcpSessionCapabilities::new()),
    );
    let agent = backend.open_session("stored").await;
    agent.close().await.unwrap();
    assert_eq!(agent.status(), AgentStatus::Ready);
    assert!(backend.commands().is_empty());
}

#[tokio::test]
async fn a_load_abandoned_by_its_last_handle_closes_the_backend_session() {
    let backend = TestClient::start();
    let agent = backend.request_session("abandoned").await;
    let id = SessionId::new("abandoned");
    assert!(matches!(backend.next().await, Command::Load { .. }));
    let (permission, mut reply) = wings_agent::testing::fixtures::permission("abandoned");
    backend
        .feed(BackendEvent::Permission(Box::new(permission)))
        .await;
    reply.assert_cancelled();
    assert!(agent.snapshot().permission().is_none());
    drop(agent);
    backend.create().await;
    let (permission, mut reply) = wings_agent::testing::fixtures::permission("abandoned");
    backend
        .feed(BackendEvent::Permission(Box::new(permission)))
        .await;
    reply.assert_cancelled();
    backend
        .feed(BackendEvent::Session(SessionEvent::Loaded {
            id: id.clone(),
            options: vec![],
        }))
        .await;
    assert_eq!(backend.next().await, Command::Close(id));

    let reopened = backend.open_session("abandoned").await;
    assert!(reopened.snapshot().permission().is_none());
    let (permission, mut reply) = wings_agent::testing::fixtures::permission("abandoned");
    backend
        .feed(BackendEvent::Permission(Box::new(permission)))
        .await;
    let active = reopened.snapshot().permission().cloned().unwrap();
    reopened
        .resolve_permission(active.id, Some("allow".into()))
        .await
        .unwrap();
    reply.assert_selected("allow");
}

#[tokio::test]
async fn shutdown_ends_a_pending_listing() {
    let backend = TestClient::start();
    let fetch = backend.client().list_sessions_page(SessionQuery::new());
    let shutdown = async {
        assert_eq!(backend.next().await, Command::List);
        backend.client().shutdown().await.unwrap();
    };
    let (page, ()) = tokio::time::timeout(DEADLINE, async { tokio::join!(fetch, shutdown) })
        .await
        .unwrap();
    assert!(page.is_err());
}

#[tokio::test]
async fn turn_results_and_observers_preserve_protocol_stop_reasons() {
    let backend = TestClient::start();
    let agent = backend.open_session("stop-reasons").await;
    for reason in [
        StopReason::EndTurn,
        StopReason::MaxTokens,
        StopReason::MaxTurnRequests,
        StopReason::Refusal,
        StopReason::Cancelled,
    ] {
        let turn = agent.submit(Submission::text("answer")).await.unwrap();
        assert!(matches!(backend.next().await, Command::Prompt { .. }));
        let acp_reason = match reason {
            StopReason::EndTurn => AcpStopReason::EndTurn,
            StopReason::MaxTokens => AcpStopReason::MaxTokens,
            StopReason::MaxTurnRequests => AcpStopReason::MaxTurnRequests,
            StopReason::Refusal => AcpStopReason::Refusal,
            StopReason::Cancelled => AcpStopReason::Cancelled,
        };
        backend.stream_then_finish(&[], Ok(PromptResponse::new(acp_reason)));
        let expected = if reason == StopReason::Cancelled {
            TurnOutcome::Cancelled
        } else {
            TurnOutcome::Completed(reason)
        };
        assert_eq!(result(turn).await, expected);
        assert_eq!(agent.snapshot().outcome(), Some(&expected));
        let mut watch = agent.watch();
        let observed = tokio::time::timeout(DEADLINE, async {
            loop {
                if let Some(outcome) = watch.borrow_and_update().agent.outcome().cloned()
                    && outcome == expected
                {
                    return outcome;
                }
                watch.changed().await.expect("the agent is alive");
            }
        })
        .await
        .unwrap();
        assert_eq!(observed, expected);
    }
}

#[tokio::test]
async fn execute_runs_one_turn_and_releases_the_agent() {
    let backend = TestClient::start();
    let execution = backend
        .client()
        .execute(Submission::text("ping").with_attachment("context"));
    let driver = async {
        match backend.next().await {
            Command::New { mcp_servers, .. } => assert!(mcp_servers.is_empty()),
            other => panic!("expected a new session, got {other:?}"),
        }
        backend
            .feed(BackendEvent::Session(SessionEvent::Created {
                id: SessionId::new("once"),
                options: Vec::new(),
            }))
            .await;
        let Command::Prompt { session, content } = backend.next().await else {
            panic!("expected a prompt");
        };
        assert_eq!(session, SessionId::new("once"));
        assert_eq!(
            content,
            vec![
                Content::Text("ping".into()),
                Content::Text("context".into())
            ]
        );
        backend.stream_then_finish(&["pong"], Ok(PromptResponse::new(AcpStopReason::EndTurn)));
        match backend.next().await {
            Command::Close(id) => assert_eq!(id, SessionId::new("once")),
            other => panic!("expected the one-shot agent to be released, got {other:?}"),
        }
    };
    let (result, ()) = tokio::time::timeout(DEADLINE, async { tokio::join!(execution, driver) })
        .await
        .unwrap();
    let result = result.unwrap();
    assert_eq!(result.outcome, TurnOutcome::Completed(StopReason::EndTurn));
    assert_eq!(result.answer(), "pong");
}

#[tokio::test]
async fn agent_options_supply_working_dir_and_mcp_when_creating_and_reloading() {
    let backend = TestClient::start();
    let options = AgentOptions {
        model: ModelConfig::default(),
        working_dir: Some(PathBuf::from("/tmp/research-workspace")),
        mcp_servers: vec![McpServerConfig::Stdio {
            name: "tools".into(),
            command: PathBuf::from("/bin/tools"),
            args: vec!["--workspace".into()],
            env: vec![("TOKEN".into(), "secret".into())],
        }],
    };
    let agent = backend.create_with(options.clone()).await;
    let first = agent
        .submit(Submission::text("start in the workspace"))
        .await
        .unwrap();
    match backend.next().await {
        Command::New {
            working_dir,
            mcp_servers,
        } => {
            assert_eq!(working_dir, options.working_dir.clone().unwrap());
            assert_eq!(mcp_servers, options.mcp_servers);
        }
        other => panic!("expected a new session, got {other:?}"),
    }
    backend
        .feed(BackendEvent::Session(SessionEvent::Created {
            id: SessionId::new("workspace"),
            options: Vec::new(),
        }))
        .await;
    assert!(matches!(backend.next().await, Command::Prompt { .. }));
    backend.stream_then_finish(
        &["started"],
        Ok(PromptResponse::new(AcpStopReason::EndTurn)),
    );
    assert_eq!(
        result(first).await,
        TurnOutcome::Completed(StopReason::EndTurn)
    );
    backend.wait_status(&agent, AgentStatus::Idle).await;

    backend
        .feed(BackendEvent::Connection(ConnectionEvent::Disconnected))
        .await;
    backend.wait_status(&agent, AgentStatus::Disconnected).await;
    let turn = agent
        .submit(Submission::text("resume in the workspace"))
        .await
        .unwrap();
    match backend.next().await {
        Command::Load {
            id,
            working_dir,
            mcp_servers,
        } => {
            assert_eq!(id, SessionId::new("workspace"));
            assert_eq!(working_dir, options.working_dir.clone().unwrap());
            assert_eq!(mcp_servers, options.mcp_servers);
        }
        other => panic!("expected a load request, got {other:?}"),
    }
    backend
        .feed(BackendEvent::Session(SessionEvent::Loaded {
            id: SessionId::new("workspace"),
            options: Vec::new(),
        }))
        .await;
    assert!(matches!(backend.next().await, Command::Prompt { .. }));
    backend.stream_then_finish(
        &["resumed"],
        Ok(PromptResponse::new(AcpStopReason::EndTurn)),
    );
    assert_eq!(
        result(turn).await,
        TurnOutcome::Completed(StopReason::EndTurn)
    );
}
