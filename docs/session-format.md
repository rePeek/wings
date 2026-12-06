# Wings 会话格式

会话由 `wings-session` 拥有，使用原生 JSON 快照：`schema_version: 1` 与 `session` 对象。Session 包含身份、配置、不可变消息条目和显式 head；每个 Entry 保留父条目关系，形成 Conversation Tree。

`storage::load` 加载并校验整个图；`storage::save` 校验后原子替换快照。消息保留 role 和任意嵌套 JSON 字段。具体约束见 [wings-session](../crates/wings-session/README.md)。

Viewer 只打开 Wings `.json` 文件，显示保存 head 的历史路径。已转换并保存为 Wings 格式的会话不受运行时删除影响。Pi 历史 JSONL 不再支持直接打开，也不提供兼容层。

Context 投影和从任意分支继续对话属于后续 RIG-2，不改变现有 Session Tree 核心结构。
