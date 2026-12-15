# wings-agent

Wings 的 agent 能力层：一个不依赖 GPUI、不依赖应用数据目录的 crate，负责通过 ACP
与本机的 `goose acp` 进程对话，并把结果整理成应用程序可以直接使用的领域模型。

- 唯一的外部协议依赖是 `agent-client-protocol`（ACP SDK）。
- 公共 API 只有两个服务句柄：`AgentClient`（运行时、provider、会话查询）和
  `Agent`（turn、快照、会话配置、权限决策）。
- ACP 类型不出现在公共签名里；领域类型与 ACP 的转换集中在各模块的
  `from_acp` / `to_acp`。
- 库内部没有注释，行为由类型和测试表达；本文档描述结构与调用关系，不含行为规范。

本文档对应 `f36adfd` 之后的代码状态；行号会随重构漂移，函数名稳定。

## 1. 全景

三层，依赖单向向下：

| 层 | 模块 | 职责 |
| --- | --- | --- |
| 公共 API | `lib.rs` + `agent.rs` / `client.rs` 的公开部分 | 服务句柄与领域数据类型 |
| 运行时 | `client.rs` 的 actor、`agent.rs` 的 `AgentState` | 状态机、请求派发、结果归并 |
| 协议适配 | `acp.rs`、`session.rs`、`content.rs`、`transcript.rs` | ACP 调用、领域 ↔ ACP 转换 |

线程与通道：

```
应用线程（GUI / main）
  AgentClient ──ask(mailbox)──>            current()   : 读最新一次更新
  Agent      ──ask(mailbox)──>            snapshot()  : 读 Agent 状态
                             │            transcript(): 读对话快照
                             │            watch()     : 订阅 Arc<AgentUpdate>
                             ▼
wings-agent 线程（一个 OS 线程 + 一个多线程 Tokio runtime）
  runtime.block_on(AgentRuntime::run(mailbox))
    select! {
      ClientCommand ← mailbox        // 应用发来的命令
      Mail          ← inbox          // SDK 回调、连接事件
      closed(connection)             // 传输关闭
    }
    AgentRuntime { agents, sessions, loading, dirs, connection, ... }
      publish() → updates(watch<Arc<AgentUpdate>>) + settlement(oneshot)
                             │
                             ▼
  ConnectionTo<Agent> ── stdio ──→ goose acp
```

三个不变式的直接后果：所有状态只在那一根线程上被修改；所有跨线程传递都是通道；
协议 request id 从不越过 `acp.rs`。

## 2. 类型结构

### 2.1 服务句柄

| 类型 | 结构 | 说明 |
| --- | --- | --- |
| `AgentClient` | `inner: Arc<ClientInner>` | 可克隆。`ClientInner` 持 `commands`、`closed`、`providers`、`events`、runtime handle、线程句柄。`Drop` 时发一次 `Shutdown`。 |
| `Agent` | `id`、`updates: watch::Receiver<Arc<AgentUpdate>>`、`_lifetime: Arc<Lifetime>` | 可克隆。`current()` 返回最新一次发布的完整更新，`snapshot()` / `transcript()` 各取一半；写操作转成 `ClientCommand`。最后一个句柄被丢弃时 `Lifetime::drop` 发 `Release`。 |
| `Turn` | `id`、`outcome: oneshot::Receiver<TurnOutcome>`、`_lifetime: Arc<Lifetime>` | 单次消费。`result()` 只等结算，不读快照、不订阅事件。丢弃 `Turn` 不会取消 turn。 |

`AgentClient` 的公开面：`start` / `start_with`、`block_on`、provider 相关
（`provider_snapshot`、`watch_providers`、`refresh_providers`、`sign_in`、
`save_provider`、`remove_provider`、`set_default_model`、`load_default_model`）、
`subscribe`、`create`、`open`、`list_sessions`、`list_sessions_page`、
`capabilities`、`list_available_commands`、`shutdown`。

`Agent` 的公开面：`id`、`current`、`snapshot`、`transcript`、`status`、`session_id`、
`watch`、`submit`、`cancel`、`close`、`set_config_choice`、`show_error`、
`resolve_permission`。

### 2.2 状态与快照

