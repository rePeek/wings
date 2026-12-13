//! A conversation with no window and no UI framework.
//!
//! ```sh
//! GOOSE_PATH_ROOT=... GOOSE_PROVIDER=... GOOSE_MODEL=... \
//!     cargo run -p wings-agent --example chat -- "hello"
//! ```

use wings_agent::{AgentClient, Launch, ModelConfig, Submission, TurnOutcome};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let text = std::env::args().skip(1).collect::<Vec<_>>().join(" ");
    let text = if text.is_empty() {
        "Say hello in one sentence.".to_owned()
    } else {
        text
    };

    let model = ModelConfig {
        provider_id: std::env::var("GOOSE_PROVIDER").unwrap_or_default(),
        model_id: std::env::var("GOOSE_MODEL").unwrap_or_default(),
        thinking_effort: None,
    };
    let client = AgentClient::start_with(Launch {
        goose_root: std::env::var_os("GOOSE_PATH_ROOT").map(Into::into),
        working_dir: std::env::current_dir().ok(),
    })?;
    let agent = client.create(model).await?;
    let turn = agent.submit(Submission::text(text)).await?;
    let outcome = turn.result().await?;

    // What the turn produced, as the agent published it.
    let snapshot = agent.snapshot();
    for message in snapshot.messages().iter() {
        let role = match message.role {
            wings_agent::Role::User => "you",
            wings_agent::Role::Assistant => "agent",
        };
        println!("{role}: {}", message.text());
    }
    match outcome {
        TurnOutcome::Rejected(rejection) => {
            eprintln!("the submission never left: {}", rejection.error);
            eprintln!("it is still yours: {}", rejection.submission.input_text());
        }
        TurnOutcome::Failed(error) => eprintln!("the prompt failed: {error}"),
        TurnOutcome::Interrupted => eprintln!("the turn was interrupted; the result is unknown"),
        TurnOutcome::Completed | TurnOutcome::Cancelled => {}
    }

    client.shutdown().await?;
    Ok(())
}
