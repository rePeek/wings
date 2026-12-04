# Session 数据格式研究

状态：研究结论与模型建议，不是已实现的 wings-session API。
本次只检查安装包源码并运行合成输入；未读取 ~/.pi，也未调用模型。

## 固定基准与复现

基准为已安装的 `@earendil-works/pi-coding-agent` **1.6.0**，Session 格式版本 **3**。
研究对象：

- `dist/core/session-manager.js` 与 `.d.ts`
- `dist/core/messages.js` 与 `.d.ts`
- `dist/core/sdk.d.ts`
- `node_modules/@earendil-works/pi-ai/dist/types.d.ts`

运行独立的官方行为检查（参数为安装包根目录，不是用户配置目录）：

```sh
node research/pi-session/check.mjs /path/to/pi-package
```

脚本检查包名、版本及两个实现文件的 SHA-256；基准变化必须先人工复核，
不能自动更新期望值。它只导入官方函数并使用合成数据，不启动 Agent。
当前 10 项检查通过。**这不代表 Wings 导入/导出或 Rust Context 构建已实现。**

## 三个必须区分的层次

1. **原始 Entry**：完整 append-only 历史，包含其他分支和纯元数据。
2. **Session Context / AgentMessage**：当前路径经过压缩和 Context Edit 后的投影。
3. **模型输入 Message**：经过 `convertToLlm()` 等转换后的消息。

例如 `custom_message` 在第二层变成 `role: custom`，第三层才转成 user。
`bashExecution` 在第二层仍然存在；`excludeFromContext: true` 在第三层被过滤。
`custom` Entry 则与 `custom_message` 完全不同：它不贡献模型消息。
扩展仍可能进一步改变实际请求，因此官方投影等价不等于提供方请求完全相同。

## Header 与历史树

Header 独立于 Entry：`type=session, version, id, timestamp, cwd, parentSession?`。
原始额外字段必须保留，`parentSession` 是来源路径，不是树中的 parent ID。

Entry 公共字段为 `type, id, parentId, timestamp`。Entry 时间是 ISO 字符串，
消息自己的 timestamp 通常是数字毫秒，不能混成同一种序列化形式。

- Pi 的 Entry ID 通常为 8 位十六进制，也可能回退为完整 UUID。
- Wings 新 Session ID 可以用 UUID；**导入 Pi 的 Session/Entry ID 不能强制解析为 UUID**。
- EntryId 应为保留原值的字符串 newtype，新增记录可生成 UUID 字符串。
- Session 导入若分配新的 Wings UUID，必须另外保留 Pi 来源 ID 和 Header。
- parent 连接一条历史路径；文件的物理顺序记录追加顺序，不等于当前路径。
- 默认恢复 Head 是最后一个 Entry，显式 `null` 表示根之前的空路径。
- Pi JSONL 没有单独持久化 leaf/head 字段，内存中移动 Head 不会追加记录。
  Wings 自有存储必须明确保存 Head，不能保存后又默认为最后一个 Entry。
- 官方未知 leaf ID 会回退到最后一个 Entry；Wings 应对未知 Head 返回错误。
- 导入应检测重复 ID、缺失父节点、环及无效 Head，不能照搬无保护遍历。
  可诊断的原始数据保留与可执行 Context 验证是两个不同的要求。

## Pi 1.6.0 的 Entry 类型

| type | 语义 / 投影行为 |
| --- | --- |
| `message` | 完整 AgentMessage，不能只保存文本 |
| `model_change` | 更新 provider/modelId |
| `thinking_level_change` | 更新 thinkingLevel |
| `compaction` | 压缩摘要、保留边界和可选 systemMessage 检查点 |
| `branch_summary` | 投影成 branchSummary 消息；fromId 是来源，不是第二条 parent 边 |
| `custom_message` | 扩展注入消息，参与投影；display=false 不表示排除 Context |
| `context_edit` | 在当前分支修改更早 Entry 的 Context 贡献，不改原始记录 |
| `custom` | 扩展状态，不贡献消息 |
| `usage` | 用量记录，不贡献消息 |
| `label` | 节点标签，不贡献消息 |
| `session_info` | 名称等元数据，不贡献消息 |
| 未知 type | 原样保留；当前官方投影忽略，但未来语义不可据此推断 |

导入文件中的未知 Entry 不应被丢弃。对于新版本及 Wings 自有、尚无投影实现的
Merge/Squash，执行路径必须报告不支持，而不是静默忽略后继续执行。

## Context 构建的准确规则

1. 从指定 Head 沿 parent 到根，反转得到路径。
2. 沿**完整路径**恢复 model/thinking，默认 thinking=`off`、model=null。
   Assistant 消息的 provider/model 也会覆盖 model，不只是 model_change。
3. 找到路径上的最后一个 compaction。
4. 如果有压缩：先贡献该 compaction 的 systemMessage（若有）及摘要，
   再保留压缩前从 firstKeptEntryId 开始的记录，最后接压缩后的记录。
   压缩前保留区中的 system 消息不再贡献。
5. 保留区中的旧 compaction Entry 可能仍在，但不重复贡献检查点或摘要。
6. 只在压缩后的有效 Entry 集合中收集 context_edit；同目标的最后一条获胜。
7. replacement=null 会完全移除目标的 Context 贡献；其他替换只修改 content，
   保留 role、toolCallId、provider、usage 等元数据。