```rust
pub enum AgentStatus {
    Ready,        // 对象存在，Goose 还没有会话
    Creating,     // 正在 session/new
    Loading,      // 正在 session/load
    Idle,         // 有会话、可发 prompt
    Configuring,  // 配置事务进行中
    Executing,    // turn 正在跑
    Cancelling,   // 已请求取消，等确认
    Disconnected, // 传输断了，会话 id 仍然保留
}

pub enum TurnOutcome {
    Completed(StopReason),       // 后端正常结束
    Cancelled,
    Rejected(SubmissionRejection), // 提交确定未发出
    Failed(AgentError),
    Interrupted,                 // 已发出但结果未知
}

pub struct SubmissionRejection { pub submission: Submission, pub error: AgentError }
```

`StopReason` 是后端 stop reason 的领域映射：`EndTurn`、`MaxTokens`、
`MaxTurnRequests`、`Refusal`、`Cancelled`。`Completed(_)` 只表示协议正常结束，
不代表业务成功。

`AgentSnapshot` 字段私有，全部通过读方法暴露：

| 字段 | 读方法 | 来源 |
| --- | --- | --- |
| `model` | `model()` | 后端报告的 provider/model/effort |
| `status` | `status()` | 状态机 |
| `session_id` | `session_id()` | `bind` / `restore` |
| `config_options` | `config_options()` | `Arc<Vec<ConfigOption>>` |
| `available_commands` | `available_commands()` | `Arc<Vec<Command>>` |
| `capabilities` | `capabilities()` | initialize 时写入 |
| `permission` | `permission()` | 该 agent 自己的活动权限请求 |
| `error` | `error()` | 最近一次失败 |
| `rejection` / `rejections` | 同名 | 供草稿恢复，配合计数去重 |
| `completed_turns` / `outcome` | 同名 | 最近一次结算 |

对话内容不在这里，而在 `TranscriptSnapshot`（见 2.6）。一次发布把两者包成
`AgentUpdate`（`src/update.rs`）：

```rust
pub struct AgentUpdate {
    pub revision: u64,                    // 每次发布 +1
    pub agent: Arc<AgentSnapshot>,
    pub transcript: Arc<TranscriptSnapshot>,
    pub changes: AgentChanges,
}

pub struct AgentChanges {
    pub state_changed: bool,
    pub transcript: Vec<TranscriptChange>,
}
```

只有 `state_changed` 为真时才会重建 `AgentSnapshot`，只有 `changes.transcript`
非空时才会重建 `TranscriptSnapshot`；另一半直接复用上一次的 `Arc`。`revision`
不保证连续：`watch` 只留最新值，接收方用 `update.follows(previous)` 判断是否
中间有版本被合并。

### 2.3 标识

| 类型 | 形态 | 作用域 |
| --- | --- | --- |
| `AgentId(u64)` | 运行时内自增 | 进程内 |
| `TurnId(u64)` | 运行时内自增 | 进程内 |
| `MessageId(u64)` | transcript 重建时分配 | 仅本次 transcript，不可持久化 |
| `SessionId(String)` | ACP 会话 id 的领域包装 | 后端 |
| `PermissionId(u64)` | 进程内自增 | 进程内 |

### 2.4 输入、内容与模型

```rust
pub struct Submission { pub input: Vec<Content>, pub attachments: Vec<Content> }
pub struct ModelConfig { provider_id, model_id, thinking_effort: Option<String> }
```

`Content` 是唯一的内容表示：

```rust
pub enum Content { Text(String), Image(Image), Audio(Audio), Resource(Resource), ResourceLink(ResourceLink) }
pub struct Image { pub data: String, pub mime_type: String, pub uri: Option<String> }
pub struct Audio { pub data: String, pub mime_type: String }
pub struct Resource { pub resource: ResourceKind }
pub enum ResourceKind { Text { text, uri, mime_type }, Blob { blob, uri, mime_type } }
pub struct ResourceLink { pub name, pub uri, pub description, pub mime_type, pub size, pub title }
```

`Submission::assemble()` 在构造 `Request::Prompt` 时把 `input` 与 `attachments` 拼成
`Vec<acp::ContentBlock>`，这是内容跨到 ACP 的唯一位置。`ModelConfig` 是 provider
目录与 agent 之间唯一共享的值。

