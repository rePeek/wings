use crate::chat::options::AgentOptions;
use crate::chat::schema::{ContentBlock, StopReason};
use crate::chat::session::{TurnId, TurnOutcome, TurnResult};
use crate::chat::transcript::{Message, TranscriptChange, TranscriptSnapshot};
use crate::chat::{
    Agent, AgentClient, AgentSnapshot, AgentStatus, AgentUpdate, Launch, ModelConfig, Submission,
};

#[test]
fn the_public_api_needs_no_runtime() {
    let model = ModelConfig::new("openai", "gpt-5");
    assert_eq!(model.provider(), Some("openai"));
    assert_eq!(model.model(), Some("gpt-5"));
    assert!(!model.is_empty());
    assert!(ModelConfig::default().is_empty());

    let submission =
        Submission::text("hello").with_attachment(ContentBlock::from("context".to_owned()));
    assert_eq!(submission.input_text(), "hello");
    assert_eq!(submission.attachments.len(), 1);
    assert_eq!(Submission::from("hello").input_text(), "hello");
    assert_eq!(Submission::from("hello".to_owned()).input_text(), "hello");

    let status = AgentStatus::default();
    assert_eq!(status, AgentStatus::Idle);
    assert!(status.is_ready());
    assert!(!status.is_busy());

    let launch = Launch::default();
    assert!(launch.goose_root.is_none());
    let options = AgentOptions::default();
    assert!(options.working_dir.is_none());
    assert!(options.mcp_servers.is_empty());

    fn send<T: Send>() {}
    send::<Agent>();
    send::<AgentClient>();
    send::<AgentUpdate>();
    send::<TranscriptSnapshot>();
    send::<AgentSnapshot>();
    send::<TranscriptChange>();
    send::<Message>();
    send::<TurnId>();
    send::<TurnOutcome>();
    send::<TurnResult>();
}

#[tokio::test]
#[ignore = "spawns goose acp; needs a Goose that is already configured"]
async fn an_agent_runs_on_the_configuration_goose_already_has() {
    let client = AgentClient::start_with(Launch {
        goose_root: std::env::var_os("GOOSE_PATH_ROOT").map(Into::into),
        working_dir: std::env::current_dir().ok(),
    })
    .expect("the client starts");
    let agent = client.create().await.expect("an agent");
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(120),
        agent.submit("Reply with the single word: pong"),
    )
    .await
    .expect("the turn should finish")
    .expect("the turn completed");
    assert_eq!(result.outcome, TurnOutcome::Completed(StopReason::EndTurn));
    let snapshot = agent.snapshot();
    assert!(snapshot.model().provider().is_some());
    assert!(snapshot.model().model().is_some());
    assert_eq!(snapshot.status(), AgentStatus::Idle);
    assert!(!result.answer().trim().is_empty());
    client.shutdown().await.expect("the runtime stops");
}

#[tokio::test]
#[ignore = "spawns goose acp; requires GOOSE_PROVIDER and GOOSE_MODEL"]
async fn an_agent_runs_a_turn_on_a_real_goose() {
    let (Some(provider), Some(model)) = (
        std::env::var("GOOSE_PROVIDER").ok(),
        std::env::var("GOOSE_MODEL").ok(),
    ) else {
        return;
    };
    let client = AgentClient::start_with(Launch {
        goose_root: std::env::var_os("GOOSE_PATH_ROOT").map(Into::into),
        working_dir: std::env::current_dir().ok(),
    })
    .expect("the client starts");
    let agent = client
        .create_with(ModelConfig::new(provider, model))
        .await
        .expect("an agent");
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(120),
        agent.submit("Reply with the single word: pong".to_owned()),
    )
    .await
    .expect("the turn should finish")
    .expect("the turn completed");
    let _id: TurnId = result.id;
    assert_eq!(result.outcome, TurnOutcome::Completed(StopReason::EndTurn));
    assert_eq!(agent.snapshot().status(), AgentStatus::Idle);
    assert!(agent.snapshot().rejection().is_none());
    assert!(!result.answer().trim().is_empty());
    client.shutdown().await.expect("the runtime stops");
}

#[tokio::test]
#[ignore = "spawns goose acp; lists and resumes stored sessions"]
async fn the_client_lists_and_resumes_stored_sessions() {
    use crate::chat::schema::ListSessionsRequest;
    let client = AgentClient::start_with(Launch {
        goose_root: std::env::var_os("GOOSE_PATH_ROOT").map(Into::into),
        working_dir: std::env::current_dir().ok(),
    })
    .expect("the client starts");
    let capabilities = client
        .capabilities()
        .await
        .expect("the backend initializes");
    let listed = client.list_sessions(ListSessionsRequest::new());
    if capabilities.session_capabilities.list.is_none() {
        assert!(listed.await.is_err());
        client.shutdown().await.expect("the runtime stops");
        return;
    }
    let page = tokio::time::timeout(std::time::Duration::from_secs(60), listed)
        .await
        .expect("a listing answer")
        .expect("the backend lists sessions");
    for session in page
        .sessions
        .into_iter()
        .take(usize::from(capabilities.load_session))
    {
        let agent = client
            .open(session.session_id.clone())
            .await
            .expect("stored session");
        assert_eq!(agent.session_id(), &session.session_id);
        agent.close().await.expect("the local session is released");
    }
    client.shutdown().await.expect("the runtime stops");
}

#[tokio::test(flavor = "multi_thread")]
async fn managed_client_shutdown_does_not_deadlock() {
    use crate::chat::client::Connect;
    use std::sync::Arc;
    use std::time::Duration;

    let connect: Connect = Arc::new(|| Box::pin(async { Err("unused".to_owned()) }));
    let client = AgentClient::start_with_connect(connect).expect("managed client");
    tokio::time::timeout(Duration::from_secs(5), client.shutdown())
        .await
        .expect("shutdown deadlocked")
        .expect("shutdown succeeds");
}
