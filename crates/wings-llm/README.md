# wings-llm

Wings 的研究 Agent 执行层。RIG-0 已移除旧运行时；当前 crate 不提供执行 API，也没有运行时依赖或 Linux x86_64 编译限制。Rig 尚未接入。

后续直接以 Rig 为实现基础，不设计多后端抽象：

- `agent.rs`：创建、执行 Rig Agent。
- `model.rs`：模型、Provider 与认证配置。
- `context.rs`：从 Wings Session Tree 构建历史上下文。
- `message.rs`：Wings 与 Rig 消息转换。
- `event.rs`：流式输出与工具执行事件。
- `error.rs`：统一错误处理。

这些模块随功能落地创建，不提前提供占位 API。

Wings 拥有 Session、Context、Workspace、具体工具、Viewer、Skill 管理与研究策略。应用创建、配置并注册工具；Rig 负责 Provider、原生 Agent Loop 和 Tool Calling。Rig 是 Wings 的依赖库，不是宿主。

开发顺序见 [Rig 路线图](../../docs/rig-roadmap.md)。