### 2.5 会话、能力与配置

| 类型 | 结构 | 说明 |
| --- | --- | --- |
| `SessionInfo` | `session_id`、`cwd`、`title`、`additional_directories` | 列表返回的一项 |
| `SessionQuery` | `cwd: Option<PathBuf>`、`cursor: Option<String>` | builder：`new` / `cwd` / `cursor` |
| `SessionPage` | `sessions`、`next_cursor` | 分页结果 |
| `Capabilities` | `load_session`、`prompt: PromptCapabilities`、`sessions: SessionCapabilities` | initialize 后缓存 |
| `PromptCapabilities` | `image`、`audio`、`embedded_context` | 提交前的支持性检查依据 |
| `SessionCapabilities` | `list`、`close` | 决定能否 `session/list`、`session/close` |
| `ConfigOption` | `id`、`name`、`description`、`kind` | 后端报告的会话配置项 |
| `ConfigOptionKind` | `Select { current, choices }` / `Boolean { current }` | 未知 ACP 类型被过滤，不伪装成 Boolean |
| `ConfigChoice` | `value`、`label` | Select 的候选项 |
| `Command` | `name`、`description`、`input_hint` | 斜杠命令描述符 |

### 2.6 Transcript

```rust
pub struct Message { pub id: MessageId, pub role: Role, pub content: Vec<MessageContent>, pub submission: Option<Arc<Submission>> }
pub enum MessageContent { Text(String), Thinking(String), Tool(Box<ToolCall>), Content(Box<Content>), Stopped { replied: bool } }
pub struct ToolCall { pub tool_call_id, pub title, pub name, pub kind: ToolKind, pub status: ToolCallStatus, pub raw_input, pub raw_output }
pub enum TranscriptChange { Appended { index }, Updated { index }, Reset }
```

`Transcript` 本身是 `pub(crate)`：它持有 `Arc<Vec<Message>>`（写时复制），内部把
流式 chunk 合并进最后一条消息的最后一个块，`shared()` 把同一个 `Arc` 交给快照。

对外的读模型是 `TranscriptSnapshot`：

```rust
pub struct TranscriptSnapshot { revision: u64, messages: Arc<Vec<Message>> }
```

它只有读方法（`revision`、`messages`、`message`、`len`、`is_empty`）。`MessageId`
在重建时分配，所以只用于渲染身份。

### 2.7 Provider

| 类型 | 结构 | 说明 |
| --- | --- | --- |
| `Provider` | `id`、`name`、`description`、`configured`、`acp`、`visible_in_setup`、`deprecated`、`models`、`default_model`、`config_keys` | 反序列自 Goose 的 `_goose/unstable/providers` 扩展 |
| `ConfigKey` | `name`、`label`、`secret`、`required`、`oauth_flow`、`device_code_flow` | 保存 API key 表单 |
| `ProviderModel` | `id` | |
| `Defaults` | `provider_id`、`model_id` | |
| `DeviceCode` | `provider`、`code`、`uri` | 设备码登录 |
| `RequestState` | `Idle` / `Loading` / `Authenticating(String)` | 忙碌态来源 |
| `ProvidersSnapshot` | `providers`、`defaults`、`state`、`device_code`、`error` | 由 `watch` 发布 |

辅助判定函数：`visible_in_models`、`uses_api_key`、`editable_keys`、`needs_sign_in`。
`Providers`（内部）是命令发送端 + `watch` 缓存；它对外的动作都转成
`ClientCommand::Providers`。

### 2.8 权限

```rust
pub struct PermissionView { pub id: PermissionId, pub session: SessionId, pub description: String, pub options: Vec<(String, String)> }
```

只有一个可见类型：活动请求随该 agent 的快照发布，答复走
`Agent::resolve_permission`。队列本身（`PermissionQueue`）是内部的，登记
`PendingPermission` 并按会话过滤。
### 2.9 内部类型

