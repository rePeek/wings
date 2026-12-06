//! Opt-in live request: cargo run -p wings-llm --example complete -- chat MODEL PROMPT
use futures::StreamExt;
use wings_llm::{CompletionRequest, Item, ModelConfig, Provider, StreamEvent};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let provider = match args.next().as_deref() {
        Some("chat") => Provider::OpenAiChat,
        Some("responses") => Provider::OpenAiResponses,
        Some("anthropic") => Provider::Anthropic,
        _ => return Err("usage: complete <chat|responses|anthropic> MODEL PROMPT".into()),
    };
    let id = args.next().ok_or("missing model")?;
    let prompt = args.next().ok_or("missing prompt")?;
    let model = ModelConfig::new(provider, id).connect()?;
    let mut stream = model.stream(CompletionRequest::new(prompt).max_tokens(1024))?;
    while let Some(item) = stream.next().await {
        if let Item::Event(StreamEvent::Text { text, .. }) = item? {
            use std::io::Write;
            print!("{text}");
            std::io::stdout().flush()?;
        }
    }
    let response = stream.finish().await?;
    println!("\nUsage: {:?}", response.usage);
    Ok(())
}
