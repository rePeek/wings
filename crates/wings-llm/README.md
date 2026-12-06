# wings-llm

Wings 的研究 Agent 执行层，直接依赖 `rig-core 0.47.2`。RIG-1 提供模型配置、单次 Completion 与 Streaming；尚未提供 Agent Loop、Session Context、工具或 UI 接入。

## 模型连接

支持 OpenAI Chat Completions、OpenAI Responses 和 Anthropic Messages。模型 ID 由调用者选择，不硬编码模型列表。OpenAI 兼容服务使用 Chat 协议和自定义 API root。`connect()` 只构建连接，不发起网络请求；请求需在 Tokio runtime 中执行。

```no_run
use wings_llm::{CompletionRequest, ModelConfig, Provider};

# async fn run() -> Result<(), wings_llm::Error> {
let model = ModelConfig::new(Provider::OpenAiChat, "gpt-4o")
    .connect()?;
let reply = model.complete(CompletionRequest::new("Hello").max_tokens(1024)).await?;
for part in reply.choice {
    if let Some(text) = part.as_text() { println!("{text}"); }
}
# Ok(())
# }
```

无显式 key 时，由 Rig 读取 `OPENAI_API_KEY` / `ANTHROPIC_API_KEY` 和相应的 `*_BASE_URL`。也可使用 `with_api_key` 与 `with_base_url` 显式配置；显式 key 不读取环境，显式 URL 覆盖环境 URL。API root 应包含服务所需前缀，例如 OpenAI 的 `https://api.openai.com/v1`。只将凭据发送给可信端点。配置不序列化凭据，Debug 使用 Rig 的 Secret 脱敏。

## Streaming

`model.stream(request)` 返回 Rig 原生 `CompletionStream`。使用 `futures::StreamExt::next` 读取 `Item<StreamEvent>`，包括文本、推理和工具调用内容，不将响应简化为字符串。读取结束后调用 `finish()` 获得含 usage、finish reason 和结构化内容的完整响应。中途调用 `finish()` 会继续消费剩余流；丢弃流才是取消。流打开后的错误保留原生 Rig `ProviderError`。

入口配置和 Completion 错误使用 `wings_llm::Error`；请求参数、响应与流直接复用 Rig 类型，不重新实现 Provider SDK。模型句柄可克隆，各次调用独立；本阶段不提供任务调度、重试策略或工具执行。

## 验证

`cargo test -p wings-llm` 使用本地 HTTP mock 验证协议、模型选择、认证、流式增量、最终响应及错误传播，不调用付费模型。

自愿运行真实请求（需要凭据，可能产生费用）：

```sh
cargo run -p wings-llm --example complete -- chat gpt-4o 'Hello'
```

首个参数可为 `chat`、`responses` 或 `anthropic`。自动测试不读取私人凭据、不执行此示例的真实请求。

## 后续边界

Wings 拥有 Session、Context、Workspace、工具、Viewer、Skill 管理和研究策略。应用创建、配置并注册具体工具；Rig 负责 Provider、原生 Agent Loop 和 Tool Calling。Rig 是 Wings 的依赖库，不是宿主。

随功能创建 `context.rs`、`message.rs`（RIG-2）、`agent.rs`、`event.rs`（RIG-3），不提前建立多 Agent Backend 抽象，也不引入 rig-harness。

开发顺序见 [Rig 路线图](../../docs/rig-roadmap.md)。
