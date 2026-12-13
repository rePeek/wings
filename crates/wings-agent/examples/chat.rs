//! A conversation with no window and no UI framework.
//!
//! ```sh
//! GOOSE_PATH_ROOT=... GOOSE_PROVIDER=... GOOSE_MODEL=... \
//!     cargo run -p wings-agent --example chat -- "hello"
//! ```

use wings_agent::{AgentClient, AgentEvent, Launch, ModelConfig, Submission};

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
    let mut events = agent.subscribe();

    agent.submit(Submission::text(text)).await?;
    while let Some(event) = events.recv().await {
        match event {
            AgentEvent::TurnFinished(_) => break,
            AgentEvent::Resync => {
                // Events were lost; the snapshot still tells whether the turn is over.
                if agent.status() == wings_agent::AgentStatus::Idle {
                    break;
                }
            }
            _ => {}
        }
    }

    // What the turn produced, as the agent published it.
    let snapshot = agent.snapshot();
    for message in snapshot.messages().iter() {
        let role = match message.role {
            wings_agent::Role::User => "you",
            wings_agent::Role::Assistant => "agent",
        };
        println!("{role}: {}", message.text());
    }
    if let Some(rejection) = snapshot.rejection() {
        eprintln!("the submission never left: {}", rejection.error);
        eprintln!("it is still yours: {}", rejection.submission.input_text());
    }

    client.shutdown().await?;
    Ok(())
}
