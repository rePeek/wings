# Wings 与 Rig

Wings 是 rig-harness 的 GPUI 桌面前端，与 rig-tui 并列，不依赖终端 UI。

## 边界

- crates.io：`rig-harness 0.47.2`、`rig-basics 0.47.2`（禁用 `tui`）。`../rig/` 只供阅读源码，不参与构建。
- Harness / rig-ecs / rig-memory 拥有 Agent、上下文、执行、模型连接和会话存储。
- `src/runtime.rs` 在后台线程运行 harness，通过命令和有界展示快照连接 GPUI。
- `src/wings_app.rs` 拥有输入、选择、错误与窗口操作；`src/view/` 拥有消息行实体和虚拟滚动。
- 不再维护 wings-llm、wings-session 或 Wings JSON 格式，不实现第二套 Agent Loop。

## 当前功能

- 发送与流式展示，Esc 停止；运行中发送沿用 Rig 的 Steer 语义。
- `/model` 模型列表与 `/model vendor/model`，普通问题的选择、文本回答、取消。
- Read / Edit / Write / Shell 工具；修改文件和 shell 调用执行前询问用户，拒绝不执行。
- 新建会话、按 Rig Session ID 打开；切换前退出并保存旧运行，再启动目标会话。
- 消息虚拟化、原生结构化内容保留（文本之外的块暂以 JSON 代码块显示）。
- 退出请求交给 harness，GPUI 的退出钩子等待后台结束。

## 尚未覆盖

- 密钥输入、登录 UI、带预览的会话浏览器、多会话同时运行。
- 原生图片、专用工具卡片和 Diff 展示；当前结构化块使用可检查的 JSON 降级展示。
- 复杂多行提问、picker 树形层级/预览、插件自定义 TUI 渲染扩展。
- MCP、Skills、Subagent、研究策略与插件配置 UI。

这些是前端能力扩展，不应恢复独立 LLM / Session 层。真实模型、工具执行与系统窗口交互仍需人工验收。
