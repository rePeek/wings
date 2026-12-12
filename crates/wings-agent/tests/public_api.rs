//! The crate as a consumer sees it: only `pub` items, no `testing` feature, no
//! GPUI. The turn-level test spawns the real agent and is ignored like the
//! crate's own integration tests.

use wings_agent::{
    Agent, AgentClient, AgentEvent, AgentSnapshot, AgentStatus, Launch, Message, ModelConfig,
    Prompt, TranscriptChange,
};

#[test]
fn the_public_api_needs_no_runtime() {
    let model = ModelConfig::new("openai", "gpt-5");
    assert_eq!(model.provider(), Some("openai"));
    assert_eq!(model.model(), Some("gpt-5"));
    assert!(!model.is_empty());
    assert!(ModelConfig::default().is_empty());

    let prompt = Prompt::text("hello");
    assert_eq!(prompt.text_content(), "hello");

    let status = AgentStatus::default();
    assert_eq!(status, AgentStatus::Ready);
    assert!(status.is_ready());
    assert!(!status.is_busy());

    // A launch configuration is a value; nothing is started by making one.
    let launch = Launch::default();
    assert!(launch.goose_root.is_none());

    // The types a view stores are nameable and `Send` without the framework.
    fn send<T: Send>() {}
    send::<Agent>();
    send::<AgentClient>();
    send::<AgentEvent>();
    send::<AgentSnapshot>();
    send::<TranscriptChange>();
    send::<Message>();
}

/// The acceptance program: an agent, a model, a prompt, a turn — no window.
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
    let mut events = agent.subscribe();

    agent
        .prompt(Prompt::text("Reply with the single word: pong"))
        .await
        .expect("the prompt is accepted");

    loop {
        let event = tokio::time::timeout(std::time::Duration::from_secs(120), events.recv())
            .await
            .expect("the turn should finish")
            .expect("the agent is alive");
        if let AgentEvent::TurnFinished(outcome) = event {
            assert!(!outcome.is_failure(), "the turn failed: {outcome:?}");
            break;
        }
    }

    let snapshot = agent.snapshot();
    assert_eq!(snapshot.status(), AgentStatus::Idle);
    assert!(snapshot.rejection().is_none(), "the prompt was delivered");
    let reply = snapshot
        .messages()
        .iter()
        .filter(|message| message.role == wings_agent::Role::Assistant)
        .map(|message| message.text())
        .collect::<String>();
    assert!(!reply.trim().is_empty(), "the agent answered: {reply:?}");

    client.shutdown().await.expect("the runtime stops");
}
