# Wings 架构

Wings 是一个 Rust 2024 的包、一个窗口：一个安静的 ACP 客户端，用来阅读和继续 agent 对话。外部的 Goose 进程负责 agent 循环、provider、工具、上下文和会话持久化；Wings 负责窗口、它的交互状态，以及对话的呈现方式。GPUI Kit 0.12 提供 UI，官方 ACP Rust SDK 5.9.0 提供协议。没有自研的运行时层。

## 工作区

```
wings/
├── Cargo.toml
├── src/
│   ├── main.rs          窗口启动与全局 Acp 生命周期
│   ├── acp.rs           ACP 启动、连接、能力与重连
│   ├── config.rs        外观设置
│   ├── model.rs         model.json 与模型配置事务
│   ├── permission.rs    权限请求队列
│   ├── keys.rs          按键绑定
│   ├── theme.rs         主题
│   ├── chat/
│   │   ├── mod.rs       Chat 业务逻辑
│   │   ├── session.rs   会话生命周期与 SessionTask
│   │   ├── messages.rs  ACP 流式更新到 UI 消息的聚合
│   │   ├── view.rs      Chat 的 GPUI 渲染
│   │   └── tests/       Chat 与 UI 集成测试
│   └── screen/
│       ├── mod.rs
│       ├── main.rs      MainScreen、浮层与设置
│       ├── message.rs   MessageView
│       ├── permission.rs
│       └── settings/    SettingsScreen 与 Appearance 页
└── docs/
```

`src/chat/` 只有四个生产文件：`mod.rs`、`session.rs`、`messages.rs`、`view.rs`。协议与进程层直接用官方 `agent-client-protocol` SDK，不维护独立 crate。

## 分层

| 层 | 拥有 | 不得拥有 |
| --- | --- | --- |
| `src/acp.rs` | ACP 连接、初始化、能力与连接生命周期 | UI、窗口、应用的数据目录、会话业务 |
| `src/chat/` | Chat 业务状态、会话创建/加载/恢复、会话任务、消息聚合、输入区与渲染 | 连接初始化实现、全局权限状态 |
| `src/model.rs` | `ModelConfig`、`model.json` 读取与模型配置事务策略 | ACP 请求发送、UI |
| `src/permission.rs` | 权限队列与请求生命周期 | 全局单例；队列由当前 `Chat` 持有 |
| `src/config.rs`、`keys.rs`、`theme.rs` | 设置、按键、排版 | agent 或聊天逻辑 |
| `src/screen/` | 主窗口、权限弹窗、消息视图、设置对话框 | 连接、会话生命周期 |

- `src/acp.rs`：`Acp` 是应用只启动一次的服务，拥有可重连的连接槽，连接任务运行在 GPUI `BackgroundExecutor` 上。启动时不连接后端；第一次需要连接时才拉起 `goose acp`，连接失效后下一次操作重新连接。`Connection` 是轻量 clone，仅包含 SDK 的 `ConnectionTo<Agent>` 与能力；`Acp::connection()` 负责懒加载与失效重连，`shutdown()` 阻止新连接并关闭当前连接。权限请求由 `dispatch_item()` 转成 `PendingPermission`，持有原始 `RequestPermissionRequest` 与 SDK responder，未答复或非法选项一律回复取消。
- `src/chat/mod.rs`：`Chat`，唯一的聊天 Entity。它直接持有 `Acp`、当前会话 id、`ChatStatus`、transcript、活动 turn、待应用模型配置、权限队列与会话任务句柄。它通过 SDK 的 `NewSessionRequest` / `LoadSessionRequest` / `ResumeSessionRequest` 创建、加载和恢复会话，直接处理提交、取消、权限与断线重连。业务方法按状态生成 `Transition`，由 `Chat` 自己应用并通知渲染。
- `src/chat/session.rs`：`Chat` 的会话生命周期与 `SessionTask`（独占 `ActiveSession<'static, Agent>`）。任务通过 `SessionTask::run()` 在 `read_update()`、配置结果、命令通道与连接终止之间选择，处理 prompt、`session/set_config_option`、取消和权限请求；ACP 更新与权限请求直接通过 `WeakEntity<Chat>` 应用，命令由 `Chat` 发送，用于解决 `ActiveSession` 的独占所有权与配置顺序。`ChatStatus`（`Loading`、`Idle`、`Configuring`、`Executing`、`Cancelling`、`Disconnected`）也在这一文件。
- `src/chat/messages.rs`：`Message` / `Transcript`，只是 ACP 流式更新的 UI 数据模型。它合并文本 chunk、关联 ACP `MessageId`、更新 `ToolCall`、区分正文与思考内容。Goose 自己管理对话上下文，Wings 不重建历史再发送给 Goose。用户消息的附件折叠来源记录在 `Message::attachment_start`，发送给 ACP 的只有原生 `ContentBlock`。
- `src/model.rs`：`ModelConfig`（provider、model、可选 thinking effort）与模型配置事务策略（配置步骤、报告核对、选择回滚与提交）。空字段表示跟随后端；非空字段通过标准 `session/set_config_option` 应用。
- `src/permission.rs`：按会话隔离的权限队列。同一时刻只有一个活动请求；每个请求带所属 session 与 `PermissionId`，过期弹窗无法答复替换它的请求。取消 turn 丢弃该会话待处理请求；连接丢失清空全部权限。
- `src/chat/view.rs`：`impl Render for Chat` 与输入区、配置控件、虚拟化 transcript 渲染。`Chat` 本身就是 UI Entity，没有额外的屏幕状态同步层；`MessageView` 仍保持独立 Entity，并共享 `Arc<Message>`，让流式更新只重绘变化的那条消息。
- `src/screen/`：`main.rs`（`MainScreen`：窗口、浮层、设置）、`message.rs`（`MessageView`，逐块折叠、附件折叠）、`permission.rs`（权限弹窗）、`settings/`（`SettingsScreen` 与 Appearance 页）。
- `src/config.rs`：Wings 自己的外观设置；文件在平台数据目录（`WINGS_DATA_DIR` 可覆盖），读不出来时回落到默认值。`src/keys.rs`、`src/theme.rs`：action 绑定与初始排版/明暗主题。