| 类型 | 结构 / 形态 | 由谁持有 |
| --- | --- | --- |
| `AgentState` | `id`、`requested`/`model`、`session_id`、`transcript`、`status`、`active_turn`、`pending_config`、`pending_config_choice`、`config_options`、`available_commands`、`capabilities`、`permission`、`error`、`model_refused`、`rejection`、`rejections`、`completed_turns`、`outcome` | `AgentEntry` |
| `AgentEntry` | `state` + `updates: watch::Sender<Arc<AgentUpdate>>` + `lifetime: Weak<Lifetime>` | `AgentRuntime::agents` |
| `ActiveTurn` | `id`、`result: oneshot::Sender<TurnOutcome>`、`unsent: Option<Submission>` | `AgentState` |
| `TurnReceipt` | `id`、`outcome: oneshot::Receiver` | 返回给调用方后变成 `Turn` |
| `Request` | `CreateSession{provider}` / `LoadSession{session}` / `Prompt{session,turn,content}` / `SetConfigOption{session,config_id,value}` / `Cancel{session}` | `Transition` |
| `Transition` | `changes: AgentChanges`、`request: Option<Request>`（至多一个）、`settlement: Option<(oneshot::Sender, TurnOutcome)>` | `AgentState` 产出，`AgentRuntime` 消费 |
| `Step` | `id`、`value`、`required` | 配置事务的一步 |
| `Lifetime` | `id`、`commands` | `Agent` / `Turn` 共享；`Drop` 发 `Release` |
| `AgentRuntime` | 连接与身份：`connect`、`working_dir`、`commands`、`next_agent`、`mail`、`inbox`、`connection`、`isolated_connection`；索引：`agents`、`sessions`、`loading`、`dirs`、`early_commands`、`creating`；发布：`providers`、`queue`、`events` | 线程内独占 |
| `ClientCommand` | 15 个稳定变体（另有 3 个 `#[cfg(test)]`），除 `ShowError`/`Release`/`Shutdown` 外都带 `reply: oneshot::Sender<Result<T, AgentError>>` | mailbox |
| `Mail` | `Session(Box<SessionNotification>)` / `Permission(Box<PendingPermission>)` / `DeviceCode(DeviceCode)` / `Outcome(Outcome)` | inbox |
| `Outcome` | `Created` / `Loaded` / `TurnFinished` / `Options` / `Listed`，每个带所属 `agent` 或 `session` | 回调投递 |
| `Loading` | `agent: Option<AgentId>`、`waiting: Option<AgentId>`、`transcript`、`available_commands` | `AgentRuntime::loading` |
| `FollowUps` | `Dispatch` / `PublishOnly` | 区分"只发布"与"发布并派发" |
| `ConnectionEnd` | `Disconnected` / `InitializationFailed(AgentError)` / `Shutdown` | 连接终结原因 |
| `DispatchError` | `NoPromptHandoff(AgentError)` / `UnobservableResponse(AgentError)` | 派发失败的两类 |
| `Connection` | `to: ConnectionTo<Agent>`、`caps`、`stop`、`task`、`task_ended` | `AgentRuntime` |
| `Closing` | `to` + `task_ended` | 用于 `select!` 侦测传输关闭 |
| `PendingPermission` | 一次权限请求 + 答复通道 | `permission.rs` |
| `Providers` | `commands` + `watch` 缓存 | `ClientInner` / `AgentRuntime` |
| `Connect` | `Arc<dyn Fn(Sender<Mail>) -> BoxFuture<'static, Result<Connection, String>> + Send + Sync>` | 可替换：生产用 `Connection::open`，测试夹具用它注入假后端 |

### 2.10 测试夹具（`feature = "testing"`，`#[cfg(test)]`）

`TestClient` 用一个 `Connect` 注入一个进程内 ACP agent：

- `Command`：被测试代码实际发出的请求，供断言（已领域化）。
- `SessionEvent` / `BackendEvent`：手动驱动的后端事件；`Update` 与 `Finished`
  内部仍用 ACP 载荷，因为协议测试需要。
- `Answers`：把每个请求挂起，直到测试调用 `SessionEvent::Created` /
  `Loaded` / `stream_then_finish` 给出答复。
- `fixtures::permission()` 返回 `PendingPermission` 与可断言的 `PermissionReply`。
- `serve()` 是那个假后端：注册 initialize / new / load / list / prompt /
  set_config / cancel / close 的处理函数。

