# 智能体

Wings 按需打开连接：启动时只创建空白聊天，第一次发送消息时才创建初始会话并拉起 `goose acp`；之后连接断开时，下一次需要后端的操作会重新建立连接。进程归 SDK 管——启动、管道、stderr 捕获、退出清理——所以 Wings 自己不实现任何传输层。

```sh
nix develop
just agent-configure    # 这台机器从未跑过 Goose 时执行一次
just run
```

没有服务器、端口或密钥。Wings 需要 `PATH` 上有 `goose` 二进制（devShell 提供了），以及 Goose 里已配置的 provider。打包版本会让 `AcpAgent` 指向随包附带的二进制——见 `crates/wings-agent/src/acp.rs` 里的 `agent_config()`。Goose 用它自己的配置目录（默认 `~/.config/goose`，`goose configure` 就写在那里）。Wings 不再覆盖这个位置：只有环境里显式设置了 `GOOSE_PATH_ROOT` 时才把它传下去。`WINGS_DATA_DIR` 只影响 Wings 自己的 `config.json` 与 `model.json`。

## 第一条消息发生了什么

应用启动时只显示空白聊天，不发起 `session/new`。第一次发送消息时才通过 `session/new` 创建绑定会话的 agent，`Agent` 从创建成功起就有确定的 `SessionId`，随后发送这条消息。创建后，`ModelConfig` 里非空的 provider、model、thinking_effort 依次通过标准的 `session/set_config_option` 生效；第一步 prompt 必须等到模型配置事务结束。若配置被拒绝，错误显示在输入框上方，**草稿会回来**，所以输入的内容不会丢。连接断开后下一次操作会重新加载或重建会话。

## 选择模型

provider、凭据、provider 列表和全局默认模型都归 Goose，用 `goose configure` 配置。Wings 只认一个自己的文件 `model.json`，放在数据目录里（`WINGS_DATA_DIR`，否则是与 `config.json` 同级的平台数据目录）：

```json
{ "providerId": "openai", "modelId": "gpt-5", "thinkingEffort": "high" }
```

每个字段都是可选的，含义是**对 Goose 默认配置的覆盖**：字段为空跟随后端，非空则由标准 `session/set_config_option` 应用到会话（断线恢复时会重新应用）。没有文件、文件为空，或文件里什么都没指定，都表示“让 Goose 决定”：新会话按 Goose 自己的配置启动，输入区显示该会话实际在用什么。在输入区选定的模型会带到下一次 `Ctrl+N`。会话无法应用的模型会被报告出来，而不是被悄悄替换成默认值。

## 已实现的基线

初始化、新建会话、prompt、取消、文本与推理流、工具卡片、通过弹窗批准/拒绝权限、通过分页的 `session/list` 列出会话（如果后端声明支持）、从选择器按会话 ID 加载，以及输入区里的会话配置项（模型、思考强度）。执行 prompt 期间不会阻塞接收 Cancel 或权限选择；被拒绝的命令会报错，但不会断开连接。

关闭时要求 agent 取消正在运行的 turn、断开连接，并把等待上限压在两秒，避免残留任务挂住窗口；子进程随连接一起清理。

空闲时按 `Ctrl+,`（macOS 上是 `Cmd+,`）打开原生设置对话框。外观设置切换浅色/深色和字号，不会启动 agent，并会被记住供下次运行使用。设置里没有模型或 provider 页：这些配置只属于 Goose。

未实现：重命名或删除已存会话、搜索 agent 尚未列出的会话、同时存在多个会话、切换不同的 agent。会话切换只在 agent 空闲时允许：turn 运行、取消或配置期间选择器会拒绝，并说明原因。连接断开后会话保留：下一条消息会重新加载它，并且绝不重放丢失的那条 prompt，因为 Goose 可能已经执行了该轮的一部分。

## 验证

`just fmt-check`、`just check`、`just lint`、`just test` 从不启动 agent，也从不调用模型。UI 集成测试覆盖：启动时保持空白且不访问 agent、第一次提交才创建会话并发送、输入区提交、忙碌 turn 期间保留输入、Stop 取消、权限答复与队列、断线后重连、历史加载失败会恢复草稿、成功加载替换当前对话、列出并重新打开已存会话、过期事件隔离、关闭浮层而不取消 turn、消息身份保持、以及尾部跟随的暂停。

下面这些会启动真正的 `goose acp` 二进制，默认被忽略：

```sh
cargo test -- --ignored --nocapture
```

