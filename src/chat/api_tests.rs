use crate::acp::Acp;
use crate::chat::transcript::{Message, TranscriptChange};
use crate::chat::{AgentStatus, ModelConfig, Submission};
use agent_client_protocol::v1::schema::ContentBlock;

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

    fn send<T: Send>() {}
    send::<Acp>();
    send::<TranscriptChange>();
    send::<Message>();
}

#[gpui_kit::test]
async fn managed_client_shutdown_does_not_deadlock(_cx: &mut gpui_kit::TestAppContext) {
    use crate::acp::Connect;
    use std::sync::Arc;
    use std::time::Duration;

    let executor = _cx.background_executor.clone();
    let connect: Connect = Arc::new(|| Box::pin(async { Err("unused".to_owned()) }));
    let client = Acp::with_connect(executor.clone(), connect);
    crate::acp::timeout(&executor, Duration::from_secs(5), client.shutdown())
        .await
        .expect("shutdown deadlocked");
}
