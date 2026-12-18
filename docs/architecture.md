# Wings 架构

Wings 是一个 Rust 2024 的包、一个窗口：一个安静的 ACP 客户端，用来阅读和继续 agent 对话。外部的 Goose 进程负责 agent 循环、provider、工具、上下文和会话持久化；Wings 负责窗口、它的交互状态，以及对话的呈现方式。GPUI Kit 0.12 提供 UI，官方 ACP SDK 2.2.0 提供协议。没有 Rig，没有 Bevy ECS，没有 Web 运行时，也没有自研的运行时层。

## 工作区

```
wings/
├── Cargo.toml            应用
├── crates/wings-agent/   agent 能力，不依赖 UI
└── src/                  窗口、聊天、设置
```

`wings-agent` 不依赖 GPUI、不依赖窗口、也不依赖 Wings 的数据目录。是应用依赖它，而不是反过来。这条边界由 Cargo 强制执行，所以在 agent crate 里误写 `use gpui_kit` 是编译错误，而不是评审时才会发现的问题。

## 分层

| 层 | 拥有 | 不得拥有 |
| --- | --- | --- |
| `wings-agent`（`crates/`） | ACP 连接、client、各个 agent、transcript、权限、模型值 | UI、窗口、应用的数据目录 |
| `src/follow.rs` | 在窗口线程之外等待 agent 运行时 | agent 状态 |
| `src/config.rs`、`keys.rs`、`theme.rs` | 设置、action、排版 | agent 或聊天逻辑 |
| `src/chat/` | 显示哪个 agent、新会话的起始模型、草稿 | ACP 调用、布局 |
| `src/screen/` | 绘制、用户输入 | 连接、agent 生命周期 |

- `crates/wings-agent/src/acp.rs`：与 ACP 有关的一切。一个活着的 `Connection`——SDK 的 `ConnectionTo<Agent>` 加上持有 `goose acp` 的任务——启动配置，以及权限与初始化处理。运行时直接通过连接发请求，两者之间没有第二层命令循环。这个模块之上的任何代码都不会点名某个协议方法。
- `crates/wings-agent/src/client.rs`：`AgentClient`，应用只启动一次的服务，以及它背后的 actor。它拥有一个线程、一个 Tokio 运行时和一个命令通道：业务通道。启动时不连接后端；第一次创建或打开会话时才打开连接，断开后下一次操作重新打开；请求由 actor 发出，结果回来时带着它所属的会话标记，所以协议自己的 request id 从不离开连接。
- `crates/wings-agent/src/agent.rs`：`Agent`，一个绑定固定 `SessionId` 的可克隆句柄，以及由运行时拥有的 `SessionState` / `SessionEntry`。会话创建成功后才返回 `Agent`；每个会话最多一个 agent，状态从 `Loading`、`Idle`、`Configuring`、`Executing`、`Cancelling`、`Disconnected` 到 `Closed`。`submit()` 在内部确定本轮消息起点并在结算时返回 `TurnResult`。调用方读 `snapshot()` / `transcript()` / `current()`，或跟随 `watch()`。
- `crates/wings-agent/src/model.rs`：`ModelConfig`——provider id、model id 和一个可选的思考强度。它是对后端默认配置的**可选覆盖**：空字段跟随后端，非空则通过标准 `session/set_config_option` 应用到会话。应用把自己的默认值存在哪里，是那个应用自己的事。
- `crates/wings-agent/src/submission.rs`：`Submission`，业务请求的内容：用户 `input` 加上支持性 `attachments`，两者都是 ACP schema 的 `ContentBlock`。`with_attachment()` 追加附件；运行时组装时输入在前。
- `crates/wings-agent/src/transcript.rs`：transcript，以及它对外公开的唯一类型——`Message`。`Transcript` 把流式 chunk 合并成由内容块组成的消息，并以 `Arc` 交出，所以一段回答无论正文、推理和工具调用如何交错，都是一条消息，读取只需一次引用计数。它本身保持私有：调用方读消息，永远不碰写入端。
- `crates/wings-agent/src/permission.rs`：按 Session 隔离的内部审批队列。每个会话同一时刻只有一个活动请求，快照直接发布 ACP 原始 `RequestPermissionRequest`。
- `src/model.rs`：从 Wings 的数据目录读 `model.json`，转成 crate 的 `ModelConfig`；文件不存在表示让 Goose 决定。
- `src/follow.rs`：在后台任务里等待 agent 运行时的通道，因为 GPUI 要求唤醒发生在窗口线程上。
- `src/config.rs`：Wings 自己的设置，只有外观。文件在平台数据目录（`WINGS_DATA_DIR` 可覆盖），文件读不出来时回落到默认值，而不是启动失败。
- `src/keys.rs`、`src/theme.rs`：action 的定义与绑定；初始排版和浅色/深色切换。
- `src/chat/mod.rs`：`Chat`，聊天的业务对象。它持有一个 `Agent`、该 agent 快照的一份副本、新会话的起始模型，以及屏幕要应用的草稿效果。它不拥有 transcript，也不拥有会话生命周期。
- `src/screen/`：`main.rs`（`MainScreen`：窗口与浮层）、`chat.rs`（`ChatScreen`：虚拟化 transcript 加输入区）、`message.rs`（`MessageView`，逐块折叠）、`permission.rs`、`picker.rs`（`SessionPicker`：分页的已存会话与 New session），以及 `settings/`（`SettingsScreen`，含 Models 与 Appearance 页）。

