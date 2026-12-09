> Historical Rig viewer design. The retained views now receive ACP-backed
> presentation state. See [architecture.md](architecture.md) for the current design.

# 桌面前端

运行：`nix develop --command cargo run`。Provider 凭据和 Rig 配置沿用上游环境与 `RIG_HOME`，不要在提示词里输入密钥。

- 输入消息，Enter 或 Send 发送。工作中发送会引导当前执行；Esc 或 Stop 停止。
- `/model` 打开模型选择；选择后点击 Confirm。也可输入 `/model vendor/model`。
- 问题显示在输入区上方；选择一个或多个选项后 Confirm，支持文本的问题可在输入框补充。Cancel / Esc 取消。
- New session / Ctrl+N 新建；输入已有 Session ID 后 Open session 恢复。
- 会话记录使用虚拟列表；向上滚动阅读历史，使用列表的跳到底部按钮恢复跟随。

文本渲染为 Markdown，非文本原生块暂以 JSON 代码块展示，避免丢失推理、工具参数和结果。密钥 picker 暂不接受输入，请使用 Rig 终端完成登录。

验证：`cargo check --all-targets`、`cargo test`、`cargo clippy --all-targets -- -D warnings`。自动测试不调用付费模型；真实模型、工具审批以及桌面窗口需要单独人工测试。
