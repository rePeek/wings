use wings_agent::{
    Agent, AgentClient, AgentSnapshot, AgentStatus, AgentUpdate, Launch, Message, ModelConfig,
    SessionQuery, StopReason, Submission, TranscriptChange, TranscriptSnapshot, Turn, TurnId,
    TurnOutcome,
};
#[test]
fn the_public_api_needs_no_runtime() {
    let model = ModelConfig::new("openai", "gpt-5");
    assert_eq!(model.provider(), Some("openai"));
    assert_eq!(model.model(), Some("gpt-5"));
    assert!(!model.is_empty());
    assert!(ModelConfig::default().is_empty());

    let submission = Submission::text("hello");
    assert_eq!(submission.input_text(), "hello");

    let status = AgentStatus::default();
    assert_eq!(status, AgentStatus::Ready);
    assert!(status.is_ready());
    assert!(!status.is_busy());

    let launch = Launch::default();
    assert!(launch.goose_root.is_none());

    fn send<T: Send>() {}
    send::<Agent>();
    send::<AgentClient>();
    send::<AgentUpdate>();
    send::<TranscriptSnapshot>();
    send::<AgentSnapshot>();
    send::<TranscriptChange>();
    send::<Message>();
    send::<Turn>();
    send::<TurnId>();
    send::<TurnOutcome>();
}

#[tokio::test]
#[ignore = "spawns goose acp; needs a Goose that is already configured"]
async fn an_agent_runs_on_the_configuration_goose_already_has() {
    let client = AgentClient::start_with(Launch {
        goose_root: std::env::var_os("GOOSE_PATH_ROOT").map(Into::into),
        working_dir: std::env::current_dir().ok(),
    })
    .expect("the client starts");
    let agent = client
        .create(ModelConfig::default())
        .await
        .expect("an agent that takes the backend defaults");
    let turn: Turn = agent
        .submit(Submission::text("Reply with the single word: pong"))
        .await
        .expect("the submission is accepted");
    let outcome = tokio::time::timeout(std::time::Duration::from_secs(120), turn.result())
        .await
        .expect("the turn should finish")
        .expect("the runtime delivered the outcome");
    assert_eq!(outcome, TurnOutcome::Completed(StopReason::EndTurn));
    let snapshot = agent.snapshot();
    assert!(
        snapshot.model().provider().is_some(),
        "the session reports the provider Goose chose: {:?}",
        snapshot.model()
    );
    assert!(
        snapshot.model().model().is_some(),
        "the session reports the model Goose chose: {:?}",
        snapshot.model()
    );
    assert_eq!(snapshot.status(), AgentStatus::Idle);
    let reply = agent
        .transcript()
        .messages()
        .iter()
        .filter(|message| message.role == wings_agent::Role::Assistant)
        .map(|message| message.text())
        .collect::<String>();
    assert!(!reply.trim().is_empty(), "the agent answered: {reply:?}");
    client.shutdown().await.expect("the runtime stops");
}

#[tokio::test]
#[ignore = "spawns goose acp; requires GOOSE_PROVIDER and GOOSE_MODEL"]
async fn an_agent_runs_a_turn_on_a_real_goose() {
    let (Some(provider), Some(model)) = (
        std::env::var("GOOSE_PROVIDER").ok(),
        std::env::var("GOOSE_MODEL").ok(),
    ) else {
        println!("skipped: GOOSE_PROVIDER and GOOSE_MODEL name no model");
        return;
    };

    let client = AgentClient::start_with(Launch {
        goose_root: std::env::var_os("GOOSE_PATH_ROOT").map(Into::into),
        working_dir: std::env::current_dir().ok(),
    })
    .expect("the client starts");
    let agent = client
        .create(ModelConfig::new(provider, model))
        .await
        .expect("an agent");
    let turn: Turn = agent
        .submit(Submission::text("Reply with the single word: pong"))
        .await
        .expect("the submission is accepted");
    let _id: TurnId = turn.id();
    let outcome = tokio::time::timeout(std::time::Duration::from_secs(120), turn.result())
        .await
        .expect("the turn should finish")
        .expect("the runtime delivered the outcome");
    assert_eq!(outcome, TurnOutcome::Completed(StopReason::EndTurn));

    let snapshot = agent.snapshot();
    assert_eq!(snapshot.status(), AgentStatus::Idle);
    assert!(
        snapshot.rejection().is_none(),
        "the submission was delivered"
    );
    let reply = agent
        .transcript()
        .messages()
        .iter()
        .filter(|message| message.role == wings_agent::Role::Assistant)
        .map(|message| message.text())
        .collect::<String>();
    assert!(!reply.trim().is_empty(), "the agent answered: {reply:?}");

    client.shutdown().await.expect("the runtime stops");
}

#[tokio::test]
#[ignore = "spawns goose acp; lists and resumes stored sessions"]
async fn the_client_lists_and_resumes_stored_sessions() {
    let client = AgentClient::start_with(Launch {
        goose_root: std::env::var_os("GOOSE_PATH_ROOT").map(Into::into),
        working_dir: std::env::current_dir().ok(),
    })
    .expect("the client starts");
    let capabilities = client
        .capabilities()
        .await
        .expect("the backend initializes");
    if !capabilities.sessions.list {
        assert!(
            client
                .list_sessions_page(SessionQuery::new())
                .await
                .is_err()
        );
        client.shutdown().await.expect("the runtime stops");
        return;
    }
    let page = tokio::time::timeout(
        std::time::Duration::from_secs(60),
        client.list_sessions_page(SessionQuery::new()),
    )
    .await
    .expect("a listing answer")
    .expect("the backend lists sessions");
    println!("sessions: {}", page.sessions.len());

    for session in page
        .sessions
        .iter()
        .take(usize::from(capabilities.load_session))
    {
        let agent = client
            .open(session.session_id.to_string())
            .await
            .expect("an agent for a stored session");
        let mut watch = agent.watch();
        while watch.borrow().agent.status() != AgentStatus::Idle {
            if tokio::time::timeout(std::time::Duration::from_secs(60), watch.changed())
                .await
                .is_err()
            {
                panic!("the session never loaded");
            }
        }
        assert_eq!(
            agent.snapshot().session_id(),
            Some(&session.session_id),
            "the loaded session is the one that was asked for"
        );
        agent.close().await.expect("the local session is released");
        assert!(agent.session_id().is_none());
    }

    client.shutdown().await.expect("the runtime stops");
}

#[tokio::test]
#[ignore = "spawns goose acp with the slash command discovery extension"]
async fn goose_discovers_commands_before_a_session_exists() {
    let client = AgentClient::start_with(Launch {
        goose_root: std::env::var_os("GOOSE_PATH_ROOT").map(Into::into),
        working_dir: std::env::current_dir().ok(),
    })
    .expect("the client starts");
    let agent = client
        .create(ModelConfig::default())
        .await
        .expect("an agent");
    let commands = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        client.list_available_commands(),
    )
    .await
    .expect("command discovery responds")
    .expect("Goose lists its available commands");
    assert!(!commands.is_empty(), "Goose should advertise commands");
    assert!(agent.snapshot().session_id().is_none());
    client.shutdown().await.expect("the runtime stops");
}