`screen` 不说 ACP，`wings-agent` 既不导入 Wings 也不导入 GPUI；`chat` 持有可选的 `Agent`，从不绘制。`MainScreen` 决定哪些浮层打开，不涉及协议：client 由 `main` 启动，把每个后端事件路由到它所属的 agent 或权限，并在应用退出时停掉运行时。

`wings-agent` 内部每个类型的结构与调用关系见 [`crates/wings-agent/README.md`](../crates/wings-agent/README.md)。

## 使用 agent

这一节完全不涉及 GPUI。最短的用法只需要三个对象：`AgentClient`、`Agent`、`TurnResult`：

```rust
let client = AgentClient::start_with(Launch::default())?;
let agent = client.create().await?;          // 跟随后端自己的配置

let result = agent.submit("hello").await?;
let answer = result.answer();                     // 本轮 Assistant 正文
client.shutdown().await?;
```

`TurnResult` 带有本轮的 `id`、`outcome` 和 `messages`，其中 `messages` 在结算时按本轮固定切片。
需要指定模型、独立工作目录或 MCP 时用 `client.create_with(options)`，`options` 可以是
`AgentOptions`（也可直接传 `ModelConfig`，它会转成 `AgentOptions`）；
`submit` 接受 `&str`、`String` 或带附件的 `Submission`，附件用
`Submission::text("...").with_attachment(...)` 追加。一次性执行用
`client.execute("hello").await?`，它在句柄释放时会照常关闭后端会话。

`crates/wings-agent/examples/chat.rs` 就是这个程序，并且能对着真实的 Goose 跑：

```sh
GOOSE_PATH_ROOT=... GOOSE_PROVIDER=... GOOSE_MODEL=... \
    cargo run -p wings-agent --example chat -- "hello"
```

两个 agent 可以在一条连接上跑在不同的 provider 和模型上，各有自己的会话和上下文。provider、凭据和全局默认模型都归 Goose：Wings 不读取也不修改它们，只在 `ModelConfig` 非空时把要求交给标准的会话配置项。

### 一个会话，一个 agent

`client.open("session")` 是显示已存会话的唯一途径，对同一个会话请求两次返回同一个 agent：每个会话最多一个 agent，且最多只有一个 `session/load` 在飞。第二个调用方加入已经在跑的那次加载，而不是另起一个。

丢失连接的 agent 会先回到 `Loading`，而不是直接去 `session/load`，所以不会有人在会话重新加载期间看到一个空闲的 agent，prompt 也会等会话就绪，而不是被拒绝。

### 模型是一次事务

