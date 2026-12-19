# Wings 架构

Wings 是一个 Rust 2024 的包、一个窗口：一个安静的 ACP 客户端，用来阅读和继续 agent 对话。外部的 Goose 进程负责 agent 循环、provider、工具、上下文和会话持久化；Wings 负责窗口、它的交互状态，以及对话的呈现方式。GPUI Kit 0.12 提供 UI，官方 ACP Rust SDK 5.9.0 提供协议。没有自研的运行时层。

## 工作区

```
wings/
├── Cargo.toml            应用
├── src/acp.rs           ACP 启动、连接与初始化
├── src/chat/           聊天业务、会话运行、权限与 transcript
└── src/                  窗口、聊天、设置
```

`src/chat/` 是应用内部模块，协议与进程层直接用官方 `agent-client-protocol` SDK，不维护独立 crate。

## 分层

| 层 | 拥有 | 不得拥有 |
| --- | --- | --- |
| `src/acp.rs` | ACP 连接、初始化、会话创建/加载/恢复/列表、权限请求转发 | UI、窗口、应用的数据目录 |
| `src/chat/` | Chat 业务状态、会话 runner、transcript、权限队列、模型值 | 布局 |
| `src/config.rs`、`keys.rs`、`theme.rs` | 设置、action、排版 | agent 或聊天逻辑 |
| `src/screen/` | 绘制、用户输入 | 连接、会话生命周期 |

- `src/acp.rs`：`AcpConnection` 是应用只启动一次的服务，拥有可重连的连接槽，连接与 ACP 会话任务运行在 GPUI `BackgroundExecutor`上。启动时不连接后端；第一次需要创建、打开、恢复或列出会话时才建立连接并拉起 `goose acp`，连接失效后下一次操作重新连接。`Connection` 包装 SDK 的 `ConnectionTo<Agent>` 与能力；`create_session()`、`open_session()`、`reload_session()`、`list_sessions()`、`shutdown()` 都直接走 SDK。`reload_session()` 优先 `session/resume`，后端不支持或无法恢复时回退 `session/load`；加载重放的通知通过 `collect_replay()` 取出。权限请求由 `dispatch_item()` 转成 `PendingPermission`，持有原始 `RequestPermissionRequest` 与 SDK responder，未答复或非法选项一律回复取消。
- `src/chat/runner.rs`：每个活跃会话一个 runner。它独占 SDK 的 `ActiveSession`，在 `read_update()`、命令通道和连接终止之间选择，处理 prompt、`session/set_config_option`、取消与权限请求，再通过事件通道把更新、权限、prompt/config/cancel 结果和断线报告给 `Chat`。runner 不持有 UI 状态。
- `src/chat/mod.rs`：`Chat`，聊天的业务对象。它直接持有一个 `AcpConnection`、当前会话 id、`AgentStatus`、transcript、活动 turn、待应用模型配置和权限队列；它按需创建/打开/恢复会话并安装 runner。`send()` 返回提交是否被接受，屏幕据此清空草稿；未投递成功的输入通过 `ChatEvent::RestoreDraft` 回来。`Chat` 仍不依赖 GPUI 绘制，只持有 GPUI 实体上下文来发任务与事件。
- `src/chat/session.rs`：会话状态转换辅助函数与 `AgentStatus`：`Loading`、`Idle`、`Configuring`、`Executing`、`Cancelling`、`Disconnected`、`Closed`。状态转换返回至多一个 `Request`、transcript 增量、状态变化和可选的草稿恢复，由 `Chat` 统一应用。
- `src/chat/model.rs`：`ModelConfig`——provider id、model id 和一个可选的思考强度。它是对后端默认配置的**可选覆盖**：空字段跟随后端，非空则通过标准 `session/set_config_option` 应用到会话。应用把自己的默认值存在哪里，是那个应用自己的事。
- `src/chat/submission.rs`：`Submission`，业务请求的内容：用户 `input` 加上支持性 `attachments`，两者都是 ACP schema 的 `ContentBlock`。`with_attachment()` 追加附件；组装时输入在前。
- `src/chat/transcript.rs`：transcript 与对外公开类型 `Message`。`Transcript` 把流式 chunk 合并成内容块组成的消息，以 `Arc<Vec<Arc<Message>>>` 交出；消息同时记录本地 `MessageId` 与可选的 ACP `MessageId`，同一 ACP 消息的后续 chunk 按 ID 合并。写入端保持私有。
- `src/chat/permission.rs`：按会话隔离的权限队列。同一时刻只有一个活动请求；每个请求带所属 session 与 `PermissionId`，过期的弹窗无法答复替换它的请求。取消 turn 丢弃该会话待处理请求；连接丢失全部丢弃。
- `src/model.rs`：从 Wings 的数据目录读 `model.json`，转成 `ModelConfig`；文件不存在表示让 Goose 决定。
- `src/config.rs`：Wings 自己的设置，只有外观。文件在平台数据目录（`WINGS_DATA_DIR` 可覆盖），读不出来时回落到默认值，而不是启动失败。
- `src/keys.rs`、`src/theme.rs`：action 的定义与绑定；初始排版和浅色/深色切换。
- `src/screen/`：`main.rs`（`MainScreen`：窗口与浮层）、`chat.rs`（`ChatScreen`：虚拟化 transcript 加输入区）、`message.rs`（`MessageView`，逐块折叠）、`permission.rs`、`picker.rs`（`SessionPicker`：分页的已存会话与 New session），以及 `settings/`（`SettingsScreen`，含 Models 与 Appearance 页）。

