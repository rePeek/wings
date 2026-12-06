use futures::StreamExt;
use serde_json::json;
use wings_llm::{CompletionRequest, Error, Item, ModelConfig, Provider, StreamEvent};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{body_partial_json, header, method, path},
};

fn config(provider: Provider, root: &str) -> ModelConfig {
    ModelConfig::new(provider, "test-model")
        .with_api_key("fixture-key")
        .with_base_url(root)
}

#[test]
fn model_selection_and_secret_redaction() {
    for provider in [
        Provider::OpenAiChat,
        Provider::OpenAiResponses,
        Provider::Anthropic,
    ] {
        let config = config(provider, "http://localhost:1");
        assert!(!format!("{config:?}").contains("fixture-key"));
        let model = config.connect().unwrap();
        assert_eq!(model.provider(), provider);
        assert_eq!(model.id(), "test-model");
        assert!(!format!("{model:?}").contains("fixture-key"));
    }
    assert!(matches!(
        ModelConfig::new(Provider::OpenAiChat, " ").connect(),
        Err(Error::InvalidConfig(_))
    ));
}

#[tokio::test]
async fn completion_uses_selected_model_auth_and_endpoint() {
    let server = MockServer::start().await;
    Mock::given(method("POST")).and(path("/v1/chat/completions"))
        .and(header("authorization", "Bearer fixture-key"))
        .and(body_partial_json(json!({"model":"test-model","messages":[{"role":"user","content":"Hello"}]})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id":"reply", "object":"chat.completion", "created":1,"model":"test-model",
            "choices":[{"index":0,"message":{"role":"assistant","content":"Hello Wings"},"finish_reason":"stop"}],
            "usage":{"prompt_tokens":3,"completion_tokens":2,"total_tokens":5}
        }))).expect(1).mount(&server).await;
    let model = config(Provider::OpenAiChat, &format!("{}/v1", server.uri()))
        .connect()
        .unwrap();
    let response = model
        .complete(CompletionRequest::new("Hello"))
        .await
        .unwrap();
    assert_eq!(response.choice[0].as_text(), Some("Hello Wings"));
    assert_eq!(response.usage.total_tokens, Some(5));
}

#[tokio::test]
async fn streaming_yields_deltas_and_preserves_final_response() {
    let server = MockServer::start().await;
    let mut sse = String::new();
    for (text, finish) in [("Hello", None), (" Wings", None), ("", Some("stop"))] {
        let chunk = json!({"id":"stream", "object":"chat.completion.chunk", "created":1,"model":"test-model",
            "choices":[{"index":0,"delta":{"content":text},"finish_reason":finish}]});
        sse.push_str(&format!("data: {chunk}\n\n"));
    }
    sse.push_str("data: [DONE]\n\n");
    Mock::given(path("/v1/chat/completions"))
        .and(body_partial_json(json!({"stream":true})))
        .respond_with(ResponseTemplate::new(200).set_body_raw(sse, "text/event-stream"))
        .expect(1)
        .mount(&server)
        .await;
    let model = config(Provider::OpenAiChat, &format!("{}/v1", server.uri()))
        .connect()
        .unwrap();
    let mut stream = model.stream(CompletionRequest::new("Hello")).unwrap();
    let mut text = String::new();
    while let Some(item) = stream.next().await {
        if let Item::Event(StreamEvent::Text { text: delta, .. }) = item.unwrap() {
            text.push_str(&delta);
        }
    }
    assert_eq!(text, "Hello Wings");
    let response = stream.finish().await.unwrap();
    assert_eq!(response.choice[0].as_text(), Some("Hello Wings"));
}

#[tokio::test]
async fn http_failures_propagate_for_completion_and_stream() {
    let server = MockServer::start().await;
    Mock::given(method("POST")).respond_with(ResponseTemplate::new(401).set_body_json(json!({
        "error":{"message":"Invalid API key","type":"invalid_request_error","code":"invalid_api_key"}
    }))).expect(2).mount(&server).await;
    let model = config(Provider::OpenAiChat, &server.uri())
        .connect()
        .unwrap();
    assert!(matches!(
        model.complete(CompletionRequest::new("Hello")).await,
        Err(Error::Provider(_))
    ));
    let mut stream = model.stream(CompletionRequest::new("Hello")).unwrap();
    assert!(stream.next().await.unwrap().is_err());
    assert!(stream.next().await.is_none());
}

#[tokio::test]
async fn anthropic_and_responses_use_native_rig_protocols() {
    let server = MockServer::start().await;
    Mock::given(path("/v1/messages"))
        .and(header("x-api-key", "fixture-key"))
        .and(body_partial_json(
            json!({"model":"test-model", "max_tokens":64}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id":"msg_1","type":"message","role":"assistant","model":"test-model",
            "content":[{"type":"text","text":"Anthropic reply"}],
            "stop_reason":"end_turn","stop_sequence":null,
            "usage":{"input_tokens":3,"output_tokens":2}
        })))
        .expect(1)
        .mount(&server)
        .await;
    let model = config(Provider::Anthropic, &server.uri())
        .connect()
        .unwrap();
    let reply = model
        .complete(CompletionRequest::new("Hello").max_tokens(64))
        .await
        .unwrap();
    assert_eq!(reply.choice[0].as_text(), Some("Anthropic reply"));
    Mock::given(path("/v1/responses")).and(header("authorization", "Bearer fixture-key"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id":"resp_1","object":"response","created_at":1,"model":"test-model",
            "status":"completed","output":[{"type":"message","id":"msg_2","role":"assistant",
                "status":"completed","content":[{"type":"output_text","text":"Responses reply","annotations":[]}]}],
            "usage":{"input_tokens":3,"output_tokens":2,"total_tokens":5}
        }))).expect(1).mount(&server).await;
    let model = config(Provider::OpenAiResponses, &format!("{}/v1", server.uri()))
        .connect()
        .unwrap();
    let reply = model
        .complete(CompletionRequest::new("Hello"))
        .await
        .unwrap();
    assert_eq!(reply.choice[0].as_text(), Some("Responses reply"));
}