新会话就是标准的 `session/new`（只有工作目录），随后通过后端报告的配置项依次选择 `provider`、`model`、`thinking_effort`，之后第一条 prompt 才发出。一步算作已应用，是当 agent *报告*了它，而不是当请求被接受：每次 `set_config_option` 之后，都要把报告出来的配置项与要求的值核对。无法应用的模型会被报告，prompt 被退回；之后的 prompt 会被拒绝，而不是跑在一个没人要求的模型上。agent 不提供的思考强度会被跳过并报告，不算致命错误。

断线的 agent 恢复会话时会重跑同一套事务；而被恢复的*已存*会话完全不套用模型：它跑在 Goose 保存的配置上。调用方在输入区做的选择从此成为该 agent 要求的状态，因此同样要经过核对。

### 调用方读到什么

一次状态变化只发布一个 `AgentUpdate`，它同时带着最新的完整状态和这次发生了什么：

```rust
pub struct AgentUpdate {
    pub revision: u64,
    pub agent: Arc<AgentSnapshot>,
    pub transcript: Arc<TranscriptSnapshot>,
    pub changes: AgentChanges,   // state_changed + transcript 变更列表
}
```

`snapshot()` 只读 Agent 状态，`transcript()` 只读对话，`current()` 一次拿到完整的
两者，`watch()` 持续监听。状态没变时 `agent` 复用上一次的 `Arc`，对话没变时
`transcript` 同理，所以一次流式 chunk 不会重建运行状态。

`watch` 只保留最新值，不保留历史版本：读取方记录 `last_revision`，`follows()`
为真时应用 `changes`，否则直接用 `transcript` 重建。`changes` 是增量渲染提示，不是
必达的事件日志。

`rejection()` 与 `rejections()` 支持草稿恢复，`completed_turns()` 与 `outcome()`
描述最近一次结算。

`submit()` 返回 `TurnResult`；它在结算时已经固定本轮的 `id`、`outcome` 与 `messages`，不依赖快照，也不依赖更新流。忙碌时再次提交会被拒绝；历史加载或后续提交不会改变已返回的切片。

### 释放、关闭、删除

这三件事分开处理。**释放（release）** 发生在没有任何 `Agent` 句柄让会话存活时。运行时释放它、丢弃它的权限弹窗、忘掉它的会话绑定，并在后端支持时尽力发送 `session/close`。**关闭（close）** 即 `Agent::close()`，要求 agent 空闲；它释放本地状态并把句柄置为 `Closed`（不可重用），后端支持时发送 `session/close`。**删除（delete）** 移除已存历史，那是 Goose 的文件，不是我们的——crate 永远不做。

运行时活到 `shutdown()` 或最后一个 `AgentClient` 被丢弃。ACP 初始化有上限；关闭时会排空已经投递的响应而不发后续请求，结算剩余的 turn，并清空权限。在缺少执行超时的前提下，只要传输仍然响应、而 prompt 没有终态响应，就仍需要后端确认的取消、断开或关闭才能了结。
## GPUI 之上

应用把两边桥接起来，而不让任何一边渗进另一边：

- `main` 在任何一帧绘制之前创建窗口要用的那个 agent，并交给 `MainScreen`；没有任何屏幕阻塞绘制线程。权限答复是异步进行的；快照变化时弹窗关闭。
- `src/follow.rs` 在 `cx.background_spawn` 里等待运行时的通道，因为 GPUI 要求窗口任务的唤醒发生在窗口线程上。
- `Chat` 只订阅一个 `AgentUpdate` 流，并保留最新的那份更新：状态、对话、变更提示在同一次 GPUI 更新里替换完毕。`ChatScreen` 只碰发生变化的那一条消息：追加的消息构建一个视图，更新的消息重绘并重新测量自己。`revision` 不连续时 `Chat` 发一次 `Reset`，让屏幕整体重建。没有东西按帧复制 transcript——交出的就是 agent 发布的那个 `Arc`。

## 界面

