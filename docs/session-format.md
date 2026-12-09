> Historical Rig format documentation. Wings now uses Goose-owned sessions via ACP;
> it does not parse or migrate this format. See [architecture.md](architecture.md).

# 会话存储

Wings 使用 rig-harness / rig-memory 的原生会话存储，不再定义自己的 JSON 快照格式。

默认位置为 `RIG_HOME/sessions/<session-id>/`，未设置 `RIG_HOME` 时使用 `~/.rig`。界面底部显示当前 ID；将该 ID 填入顶部输入框后点击 Open session 恢复。Ctrl+N 新建会话，切换前由 harness 停止并保存旧会话。

旧实验格式 `schema_version: 1` 的 Wings JSON 文件不再支持导入，也不会自动覆盖或转换为 Rig 会话。迁移只删除代码，不删除用户现有文件。

模型、消息、工具调用及恢复语义由上游 Rig 管理。Wings 的 Row / Presentation 只是跨线程的展示投影，不是持久化格式。
