# Wings 研究 Agent 路线图

依赖方向：Wings App（GPUI Kit、交互、Viewer、工具）→ wings-session / wings-llm → Rig。

Wings 拥有 Session、Conversation Tree、Entry / Message、Storage、Context、Workspace、工具、Skill 管理和研究策略。Rig 负责 LLM Provider、原生 Agent Loop 和 Tool Calling。wings-session 不依赖 wings-llm。

| 阶段 | 范围 |
| --- | --- |
| RIG-0 | 删除旧运行时、导入器、专用测试和依赖，保留原生 Session Viewer |
| RIG-1 | 接入 Rig：模型连接、选择、Completion、Streaming |
| RIG-2 | 基于 Session Tree 构建 Context，支持任意分支继续对话 |
| RIG-3 | 工具注册、Tool Calling、事件流、取消和并发执行 |
| RIG-4 | GPUI 输入框、实时对话、消息提交和分支切换 |
| RIG-5 | 应用层 Open、Read、Web Search、Web Fetch 工具 |
| RIG-6 | Skill、MCP、Subagent、Code Mode、Deep Research |

当前只有 Rig 一个内置 Agent，不引入 AgentBackend、多后端兼容层、rig-harness 或 Bevy ECS，不修改 Rig 原生 Agent Loop，不重写 Provider SDK，不修改 Session Tree 核心结构。

具体工具由应用创建、配置和注册，wings-llm 不实现工具。工具规模增长后再考虑 wings-tools。外部 Coding Agent 未来可通过 ACP / RPC 委派工具接入，不进入 wings-llm 内部执行层。Deep Research 延后。

## 当前进度

RIG-0 已完成。RIG-1 已在 `wings-llm` 接入 `rig-core 0.47.2`：显式模型选择、认证与 API root 配置、Completion、原生 Streaming。支持 OpenAI Chat / Responses 与 Anthropic；本地 HTTP/SSE mock 覆盖协议和错误传播。真实 Provider 连通性需使用自愿运行的示例验证，自动测试未调用真实模型。

RIG-2 及之后尚未实现；App 当前仍为 Session Viewer，不依赖模型执行层。