`Acp` 由 `main` 创建一次，在应用退出时关闭。`MainScreen` 只决定哪些浮层打开并承载 `Chat`；会话工作目录在创建 `Chat` 时传入。

## 会话流程

第一次发送消息时才通过 `session/new` 创建会话，随后按后端报告的配置项依次应用 `provider`、`model`、`thinking_effort`，第一步 prompt 等到模型配置事务结束后才发出。一步算作已应用，是当 agent 报告了它，而不是当请求被接受；无法应用的模型会被报告，prompt 退回草稿，之后不匹配的 prompt 被拒绝。恢复的会话保留 Goose 保存的配置；断线恢复时重新应用会话创建时的模型要求。创建时使用的 MCP server 配置会保留用于后续断线恢复。

空白聊天不创建会话。连接断开后保留 `session_id` 与 transcript：下一条 prompt 触发恢复。空闲期间断线且本地历史完整时优先 `session/resume`（保留后端上下文、不重传历史）；回答生成期间断线导致历史可能不完整时，只要后端支持就优先 `session/load` 并回放历史，没有 Load 能力才退回 `session/resume` 并保留“历史可能不完整”的提示。已经投递出去的 prompt 在断线时不重试，因为 Goose 可能已经执行了该轮的一部分。加载失败会把输入退回草稿；`Ctrl+N` 开启全新的空白会话。会话创建结果如果在异步返回时已经过期（例如用户已开启新会话），若后端声明支持 `session/close` 且它不是当前会话，则关闭这个被丢弃的会话。

会话任务携带 `runner_generation` / `session_epoch` 校验，旧连接或旧加载的迟到结果会被丢弃。`Transition` 先处理 transcript 增量与草稿恢复，再发出至多一个会话命令或重载请求，最后通知重绘。

## 权限

权限由会话任务通过 `dispatch_items()` 接收并按会话校验：session 不匹配的请求立刻取消。`PendingPermission` 保存原始 `RequestPermissionRequest` 与 responder；用户选择通过 `Chat::resolve_permission()` 答复。弹窗显示当前队列的首个请求，关闭弹窗或取消 turn 会取消尚未答复的请求。进入 `Cancelling` 后收到的新权限请求不再打开弹窗，而是直接回复取消；Cancel 只丢弃该会话的权限请求，连接丢失清空全部权限与能力。

## GPUI 渲染

`Chat` 自身实现 `Render`，没有额外的观察者或事件转发层。`Chat` 内部的 `views` 保存与 transcript 对齐的 `Entity<MessageView>`；流式更新只更新变化的那条 `MessageView` 并重绘，保留其余消息视图。`MainScreen` 显示当前权限视图并管理设置/权限浮层。

窗口只有一个阅读器。用户 turn 得到一个浅色表面；agent 回答按文档排版。推理和工具调用默认折叠。正文居中在可读行宽（820 px，`READING_WIDTH`），容器填满窗口。

输入区是一个表面、一个动作位：空闲时发送，生成时停止，在 agent 确认 turn 结束前显示 `Stopping…` 且该位置禁用。输入框上方直接显示 agent 报告的 `SessionConfigOption`——模型、思考强度以及其他选项，每项一个控件；agent 不提供时就不显示。选择永远不会被乐观地应用：agent 的响应或更新通知会替换列表。选项来自 `session/new`、`session/load`/`session/resume` 的响应以及后续更新。

有两个浮层：权限弹窗和设置。它们构建在框架的对话框层上，捕获焦点、用 `Escape` 关闭并恢复焦点。权限选项就是 agent 给出的那些。

按键：`Ctrl+N` 新会话，`Ctrl+,` 设置（macOS 上 `Cmd+,`），`Enter` 发送，`Shift+Enter` 换行，`Escape` 关闭最上层浮层或取消正在运行的 turn。关闭浮层从不取消 turn。