`screen` 不说 ACP，`src/chat/` 不直接绘制 GPUI 组件。`MainScreen` 决定哪些浮层打开，不涉及协议；`AcpConnection` 由 `main` 创建一次，在应用退出时关闭运行时。

## 会话流程

第一次发送消息时才通过 `session/new` 创建会话，随后按后端报告的配置项依次应用 `provider`、`model`、`thinking_effort`，第一步 prompt 等到模型配置事务结束后才发出。一步算作已应用，是当 agent *报告*了它，而不是当请求被接受；无法应用的模型会被报告，prompt 退回草稿，之后的 prompt 被拒绝。被恢复的会话保留 Goose 保存的配置；断线后的会话重新加载或恢复时重新应用它创建时的模型要求。

空白聊天不创建会话。连接断开后保留 `session_id` 与 transcript：下一条 prompt 触发 `reload_session()`，优先 `session/resume`（保留后端上下文、不重传历史），否则 `session/load` 并回放历史。加载失败会把输入退回草稿；`Ctrl+N` 开启全新的空白会话。已经投递出去的 prompt 在断线时不重试，因为 Goose 可能已经执行了该轮的一部分。

`Chat` 通过 `Transition` 应用状态变化：先发出 transcript 增量与草稿恢复事件，再发出至多一个会话请求（prompt、配置、取消或加载），最后通知屏幕重绘。runner 事件带着 `runner_generation` / `session_epoch` 校验，旧连接或旧加载的迟到结果会被丢弃。

## 权限

权限由 runner 通过 `dispatch_items()` 接收并按会话校验：session 不匹配的请求立刻取消。`PendingPermission` 保存原始 `RequestPermissionRequest` 与 responder；用户选择通过 `Chat::resolve_permission()` 答复。弹窗显示当前队列的首个请求，关闭弹窗或取消 turn 会取消尚未答复的请求。Cancel 只丢弃该会话的权限请求；连接丢失清空全部权限与能力。

## GPUI 之上

`ChatScreen` 观察 `Chat`：`ChatEvent::Transcript` 只更新变化的那一条消息（追加构建视图，更新重绘并重新测量），`Reset` 让屏幕整体重建；`ChatEvent::RestoreDraft` 把未投递的文本放回输入框，并保留等待期间新输入的草稿。`MainScreen` 显示当前权限视图并应用屏幕级效果（权限、设置、会话选择器）。

窗口只有一个阅读器。用户 turn 得到一个浅色表面；agent 的回答按文档排版。推理和工具调用默认折叠，直到被打开。正文居中在可读的行宽（820 px，`READING_WIDTH`），同时容器仍填满窗口。

输入区是一个表面、一个动作位：空闲时发送，生成时停止，并在 agent 确认 turn 结束之前显示 `Stopping…` 且该位置禁用。输入框上方是 agent 报告的会话选项——模型、思考强度，以及其他任何东西——每项一个控件，agent 不提供时就不显示。选择永远不会被乐观地应用：agent 的响应或更新通知会替换列表。这些选项来自 `session/new`、`session/load`/`session/resume` 的响应以及之后的更新。

有三个浮层：权限弹窗、设置和会话选择器。它们全部构建在框架的对话框层上，因此会捕获焦点、用 `Escape` 关闭并恢复焦点。权限选项就是 agent 给出的那些。选择器通过 `AcpConnection::list_sessions()` 分页取会话，按标题或 id 过滤，并在后端给出 cursor 时提供 Load more。分页失败显示在选择器里并保留 cursor，可以重试。

按键：`Ctrl+N` 新会话，`Ctrl+P` 会话选择器，`Ctrl+,` 设置（macOS 上 `Cmd+,`），`Enter` 发送，`Shift+Enter` 换行，`Escape` 关闭最上层浮层或取消正在运行的 turn。关闭浮层从不取消 turn。在选择器里，`Up`/`Down` 移动高亮，`Enter` 打开会话，搜索框只隔一个 `Tab`。agent 忙碌时选择会话会被拒绝并说明原因。

启动排版在启动时应用一次：正文 16px，界面文字与代码 14px，圆角 8px，跟随系统的浅色/深色模式。外观设置可以改模式和正文字号，并被记住供下次运行使用。

## 状态与取消

`AgentStatus` 描述当前会话的连接/turn 状态：`Loading`、`Idle`、`Configuring`、`Executing`、`Cancelling`、`Disconnected`、`Closed`。取消是一种状态，不是一条通知：`Cancelling` 挡住第二次 Cancel 和第二个 prompt，只有 agent 确认该 turn 结束之后才回到 `Idle`。取消失败会报告错误并把会话当作已断开，而不是假定它停了。配置变更处于 `Configuring`，直到 agent 的答案到达，prompt 会等待它。

