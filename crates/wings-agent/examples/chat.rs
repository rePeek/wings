use base64::{Engine, engine::general_purpose::STANDARD};
use std::path::Path;
use wings_agent::{
    AgentClient, AgentError, Content, Image, Launch, ModelConfig, StopReason, Submission,
    TurnOutcome,
};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1).peekable();
    let image = if args.peek().is_some_and(|arg| arg == "--image") {
        args.next();
        let path = args.next().ok_or("--image requires a file path")?;
        Some(image_attachment(Path::new(&path))?)
    } else {
        None
    };
    let text = args
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(" ");
    let text = if !text.is_empty() {
        text
    } else if image.is_some() {
        "Describe the attached image in one sentence.".to_owned()
    } else {
        "Say hello in one sentence.".to_owned()
    };
    let model = ModelConfig {
        provider_id: std::env::var("GOOSE_PROVIDER").unwrap_or_default(),
        model_id: std::env::var("GOOSE_MODEL").unwrap_or_default(),
        thinking_effort: std::env::var("GOOSE_THINKING_EFFORT").ok(),
    };
    let client = AgentClient::start_with(Launch {
        goose_root: std::env::var_os("GOOSE_PATH_ROOT").map(Into::into),
        working_dir: std::env::current_dir().ok(),
    })?;
    let agent = if model.is_empty() {
        client.create().await?
    } else {
        client.create_with(model).await?
    };
    let turn = match image {
        Some(attachment) => {
            let mut submission = Submission::from(text);
            submission.attachments.push(attachment);
            agent.submit(submission).await?
        }
        None => agent.submit(text).await?,
    };
    let outcome = turn.result().await?;

    let messages = agent.transcript().messages();
    for message in messages.iter() {
        let role = match message.role {
            wings_agent::Role::User => "you",
            wings_agent::Role::Assistant => "agent",
        };
        println!("{role}: {}", message.text());
    }
    client.shutdown().await?;
    match outcome {
        TurnOutcome::Rejected(rejection) => Err(rejection.error.into()),
        TurnOutcome::Failed(error) => Err(error.into()),
        TurnOutcome::Interrupted => {
            Err(AgentError::new("the turn was interrupted; the result is unknown").into())
        }
        TurnOutcome::Completed(StopReason::EndTurn) | TurnOutcome::Cancelled => Ok(()),
        TurnOutcome::Completed(reason) => {
            Err(AgentError::new(format!("the backend stopped: {reason:?}")).into())
        }
    }
}

fn image_attachment(path: &Path) -> Result<Content, Box<dyn std::error::Error>> {
    let mime = match path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("gif") => "image/gif",
        _ => return Err("expected a PNG, JPEG, WebP, or GIF image".into()),
    };
    let bytes = std::fs::read(path)?;
    Ok(Content::Image(Image {
        data: STANDARD.encode(bytes),
        mime_type: mime.to_owned(),
        uri: None,
    }))
}