## 状态与取消

`ChatStatus` 描述当前会话的连接/turn 状态。取消是一种状态：`Cancelling` 挡住第二次 Cancel 和第二个 prompt，只有 agent 确认该 turn 结束之后才回到 `Idle`。取消失败只在仍属于当前 turn 且会话仍处于 `Cancelling` 时报告错误并退回 `Executing`；过期的失败事件被忽略。配置变更处于 `Configuring`，直到 agent 的答案到达，prompt 会等待它。

会话任务与连接任务运行在 GPUI `BackgroundExecutor` 上，不阻塞窗口线程。`SessionTask::run()` 直接使用 SDK `ActiveSession`，不经过事件转发任务。

## 传输与生命周期

ACP 启动与初始化有 15 秒上限；关闭时要求 agent 取消正在运行的 turn、停止连接，并最多等 SDK 任务两秒，超时则取消任务，避免残留任务挂住窗口。子进程随连接一起清理。连接失败或协议失败只影响当前操作或当前会话，下次需要时重新连接。

Wings 没有自己的传输层、进程管理器或凭据；没有服务器、端口或密钥。Goose 自己的配置目录用于 provider 与默认模型，Wings 只通过标准 ACP 消费会话级配置。

## 运行验证

`just fmt-check`、`just check`、`just lint`、`just test` 从不启动真实 agent，也从不调用模型。测试通过本地 fake ACP peer（`src/chat/tests/testing.rs`）走真实 SDK 连接与 `ActiveSession` 路由，覆盖会话创建/加载/恢复、模型配置事务（含配置响应与更新通知的顺序）、权限队列、断线重连、草稿恢复与流式更新。会启动真实 `goose acp` 的测试默认被忽略，见 [agent.md](agent.md)。

## 刻意缺失的东西

工作区管理、对话树、分支、agent 池、多个并发 turn、PTY/SSH、PDF/Markdown/性能视图、插件系统、命令面板、JSON 布局、自定义运行时，以及可配置的快捷键。删除已存会话也刻意不在这里：历史是 Goose 的，由它移除。

Provider 与认证管理也是刻意不在的：凭据、provider 列表和全局默认模型都归 Goose，由 `goose configure` 配置；Wings 只通过标准 ACP 消费会话级配置。

## 使用 ACP SDK

Wings 是官方 SDK 之上的业务层，不是第二个协议客户端。凡是 ACP 已有类型的地方，就使用它：

- `SessionId` 标识当前会话；会话选择器与 `session/list` 已移除，但内部按 id 加载/恢复路径仍保留。
- `SessionConfigOption` 直接由 `Chat` 持有并渲染，不额外维护展示层结构。
- `ToolCall` 与 `ContentBlock` 保留结构化取值；`messages.rs` 的消息层保存 `MessageContent` 包裹并关联 ACP `MessageId`，对外发送与接收仍使用 ACP schema 类型。

**使用 `ActiveSession`。** 创建、加载和恢复会话通过 SDK 5.9 的 `SessionSetup` / `start_session()` 建立动态会话路由；每个活跃会话的 `SessionTask` 独占一个 `ActiveSession`，通过 `send_prompt_blocks()` 发送 prompt，通过 `read_update()` 读取更新和 `PromptResponse`。SDK 负责把 `session/update` 和权限请求路由到对应会话，不维护全局通知分发器或自研请求状态表。`session/load` 与回退加载时 SDK 缓存的重放通知由 `collect_replay()` 取出，避免加载响应前的历史丢失。

只实现当前需要的 ACP V1 能力，不提前实现 V2。协议面为：`initialize`、`session/new`、`session/load`、`session/resume`、`session/close`、`session/prompt`、`session/cancel`、`session/set_config_option`、`session/update`、`session/request_permission`。恢复策略见会话流程；关闭会话在支持时发送 `session/close`（包括丢弃过期创建结果）。没有后端专有 RPC 或协议字段。

### 提交：输入与附件

用户输入与支持性附件都是 ACP schema 的 `ContentBlock`，组装时输入在前，直接交给 `SessionCommand::Prompt`，没有额外的协议包装对象。命令与 skill 的解释属于 Goose，不属于 Wings。

被拒绝的提交会通过草稿恢复路径退回，但输入区只恢复文本部分，从不恢复附件文本。本地用户消息的 `Message` 记录组装后的 `MessageContent`，并用 `attachment_start` 作为 UI 折叠元数据：首块是用户输入，其后块放入折叠附件区域。历史回放按收到的内容显示；Agent 回传用户消息时通过 ACP `MessageId` 只补全本地消息身份，不重复追加文本。`MessageId` 是重建后的 transcript 局部标识，不得在恢复之间当作持久 id 使用。

### 可用命令

命令只走标准的 ACP 通知。当前 `SessionUpdate::AvailableCommandsUpdate` 被忽略，没有命令 UI 或命令列表；执行斜杠命令就是普通 prompt，由 Goose 解释。会话创建之前不会为了拿命令列表而提前创建会话。