窗口只有一个阅读器，没有别的：没有菜单栏、标题栏装饰、状态栏、页脚或常驻导航。用户 turn 得到一个浅色表面；agent 的回答按文档排版。推理和工具调用默认折叠，直到被打开。正文居中在可读的行宽（820 px，`READING_WIDTH`），同时容器仍填满窗口，以便未来的视图使用整个宽度。

输入区是一个表面、一个动作位：空闲时发送，生成时停止，并在 agent 确认 turn 结束之前显示 `Stopping…` 且该位置禁用。

输入框上方是 agent 报告的会话选项——模型、思考强度，以及其他任何东西——每项一个控件，agent 不提供时就不显示。选择永远不会被乐观地应用：agent 的回答或它的更新通知会替换列表。这些选项来自 `session/new`、`session/load` 的响应以及之后的更新，所以会话不会在 agent 开口之前一片空白。过渡状态显示在旁边——turn 运行时是 `Generating…`，失败则是输入框上方的一行短文字，而不是全局横幅。一旦读者向上滚动，尾部跟随立即暂停，所以流式输出不会把正在读的段落拽走；回到底部则恢复跟随。

有三个浮层：权限弹窗、设置和会话选择器。它们全部构建在框架的对话框层上，因此会捕获焦点、用 `Escape` 关闭并恢复焦点。权限选项就是 agent 给出的那些。选择器通过 `client.list_sessions(ListSessionsRequest)` 逐页取会话，按标题或 id 过滤，并在后端给出 cursor 时提供 Load more。

按键：`Ctrl+N` 新会话，`Ctrl+P` 会话选择器，`Ctrl+,` 设置（macOS 上 `Cmd+,`），`Enter` 发送，`Shift+Enter` 换行，`Escape` 关闭最上层浮层或取消正在运行的 turn。关闭浮层从不取消 turn。在选择器里，`Up`/`Down` 移动高亮，`Enter` 打开会话，搜索框只隔一个 `Tab`。agent 忙碌时选择会话会被拒绝并说明原因，不会打断正在运行的 turn。

启动排版在启动时应用一次：正文 16px，界面文字与代码 14px，圆角 8px，跟随系统的浅色/深色模式。外观设置可以改模式和正文字号，并被记住供下次运行使用。

## 状态

`AgentStatus` 是单个 agent 的连接/turn 状态：`Loading`、`Idle`、`Configuring`、`Executing`、`Cancelling`、`Disconnected`、`Closed`。每个 `Agent` 创建成功即拥有会话，默认处于 `Idle`；`Closed` 是终态。

取消是一种状态，不是一条通知：`Cancelling` 会挡住第二次 Cancel 和第二个 prompt，只有当 agent 用 `Finished` 确认该 turn 之后，agent 才回到 `Idle`。取消失败会报告错误并把 agent 当作已断开，而不是假定它停了。配置变更处于 `Configuring`，直到 agent 的答案到达，prompt 会等待它。

屏幕只持有自己的 UI 状态（草稿、滚动、折叠），并通过它们观察的句柄行事：`ChatScreen` 观察 `Chat`，`MainScreen` 显示当前 agent 的权限视图。`Chat` 持有 `Agent` 和它快照的副本；`MainScreen` 决定打开哪个浮层，并应用 chat 报告的草稿效果。agent 运行时和窗口是两个线程，中间是通道，从不共享状态。

prompt 有自己的生命周期。agent 保存它已接受但尚未投递的 prompt，在会话和模型就绪时投递它。创建、加载或配置失败会把 prompt 放回快照的 `rejection()`，于是调用方恢复文本，而不是把它发到别处。连接断开时已经投递出去的 prompt 不会重试：agent 把结果标记为未知，因为 Goose 可能已经执行了该轮的一部分。

模型是在第一条 prompt 之前应用的一次事务。`ModelConfig` 的非空字段全部通过标准的 `session/set_config_option` 应用（provider、model、thinking_effort 各一项）；三个字段都为空时一步都不做，直接按后端的默认配置发 prompt。每个配置步骤都必须在下一个步骤和 prompt 之前结算——并且被*报告为已应用*。无法应用的模型会被报告，之后的 prompt 会被拒绝，所以不会有东西跑在没人要求的模型上；agent 不提供的思考强度会被跳过并报告。被恢复的会话保留 Goose 随它保存的模型和目录；丢失连接的 agent 会重新应用它创建时的模型，而已存会话会在列表为它报告的目录里恢复，而不是应用恰好所处的那个目录。