## 3. 调用关系

### 3.1 启动

```
AgentClient::start_with(Launch)
  ├─ 起 tokio 多线程 runtime，拿 Handle
  ├─ 建 async_channel 命令队列 (mailbox)
  ├─ Providers::new(commands) / PermissionQueue::new() / events: broadcast
  ├─ connect: Connect = |mail| Connection::open(goose_root, mail)
  ├─ AgentRuntime { connect, commands, providers, queue, events, ... }
  ├─ std::thread::spawn → runtime.block_on(AgentRuntime::run(mailbox))
  └─ 返回 AgentClient { inner }
```

`run` 是唯一的循环，没有别的入口。连接此时并不存在。

### 3.2 创建 agent

```
AgentClient::create(model)
  └─ ask(commands, |reply| ClientCommand::Create{model, reply})
       ├─ commands.send(..).await
       ├─ AgentRuntime::handle_command
       │    ├─ next_agent()
       │    ├─ AgentEntry::new(id, model, commands)   // status = Ready，revision = 0
       │    └─ reply.send(Ok(handle))
       └─ answer.await → Agent
```

不碰 ACP，不建会话。同样的形状覆盖 `open`、`capabilities`、`list_sessions_page`、
`resolve_permission`、`set_config_choice` 等：`ask` 是唯一的请求-响应写法。

### 3.3 第一次 prompt（六段链路）

```
① Agent::submit(submission)
     └─ ask(.., ClientCommand::Submit{agent, submission, reply})

② AgentRuntime::submit_turn
     ├─ connected().await          // 懒启动：spawn goose acp + initialize（15s 上限）
     ├─ AgentState::submit
     │    ├─ 拒绝条件检查（model_refused / status / 能力不支持）
     │    ├─ TurnId::next() + oneshot::channel() → TurnReceipt
     │    ├─ active_turn = Some(ActiveTurn{ id, result, unsent: Some(submission) })
     │    └─ 无 session → status(Creating) + request(CreateSession{provider})
     ├─ reply.send(Ok(receipt))    // 调用方此刻拿到 Turn
     └─ apply_transition(agent, transition, Dispatch)

③ AgentRuntime::apply_transition（循环）
     ├─ publish(transition)        // snapshot → events → settlement
     ├─ dispatch_request(CreateSession)
     │    ├─ NewSessionRequest::new(cwd).meta(session_meta(provider))
     │    ├─ register_response_callback(...) → on_receiving_result
     │    └─ creating += 1
     └─ record_prompt_handoff(..)  // 非 Prompt 请求 → 空 Transition，循环结束

④ SDK 回调 → Mail::Outcome(Created) → inbox → select! → on_outcome
     ├─ sessions.insert(session, agent) / dirs.insert(session, cwd)
     └─ AgentState::bind(session, config_options)
          ├─ session_id = Some；replace_options
          ├─ pending_config = model_configuration_steps(requested)
          ├─ status(Idle)
          └─ advance_model_configuration()
               ├─ 报告值 == 要求值 → 出队，继续
               ├─ 缺必需项       → refuse_model → Rejected
               └─ 不匹配         → status(Configuring) + request(SetConfigOption)

⑤ 若仍有配置步骤：响应 → Outcome::Options → on_config_response
     └─ 重新比较 → 下一个 SetConfigOption，或 prepare_pending_prompt

⑥ request(Prompt)
     ├─ status(Executing)
     ├─ apply_transition: publish → dispatch_request(Prompt) → record_prompt_handoff
     │    └─ transcript.push_submission(unsent, content) → TranscriptChanged
     └─ 再次 publish，事件送达
```

结算：

```
PromptResponse → Outcome::TurnFinished → AgentState::finish
  ├─ 分类：Err → Failed；Cancelled → push_stopped + TurnOutcome::Cancelled；其余 → Completed(StopReason)
  ├─ status(Idle)
  └─ settle(outcome)
       ├─ completed_turns += 1；outcome = Some(..)
       ├─ event(TurnFinished(outcome))
       └─ settlement = Some((active.result, outcome))   // publish 时 send
```

`Turn` 在 ② 就交给了调用方，结果在 ⑥ 之后才产生；中间的进度完全依赖 `AgentUpdate`。

