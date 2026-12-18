# wings-agent

`wings-agent` 是 Wings 的 ACP V1 客户端库。它负责与 ACP agent 通信、管理会话与 turn，并把状态投影成可订阅的快照；它不包含 UI，也不了解 Research / Workspace / DAG。

## 设计边界

- 公共 API 直接使用锁定的 `agent-client-protocol` SDK schema（`wings_agent::schema`），不再维护 `AgentId`、领域 `Content`、`SessionInfo`、`Command` 等平行类型。
- `Agent` 从创建成功起就永久绑定一个 `SessionId`，不存在“还没有会话的 agent”。
- `AgentClient` 是入口；`Agent`、`TurnResult` 是句柄/结果。actor 的 mailbox 与内部命令全部私有。
- 后端配置由 Goose 管理；Wings 不读取或修改凭据。

## 模块

| 文件 | 内容 |
| --- | --- |
| `src/acp.rs` | `Connection`（SDK `ConnectionTo<Agent>` + 进程任务）、初始化、权限请求与关闭 |
| `src/client.rs` | `AgentClient`、`Launch`、连接与 actor 运行时 |
| `src/agent.rs` | `Agent`、`AgentSnapshot`、`AgentStatus`、`TurnOutcome`/`TurnResult`、会话状态与 turn 结算 |
| `src/options.rs` | `ModelConfig` 与 `AgentOptions` |
| `src/submission.rs` | `Submission`：`input` + `attachments`，均为 `schema::ContentBlock` |
| `src/transcript.rs` | 本地 transcript、消息、按轮增量与快照 |
| `src/permission.rs` | 按会话隔离的权限队列、`PermissionView`（原始 ACP 请求）与 `PermissionId` |
| `src/update.rs` | `AgentUpdate` / `AgentChanges` |
| `src/testing.rs` | feature `testing` 下的假 ACP peer 与测试工具 |

## 公开 API

入口：

```rust
let client = AgentClient::start_with(Launch::default())?;

let agent = client.create().await?;                    // 跟随后端配置
let agent = client.create_with(options).await?;        // AgentOptions 或 ModelConfig
let agent = client.open(session_id).await?;            // 等待 session/load 完成
let page  = client.list_sessions(request).await?;      // schema::ListSessionsRequest -> Response
let caps  = client.capabilities().await?;              // schema::AgentCapabilities
client.shutdown().await?;
```

也可以一次性执行：`let result = client.execute("hello").await?;`，它创建临时 agent、执行一轮并返回 `TurnResult`，随后释放。

`Agent`：

```rust
agent.session_id();                    // &schema::SessionId，永不为 None
let result = agent.submit("hello").await?; // 等待并返回 TurnResult
result.answer();                       // 提取本轮 Assistant 正文（过滤 Thinking/Tool）
agent.cancel().await?;
agent.close().await?;                  // 进入 Closed，不能复用
agent.set_config_option(id, value).await?;
agent.resolve_permission(id, option).await?;
agent.watch();                         // AgentUpdate 流
```

`submit()` 在运行时内部确定本轮消息起点，并在结算时固定 `TurnResult.messages`；返回后不受历史加载或后续提交影响。忙碌时再次提交会返回错误，不会静默排队。

`AgentStatus`：`Loading`、`Idle`、`Configuring`、`Executing`、`Cancelling`、`Disconnected`、`Closed`。

## 生命周期

- **创建**：`create()` 发送 `session/new`，收到 `SessionId` 后构造 `Agent`；初始 `session/update` 在响应前按会话暂存，随后随会话发布。`ModelConfig` 非空字段随后通过 `session/set_config_option` 应用。
- **打开**：`open(session_id)` 对已加载会话返回句柄；对 `Disconnected` 触发 `session/load` 并等待完成；未知会话直接调用 `session/load`。
- **释放**：最后一个 `Agent` 句柄释放后，运行时移除会话状态、清理挂起请求，并在支持 `session/close` 时尽力调用。
- **关闭**：`Agent::close()` 要求空闲；成功后句柄进入 `Closed`，本地释放并发送 `session/close`（若支持）。
- **删除**：本 crate 不删除后端持久化的会话历史。

`AgentOptions` 允许每个会话指定独立 `working_dir` 与 `mcp_servers`（`Vec<schema::McpServer>`）；`open` 会沿用当前 runtime 的默认执行环境发送 `session/load`。

## 快照与更新

`AgentSnapshot` 包含状态、固定会话、模型信息、权限、配置选项与可用命令；`TranscriptSnapshot` 包含消息列表与按轮变化。每次状态改变递增 revision 并发布 `AgentUpdate`。`watch()` 订阅这些更新，`current()` 读取当前快照。