断开连接会保留会话 id：下一条 prompt 会重新加载那个会话，而不是另起一个，因为 agent 可能已经执行了丢失那轮的一部分。如果加载失败，prompt 会退回，而 `Ctrl+N` 用于刻意开启一个全新的 agent。

权限住在按会话隔离的内部队列里。会话正在加载或没有归属时收到的请求会被取消。每个会话的活动请求通过 `AgentSnapshot::permission()` 暴露为 ACP 原始 `RequestPermissionRequest`，通过 `Agent::resolve_permission()` 答复。会话和 `PermissionId` 都必须匹配，所以过期的弹窗无法答复替换它的那个请求。取消一个 turn 只丢弃该会话的请求；连接丢失则全部丢弃。

## 传输与生命周期

Wings 启动时只创建客户端和空白聊天，不连接后端，也不拉起 `goose acp`；第一次发送消息创建会话时，运行时才建立连接并拉起 `goose acp`；之后连接断开时，下一次需要后端的操作会重新建立连接。启动、管道、stderr 捕获和退出清理都归 SDK，所以 Wings 没有自己的传输层、进程管理器或凭据；没有服务器、端口或密钥。

分页失败显示在选择器里并保留 cursor，可以重试：历史查询失败说明不了连接的状态。

一个后台线程跑一个 Tokio 运行时、连接和 actor。窗口通过一个命令通道与它对话并读取快照与事件；actor 通过 SDK 的 `ConnectionTo<Agent>` 与 agent 对话。请求是 spawn 出去的，从不在 actor 里 await，所以 turn 运行期间权限弹窗、取消或第二个 agent 都能继续被服务。每个结果回来时都带着它所属的 agent 或会话；协议的 request id 留在连接内部。

SDK 的处理函数里什么都不等。权限处理函数转发请求然后返回，对人的等待发生在它自己的任务上——一个会等待的处理函数会挡住它后面所有消息。同样的规则也解释了为什么 prompt 是作为请求 spawn 出去，而不是在 actor 上 await。

失败的请求（被拒绝的加载、不支持的能力、agent 无法满足的 `session/new`）会报告给发起它的 agent，并保持连接存活；只有传输失败才终结连接，此时运行时会标记所有 agent 为断开、把从未发出的 prompt 退回，并在下次有需要时打开新连接。

退出时要求 agent 取消正在运行的 turn、停掉连接，并把运行时关闭压在两秒，这样残留任务无法挂住窗口；子进程随连接清理。

`AgentClient` 由 `main` 在任何窗口之前创建一次，并在应用退出的观察者里停掉运行时。

## 刻意缺失的东西

工作区管理、对话树、分支、agent 池、多个并发 turn、PTY/SSH、PDF/Markdown/性能视图、插件系统、命令面板、JSON 布局、自定义运行时，以及可配置的快捷键。每一项都要等单视图体验稳定。删除已存会话也刻意不在这里：crate 负责释放和关闭，历史是 Goose 的，由它移除。

Provider 与认证管理也是刻意不在的：凭据、provider 列表和全局默认模型都归 Goose，由 `goose configure` 配置；Wings 只通过标准 ACP 消费会话级配置。

启动、限制和验证见 [agent.md](agent.md)。

## 使用 ACP SDK

这个 crate 是官方 SDK 之上的业务层，不是第二个协议客户端。凡是 ACP 已有类型的地方，crate 就使用它：

- `SessionId` 与 `SessionInfo` 在应用里标识会话。列表保留标题、工作目录和附加目录。
- `SessionConfigOption` 暴露报告出来的值和候选项。`src/chat` 把它们适配成输入区需要的形态。
- `ToolCall` 与 `ContentBlock` 保留结构化取值；transcript 的消息层保存自己的 `MessageContent` 包裹，但对外发送与接收仍使用 ACP schema 类型。