失败分支：

| 失败点 | 处理 | 结果 |
| --- | --- | --- |
| 提交时不支持的内容类型 | `reject_unsent` | `Rejected(SubmissionRejection)`，prompt 未发出 |
| `session/new` 失败 | `abandon` → `reject_unsent` | `Rejected`，写入 `snapshot.rejection()` |
| 必需配置项后端不提供 | `refuse_model` | `Rejected`，后续 prompt 被拒 |
| 派发时连接已断 | `on_dispatch_failure` → `disconnect` | `Failed` 或 `Interrupted`，状态 `Disconnected` |
| turn 运行中传输关闭 | `interrupt` | `Interrupted`，`is_unknown()` 为真 |

### 3.4 通知路径

```
initialize 注册的处理函数（acp.rs）
  ├─ session/update         → Mail::Session → inbox
  │    └─ apply_session_update
  │         ├─ 在 loading 中 → 写进该 Loading 的 transcript / commands
  │         └─ 在 sessions 中 → AgentState::apply → Transition → apply_transition
  ├─ permission request     → Mail::Permission → inbox
  │    └─ on_mail → 有主的会话才入队；否则立刻 select(None)
  │         └─ sync_permissions → 逐个 agent 的 state.set_permission(publish)
  ├─ provider 设备码        → Mail::DeviceCode → Providers::on_device_code（直接写 watch）
  └─ 响应                   → Mail::Outcome
```

所有通知只改内存并发布，不会在处理器里 await 任何东西。发布就是一个
`watch.send_replace(Arc<AgentUpdate>)`：先到的事件不会被后来的状态"追上"。

### 3.5 取消

```
Agent::cancel → ClientCommand::Cancel → AgentState::cancel
  ├─ 前提：status == Executing（否则 Err "the agent is not answering"）
  ├─ status(Cancelling) + request(Cancel{session})
  ├─ queue.cancel_for_session(session) → sync_permissions
  └─ 等待后端以 Finished 确认 → finish → Cancelled
```

`Cancelling` 期间第二次 Cancel 和第二个 prompt 都会被拒绝。

### 3.6 断线与会话恢复

```
传输关闭 → select! 的 closed 分支 → close_and_drain_connection → finalize_connection_end
  ├─ 每个 agent: AgentState::disconnect（保留 session_id，status = Disconnected）
  ├─ 未发出的 prompt 退回
  └─ providers.on_disconnected()

Disconnected 下再 submit
  ├─ status(Loading) + request(LoadSession{session})
  └─ loading.insert(session, Loading{ agent, waiting })
       ├─ 第二个调用者 → open() 发现 loading 中已有句柄 → 返回同一个
       └─ 加载完成 → Outcome::Loaded
            ├─ 只有 loading.agent == 该 agent 时才应用 → restore
            │    ├─ transcript 替换为缓冲历史 + TranscriptChanged(Reset)
            │    └─ 重新跑配置事务 → prepare_pending_prompt
            └─ 否则丢弃 / 转交给 waiting
```

`Loading` 是"每个会话一次加载"的落点：`agent` 表示谁在等，`waiting` 表示后继者。

### 3.7 权限

```
Agent::resolve_permission(id, selection)
  └─ ask(.., ClientCommand::ResolvePermission{agent, id, selection})
       ├─ 取该 agent 的 session；没有 → Err
       ├─ queue.resolve_for_session(session, id, selection) → bool
       │    └─ 会话与 id 都匹配才 select，否则不动
       └─ sync_permissions → 活动请求前移，发布到对应 agent 的快照
```

加载中的会话收到的请求直接取消；不属于任何会话的请求同样取消。

### 3.8 Provider

```
AgentClient::refresh_providers / sign_in / save_provider / remove_provider / set_default_model
  └─ Providers::* → ClientCommand::Providers{action, reply}
       ├─ connected().await（必要时先建连接）
       └─ tokio::spawn(apply_providers(&to, action)) → reply
```

`watch_providers()` 给出 `ProvidersSnapshot` 的订阅；设备码通知从
`Mail::DeviceCode` 进入后由 `Providers::on_device_code` 更新。