8. Assistant/toolResult 的字符串 replacement 转成 text block 数组。
   内容替换仅作用于 user/assistant/toolResult/custom；对其他角色不替换内容。
9. 返回结构化消息及 model/thinking。不要提前套用最终 LLM 转换。

重要边界：某条 Context Edit 被最新 compaction 摘要掉之后，不再继续应用它。
不能先全局修改原消息，再做压缩投影。原始消息缺失 content 的兼容归一化也只能
发生在投影中，不能反向修改原始数据。

## 建议的 Wings 数据模型

只明确语义边界，此处不冻结代码 API：

- `Session`：Wings UUID、名称、创建时间、执行配置、完整 Entry 集合、显式 Head。
- `Entry`：稳定字符串 ID、可空 parent、原始时间、kind 与额外字段。
- `Message`：role 字符串 + flatten JSON 字段；保留完整嵌套内容和未知角色。
- `SessionConfig`：cwd、directories、模型、thinking、tools、skills、extensions。
- `ModelId`：至少区分 provider 与 model ID，不只存模型名称。
- `Context`：投影消息、有效 model/thinking；不携带 Runtime 或历史树。
- 导入来源元数据：原 Header、格式版本、来源 Session ID，以及尚未建模的字段。

`tools: Option<Vec<String>>`：None 使用默认；Some([]) 明确禁用；Some(items)
指定工具。skills/extensions 也应区分默认发现与明确禁用，避免空数组语义歧义。
路径转换为执行参数属于 wings-llm/应用装配，不在本库启动进程。

Message 需完整保留 text/image、thinking/signature、toolCall/arguments、
toolResult/toolCallId、provider/model/api、usage/cost、停止原因、扩展字段。
只在顶层 flatten 还不够：Entry、Header 和所有嵌套未知字段都不能被丢弃。
JSON 值等价的无损往返与逐字节保留不同；空白、键顺序、数字词法等若也要保留，
需要额外存原始行，不能承诺 serde_json 自动做到。

EntryKind 第一版应覆盖上述 Pi 类型并有 Unknown 保留路径。Merge/Squash 只预留
可扩展的 schema 边界，不提前创建没有确定语义的公开 payload 或可执行投影。

## 持久化边界建议

Wings 存储有自己的 schema_version，不能复用 Pi version 当 Wings 版本。
先使用单 Session 文档快照并原子替换，保存配置、Head、来源 Header 和全部 Entry；
append-only 描述的是历史不可变性，不要求第一版就写数据库或 WAL。
保存失败不应破坏上次可读文件；必须区分原子替换与断电持久性（fsync）保证。
未来导出 Pi JSONL 时显式提供目标 Head；不要为了伪造最后一行而改写 parent。
完整树无损导出与指定 Head 的可执行历史导出应是两种明确模式。

第一版建议严格支持 v3；旧版导入若要支持，应先保留原始输入再做有版本的迁移。
官方 v1→v2 会生成新 ID，v2→v3 会改 hookMessage 角色，不能将迁移后数据冒充原始
无损记录。未来版本可保留数据，但在未验证前拒绝投影和执行。

## 内存恢复：已经验证与尚未验证

**已验证官方接口：**

```ts
const manager = SessionManager.inMemory(cwd, undefined, fileEntries);
manager.branch(headId); // 有 Head 时；空 Head 使用 resetLeaf()
manager.buildSessionContext();
```

Pi 1.6.0 已有第三个 entries 参数，可恢复 Header、完整树与消息，不生成 Session
文件。SDK 的 `createAgentSession` 接受 sessionManager，因此 SDK Host 有可行的
数据入口，而非需要自行修改 Pi 内部字段。注意先验证 Head 存在再 branch。

**尚未验证：**同一 Node Host 顺序创建/释放 AgentSession、切换 A/B 后模型继续对话、
工具和扩展状态隔离、终止/重试/压缩的 settled 边界、独立 Completion 不污染历史。
本次没有实现 SDK Host，也没有证明仅替换 messages 就足够恢复完整 Agent 状态。

## 下一步验收矩阵

1. 用人工审核脱敏的真实 v3 JSONL 补充样本；脱敏不得破坏工具 ID 配对、签名结构、
   parent 链和 compaction 保留边界。当前没有读取任何本机真实会话。
2. 无损测试：Pi 原始 JSON 值 → Wings → Pi，比较 Header、全部 Entry、未知字段。
3. 语义测试：固定 Head，比较官方 Context A 与 Wings 导入/导出后的官方 Context B；
   再与 Rust 投影比较，不能两个结果都只调用同一官方函数就声称 Rust 正确。
4. 分别比较 Agent Context 与 convertToLlm 后的模型输入、model/thinking 和工具关联。
5. 补充多次 compaction、跨分支 edit、custom/usage/label、损坏文件及旧版本测试。
6. 建库后替换 UI 临时 Session；不保留两套业务模型。先保证现有 UI 测试，再接模型。

清理 wings-llm 无法成功的 fork/clone 公共方法及根目录过期 notices 是独立任务，
本次未混入研究改动。wings-session 不依赖 wings-llm 的 RPC SessionEntry。