有两个 SDK 决策记录在此，因为它们会被反复问到：

**不使用 `ActiveSession`。** 它的 `send_prompt` 只收文本、也只保留 stop reason，而且它的动态消息路由位于本 crate 为路由所有会话通知而注册的全局 `on_receive_notification` 处理器*之后*。采用它就要放弃多模态 prompt、完整的 `PromptResponse` 和全局路由器。`ConnectionTo` 给出了 crate 需要的一切，而不必付出这些代价。

**历史回放仍然是我们自己的。** `RestoreSessionBuilder` 安装路由并在失败时清理，但它没有暴露“历史结束”的边界，也没有 drain。只在加载成功时提交 transcript、并把历史排除在下一条 prompt 的输出之外，需要我们自己的缓冲区；协议路由是 SDK 做得好的部分，而在这边它就是一条通知通道。

这个 crate 不再是自己的一套协议客户端。第二套命令系统已经消失：没有 `Backend`，没有 `Command` 枚举，没有 `dispatch`，没有为挂起的创建和加载维护的 `RequestId` 表，也没有针对 SDK 回复的 `SessionEvent` 词汇。一个连接就是 `ConnectionTo<Agent>` 加上拥有它的任务；运行时自己发送 `NewSessionRequest`、`LoadSessionRequest`、`PromptRequest`、`SetSessionConfigOptionRequest`、`CancelNotification` 和 `CloseSessionRequest`，并读取带类型的响应。它无法等待的结果会打上所属 agent 或会话的标记，这是 crate 需要的唯一关联方式。权限队列保留了下来，因为它不是协议管道；provider、默认模型和 slash 命令查询那几个专有 request 都已删除，凭证与默认模型只在 `goose configure` 里配置，命令列表只走后端的标准 `session/update` 通知。

一个 transition 携带事件、一个 rejection，以及**至多一个** ACP 请求。正是这条不变式让 actor 的循环是一个循环而不是一个队列：发布状态、发出那一个请求，而该请求引发的东西就是下一个 transition。旧的 `Vec<Action>` 及其合并能表达出任何 transition 都产生不了的序列。

### 只使用 ACP V1

Wings 只实现当前需要的 ACP V1 能力，不覆盖整个规范，也不提前实现 V2。全部协议面是这十个方法：

| 方向 | 方法 | 职责 |
| --- | --- | --- |
| Client → Agent | `initialize` | 初始化连接 |
| Client → Agent | `session/new` | 创建会话 |
| Client → Agent | `session/load` | 恢复会话 |
| Client → Agent | `session/list` | 分页查询会话 |
| Client → Agent | `session/close` | 关闭会话 |
| Client → Agent | `session/prompt` | 提交输入 |
| Client → Agent | `session/cancel` | 取消执行 |
| Client → Agent | `session/set_config_option` | 会话配置 |
| Agent → Client | `session/update` | 对话、命令与配置更新 |
| Agent → Client | `session/request_permission` | 权限确认 |

没有任何后端专有 RPC 或协议字段：`initialize` 不带自定义 client meta，`session/new` 不带 `_meta`，命令列表只来自 `session/update`。`Capabilities` 检查仍然保留——SDK 里可选的能力既不代表每个后端都支持，也不代表它们都已经稳定。

不在本次范围内、也不预留抽象：`authenticate`、文件系统与 Terminal RPC、Session Modes、ACP V2、Provider 扩展、Fork/Rewind 扩展、自定义 JSON-RPC。

### 消息顺序与连接代际

通知和响应在每条连接上走**同一条**通道，响应侧由 SDK 的有序回调（`on_receiving_result`）填充，而不是由某个 await `block_task` 的任务填充。ACP 保证一个 turn 的最后一个 chunk 排在结束它的响应之前，而 SDK 允许回调在它派发该响应之后的内容之前运行；两条通道加一个 `select!` 会丢掉这个顺序，于是 `TurnFinished` 到达时 transcript 可能还缺最后一个 chunk。