### 3.9 释放与关闭

```
最后一个 Agent / Turn 句柄 drop → Lifetime::drop → ClientCommand::Release
  └─ AgentRuntime::release
       ├─ agents.remove(id)
       ├─ sessions.remove(session) / queue.cancel_for_session
       └─ 非 Loading 时 close_session(session)（支持则发 session/close 后 detach）

Agent::close → ClientCommand::CloseSession → AgentState::unbind
  ├─ 要求 status 可复用（Ready / Idle / Disconnected）
  ├─ 清 session_id / transcript / config_options / available_commands
  ├─ model = requested；status(Ready)；changes.transcript = [Reset]
  └─ close_session(session)
```

`AgentClient::shutdown`：发 `ClientCommand::Shutdown` → actor 结算并关连接 →
runtime `shutdown_timeout(2s)` → join 线程。

### 3.10 读取方如何消费更新

`watch` 只保留最新值，不保留每个历史版本，所以读取方要自己记录
`last_revision`：

```
loop {
    watch.changed().await;
    let update = watch.borrow_and_update().clone();
    if update.follows(last) {
        apply(update.changes.transcript);   // 逐条增量
    } else {
        rebuild(update.transcript);        // 中间的版本被合并了
    }
    last = update.revision;
}
```

不要依赖 `changes` 必达：它只是增量渲染提示。真正要可靠送达的结果走
`Turn::result()` 的 `oneshot`，草稿恢复走快照里的 `rejection` 与 `rejections`
计数。

## 4. 不变式清单

读代码时用来判断"这里能不能这样做"：

1. **状态只在一个线程上修改**。外部只读 `watch<Arc<AgentUpdate>>`，写操作一律经 mailbox.
2. **一个 `Transition` 至多一个 `Request`**。这是 actor 循环能是循环、而不是队列的
   原因，也是派发天然串行的保证。
3. **一次发布只发一个 `AgentUpdate`**：状态、对话、变更提示、结算在同一个不可分割的值里。没有"事件先到、状态还没到"的窗口。
4. **请求在运行时任务上提交**，只有"等答案"发生在别处；否则 cancel 可能越过 prompt。
5. **每条连接一条通道，通道即代际**。连接被替换，旧通道关闭，迟到的结果无法影响
   新连接正在构建的状态。
6. **一个 prompt 只有一个落脚点**：`ActiveTurn.unsent`。发出时移入 transcript，
   失败时移入 `rejection`。
7. **领域 ↔ ACP 只在 `from_acp` / `to_acp`**。公共签名里不应出现 ACP 类型。
8. **`MessageId` 不持久**。它在 transcript 重建时分配，只用于渲染身份。

## 5. 文件地图

| 文件 | 行数（约） | 内容 |
| --- | --- | --- |
| `src/lib.rs` | 35 | 导出面，即 v1 契约 |
| `src/agent.rs` | 2900 | 前半：领域类型 + `AgentState` + `AgentEntry`；后半：测试模块 |
| `src/update.rs` | 50 | `AgentUpdate` 与 `AgentChanges` |
| `src/client.rs` | 1650 | `AgentClient`、`ClientCommand`、`AgentRuntime`；尾部：测试 |
| `src/acp.rs` | 670 | `Connection`、权限请求、provider 扩展、initialize 处理函数 |
| `src/provider.rs` | 630 | provider 目录、快照、动作 |
| `src/transcript.rs` | 580 | transcript 合并逻辑 + `TranscriptSnapshot` |
| `src/session.rs` | 300 | 会话/能力/配置/命令的领域类型与转换 |
| `src/content.rs` | 150 | 内容类型与转换 |
| `src/permission.rs` | 115 | 权限队列 |
| `src/testing.rs` | 830 | 假 ACP 后端与断言工具 |
| `src/model.rs` | 80 | `ModelConfig` |
| `src/submission.rs` | 55 | `Submission` |

阅读顺序建议：`lib.rs` → `agent.rs` 的前 430 行 → `client.rs` 的 `ClientCommand`
与 `run` → `AgentState` → `apply_transition` / `dispatch_request` / `on_outcome`
→ `update.rs` 与 `AgentEntry::publish` → 测试夹具。