屏幕只持有自己的 UI 状态（草稿、滚动、折叠），并观察 `Chat`。ACP 连接与会话 runner 运行在 GPUI `BackgroundExecutor`的后台任务上，窗口通过事件通道和 `cx.background_spawn` 接收结果；GPUI 任务只做唤醒与状态应用，从不阻塞窗口线程。

## 传输与生命周期

ACP 启动与初始化有 15 秒上限；关闭时要求 agent 取消正在运行的 turn、停止连接，并最多等 SDK 任务两秒，超时则取消任务，避免残留任务挂住窗口。子进程随连接一起清理。连接失败或协议失败只影响当前操作或当前会话，下次需要时重新连接；会话列表查询失败不会改变会话状态。

Wings 没有自己的传输层、进程管理器或凭据；没有服务器、端口或密钥。Goose 自己的配置目录用于 provider 与默认模型，Wings 只通过标准 ACP 消费会话级配置。

## 运行验证

`just fmt-check`、`just check`、`just lint`、`just test` 从不启动真实 agent，也从不调用模型。测试通过本地 fake ACP peer（`src/chat/testing.rs`）走真实 SDK 连接与 `ActiveSession` 路由，覆盖会话创建/加载/恢复、分页、模型配置事务、权限队列、断线重连、草稿恢复与流式更新。会启动真实 `goose acp` 的测试默认被忽略，见 [agent.md](agent.md)。

## 刻意缺失的东西

工作区管理、对话树、分支、agent 池、多个并发 turn、PTY/SSH、PDF/Markdown/性能视图、插件系统、命令面板、JSON 布局、自定义运行时，以及可配置的快捷键。删除已存会话也刻意不在这里：历史是 Goose 的，由它移除。

Provider 与认证管理也是刻意不在的：凭据、provider 列表和全局默认模型都归 Goose，由 `goose configure` 配置；Wings 只通过标准 ACP 消费会话级配置。

## 使用 ACP SDK

Wings 是官方 SDK 之上的业务层，不是第二个协议客户端。凡是 ACP 已有类型的地方，就使用它：

- `SessionId` 与 `SessionInfo` 在应用里标识会话。列表保留标题、工作目录和附加目录。
- `SessionConfigOption` 暴露报告出来的值和候选项。`src/chat` 把它们适配成输入区需要的形态。
- `ToolCall` 与 `ContentBlock` 保留结构化取值；transcript 的消息层保存自己的 `MessageContent` 包裹，但对外发送与接收仍使用 ACP schema 类型。

**使用 `ActiveSession`。** 创建、加载和恢复会话通过 SDK 5.9 的 `SessionSetup` / `start_session()` 建立动态会话路由；每个活跃会话的 runner 独占一个 `ActiveSession`，通过 `send_prompt_blocks()` 发送 prompt，通过 `read_update()` 读取更新和 `PromptResponse`。SDK 负责把 `session/update` 和权限请求路由到对应会话，不再维护全局通知分发器或自研请求状态表。`session/load` 与回退加载时 SDK 缓存的重放通知由 `collect_replay()` 取出，避免加载响应前的历史丢失。

只实现当前需要的 ACP V1 能力，不提前实现 V2。协议面为：`initialize`、`session/new`、`session/load`、`session/resume`、`session/list`、`session/close`、`session/prompt`、`session/cancel`、`session/set_config_option`、`session/update`、`session/request_permission`。`reload_session()` 优先使用 `session/resume`（若后端声明支持），否则使用 `session/load`；关闭会话在支持时发送 `session/close`。没有后端专有 RPC 或协议字段。

### 提交：输入与附件

`Submission` 把用户 `input` 与支持性 `attachments` 分开。两者都使用 ACP schema 的 `ContentBlock`。运行时只组装一次，输入在前，转换成 ACP 的 prompt 内容。命令与 skill 的解释属于 Goose，不属于 Wings。

延迟的拒绝会在 `SubmissionRejection` 里退回整个提交，但输入区只恢复 `input_text()`，从不恢复附件文本。transcript 记录组装后的内容，并把原始提交保留为 `Option<Arc<Submission>>`。Chat 把本地用户输入内联显示，并把附件放进一个折叠区域。历史回放是 `submission: None`，按收到的样子显示原始内容。`MessageId` 是重建后的 transcript 局部标识，不得在恢复之间当作持久 id 使用。

### 可用命令

命令只走标准的 ACP 通知。应用从 `SessionUpdate::AvailableCommandsUpdate` 读取 `schema::AvailableCommand`；更新会整体替换列表。`session/new` 或 `session/load`/`session/resume` 响应到达之前收到的通知按会话暂存，随后随会话一起发布；断开连接会清空活列表。会话创建之前没有命令列表：Wings 不会为了拿一份命令而提前创建会话。执行斜杠命令就是普通的 prompt。