请求是在**运行时任务上**交给 SDK 的，早于同一 transition 引发的后续动作，只有对答案的等待发生在别处。一个连发请求一起包办的 `tokio::spawn` 会让“已接受”意味着“任务已创建”，而一个取消可能越过它本要阻止的那条 prompt。

每条连接拥有自己的通道。连接被替换时，它的通道被丢弃，所以来自旧连接的迟到结果——失败的模型变更、断开之后才结束的 turn——无法触碰新连接正在构建的 agent 状态。既不需要 request id，也不需要代际号：通道*就是*代际。

连接消失时正在运行的 turn 以 `TurnOutcome::Interrupted` 结束（`completed_turns` 递增，并发出 `TurnFinished` 事件），无论运行时是先注意到传输关闭，还是先看到挂起请求以 `is_incoming_transport_closed` 失败。没有人去等一个不可能到来的答案，而 `is_unknown()` 表明结果未知，而不是空。

### 迟到的答案能做什么、不能做什么

答案可能在请求它的东西消失之后才到——Goose 为某个业务已释放的 agent 创建完成的会话、所属 agent 已被丢弃的加载、因连接关闭而失败的请求。这些都在读取结果的地方处理，而不是靠一套生命周期框架：

- 为已不存在的 agent 创建的会话会被**关闭**，而不建立索引；
- 加载只会应用给正在等它的那个 agent，所属 agent 已消失的加载被丢弃；
- 失败的响应只会对仍然存在的 agent 执行 `abandon`。

注册 SDK 有序响应回调失败时，会作为发送失败上报而不是被忽略，这样答案永远无法投递的请求不会显得像被接受了。

传输关闭时，运行时先让连接任务结束，再读取它排队的一切。SDK 只有在派发循环——也就是运行响应回调的东西——结束之后才从连接返回，所以恰在管道关闭前得到答复的 turn 是*已完成*，而不是被中断。2.2.0 版 SDK 只为自己发起的有序请求关闭剩余的注册窗口（`prepare_request` 尚未公开）；升级 SDK 是重新审视这一点的地方。

### 每个会话一次加载，每个请求一个归属者

关闭已释放会话过去被委托给一个任务，这可能把 `session/close` 排到同一会话之后的 `session/load` 后面。现在它在运行时任务上提交，答案被 `detach`，和其他运行时不必等待的请求一样。

历史仍在流式到达的会话不能被替换：流属于会话，而不属于请求它的 agent，并且历史通知不携带任何能区分两个流的 id。加载运行时第二个 agent 请求同一会话，会成为它的*后继者*：加载继续填充它一开始的缓冲区，后继者在第一个结束时启动自己的加载，而第一个的历史被丢弃——`Loading` 同时持有 `agent`（谁请求的，如果它还在）和 `waiting`（下一个是谁）。

### 提交：输入与附件

`Submission` 把用户 `input` 与支持性 `attachments` 分开。两者都使用 ACP schema 的 `ContentBlock`。运行时只组装一次，输入在前，转换成 ACP 的 `PromptRequest`。命令与 skill 的解释属于 Goose，不属于 Wings。

延迟的拒绝会在 `SubmissionRejection` 里退回整个提交，但输入区只恢复 `input_text()`，从不恢复附件文本。

transcript 记录组装后的内容，并把原始提交保留为 `Option<Arc<Submission>>`。Chat 把本地用户输入内联显示，并把附件放进一个折叠区域。历史回放是 `submission: None`，按收到的样子显示原始内容；它无法还原输入与附件的划分。`MessageId` 是重建后的 transcript 局部标识，不得在恢复之间当作持久 id 使用。

### 可用命令

命令只走标准的 ACP 通知。应用从 `AgentSnapshot::available_commands()` 读取 `schema::AvailableCommand`，并通过 `Agent::watch()` 观察变化。更新会整体替换列表；`session/new` 或 `session/load` 的响应到达之前收到的通知按会话暂存，随后随会话一起发布；断开连接会清空活列表。

会话创建之前没有命令列表：Wings 不会为了拿一份命令而提前创建会话。执行斜杠命令就是普通的 `session/prompt`。