被忽略的测试分两类配置要求：`an_agent_runs_on_the_configuration_goose_already_has` 只需要 Goose 已经配置好（`goose configure` 或环境变量），验证零覆盖、纯跟随后端默认配置；需要显式指定模型的那几条（`an_agent_runs_a_turn_on_a_real_goose` 等）则要求 `GOOSE_PROVIDER` 和 `GOOSE_MODEL`，缺失时会打印 `skipped` 而不是失败。其余 ignored 测试覆盖 agent 在 `session/new` 上报告的配置项和有请求挂起时的限时关闭。

仍需人工验证：对真实工具调用的权限互操作、live turn 期间的取消、以及 turn 进行中 agent 崩溃。

## agent crate

agent 做的事情都在 `crates/wings-agent` 里，它不依赖 GPUI：ACP 连接、client actor、各个 agent、权限队列和 transcript。Wings 依赖它，反过来不成立，这由 Cargo 强制。

v1 的公共 API 只讲 ACP V1，没有任何后端专有 RPC。它有两个服务句柄：`AgentClient` 负责运行时与会话创建、打开和查询；`Agent` 负责 turn、快照、会话配置和权限决策。公共签名直接使用 SDK 的 `wings_agent::schema` 类型（`SessionId`、`ContentBlock`、`SessionConfigOption`、`AvailableCommand` 等），不再维护一套重复的领域类型。provider 与凭据由 Goose 管理，Wings 既不读取也不修改它们。权限出现在拥有它的那个 `AgentSnapshot` 上，通过 `agent.resolve_permission()` 答复。一次状态变化发布为一个带 revision 的 `AgentUpdate`（`agent.watch()`），它同时带着 `AgentSnapshot` 与 `TranscriptSnapshot`。

同一个 crate 可以脱离窗口使用：

```sh
GOOSE_PATH_ROOT=... GOOSE_PROVIDER=... GOOSE_MODEL=... \
    cargo run -p wings-agent --example chat -- "hello"
```

对于支持图像的后端和模型，在 prompt 之前传 `--image ./picture.png`。`client.capabilities().await` 只初始化 ACP，不创建会话也不发送 prompt。能力同样可以通过 `agent.snapshot().capabilities()` 读取，并在连接结束时清空。如果 ACP 没有声明支持，图像、音频和内嵌资源块会在派发前被拒绝。协议层支持并不保证模型支持。

`cargo test -p wings-agent` 同样不需要 UI。会启动真实 agent 的测试和应用的测试一样被忽略；用 `GOOSE_PATH_ROOT`（以及模型路径所需的 `GOOSE_PROVIDER`/`GOOSE_MODEL`）运行，如上所述。

## 拆分带来了什么变化

agent crate 把过去混在一起的三件事分开：

- **释放（release）**——没有 `Agent` 句柄残留时，运行时释放该会话的状态、挂起请求和权限弹窗，并在后端支持时尽力关闭会话。
- **关闭（close）**——`agent.close().await` 要求 agent 空闲；成功后该 `Agent` 进入 `Closed`，不能再用于提示，本地状态释放且后端收到 `session/close`（若支持）。
- **删除（delete）**——移除已存历史。这里永远不做；那是 Goose 的文件。

一个已存会话最多只有一个 agent：`client.open()` 调用两次返回同一个，且只为它跑一次 `session/load`。丢失连接的 agent 会先回到 `Loading` 再重新加载，所以在会话被取回期间不会有东西看起来是空闲的。

用 `client.list_sessions(request)` 直接发送 `schema::ListSessionsRequest` 并拿回 `schema::ListSessionsResponse`；`cwd` 过滤、首页 cursor 与翻页条件都由调用方原样携带。

ACP 启动有 15 秒上限，包含初始化。连接清理最多等 SDK 任务两秒，超时则 abort。这不是针对单个 turn 的超时。

模型是一次事务：每一步之后都拿 agent 报告的结果核对，断线的 agent 恢复时会重跑。只有报告出来的配置项与要求的一致，prompt 才会发出。被拒绝的请求留在快照里，即便经历 `Resync` 之后也能用来恢复草稿。

用 `agent.submit(submission).await?` 直接等待并返回该轮的 `TurnResult`，不需要再读 transcript 猜测归属。`TurnResult` 包含本轮的 `id`、`outcome` 与在结算时固定下来的 `messages`，`answer()` 提取本轮 Assistant 正文（过滤 Thinking 和 Tool）。一次性任务用 `client.execute(submission).await?`，它创建临时 agent、执行一轮并返回 `TurnResult`。只在合适的时候重试：`Rejected` 表示提交确定没有发出；`Interrupted` 表示执行结果未知。取消用 `agent.cancel().await?`。

transcript 是共享的，不是复制的：`AgentSnapshot::messages()` 交出的就是 agent 发布的那个 `Arc`，所以流式到达的一个 chunk 只让屏幕上的一条消息视图更新，而不是复制整段历史。
