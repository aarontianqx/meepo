# Worker 本地会话 journal（提案，2026-12-05）

状态：已确认并实现。范围：worker 把提交给模型的完整上下文原样记在本地 journal；冷启动时直接读回，使冷启动后的历史与热会话一致（包括思维链、用户消息的动态前缀和工具结果）。server 只增加一个重置信号：会话换过 worker 时，让新的 worker 丢弃本地上下文，从 server 事件重建。

## 1. 问题

长对话里，模型每轮都会收到之前的思维链（推理内容 + 供应商要求回放的签名）。没有它，模型会重新思考已想过的问题，方向还可能偏。

热会话满足这一点：pi 的 `Agent.state.messages` 里每条消息都是实际发给模型的原始消息，助手消息的 `content` 是有序的 `thinking | text | toolCall` 块。冷启动不满足：server 的 `session_events` 只存规整后的事件（`user_message`、`assistant_text`、`tool_call`、`tool_result`），`thinking_delta` 在入库时被丢弃，`restoreEvents` 只能把每个事件重建成近似的消息。

冷启动发生在：空闲超过 `sessionTtlMs`（1 小时）、worker 重启。会话换绑到别的 worker（`main` 会话，通常是旧 worker 掉线时的兜底）是另一种。第一种最常见。

server 记的是"发生了什么"（事件，用于迁移、Console、搜索），worker 才知道"模型实际看到了什么"。两者本来就不同：worker 必须有能原样再提交给模型的上下文，冷启动靠事件重建，必然丢细节。

### 实测依据

在测试部署上用转发进程抓取发给模型的请求（单会话、4 轮对话、含工具调用）：

| 对比项                     | 热会话                                     | worker 重启后                                  |
| -------------------------- | ------------------------------------------ | ---------------------------------------------- |
| 历史里助手消息的思维链     | 每条都有                                   | 一条都没有                                     |
| 助手消息结构               | `{content, reasoning_content, tool_calls}` | 文本和工具调用拆成多条，无 `reasoning_content` |
| 第一条用户消息长度         | 270 字符                                   | 210 字符                                       |
| 后续用户消息长度（前两条） | 347、230 字符                              | 183、170 字符                                  |
| 每轮思维链大小             | 约 2.1K-3.8K 字符                          | 0                                              |

重启后下一次响应的思维链长度为 0（单次样本，仅作佐证）。用户消息差的约 60 字符与热 turn 前缀的 `<current-time>…</current-time>` 行大小吻合，这是推断，未逐字比对，实现时核实。

消息只要有一个字节与热会话不同，供应商侧的前缀缓存就从那一处开始失效。工具结果也在前缀里，所以不能只保存助手消息。

## 2. 已核实的前提

- pi-ai 的 `transformMessages` 在发给供应商前，按当前模型转换历史：助手消息的 `provider`、`api`、`model` 与当前模型一致时保留 thinking 块；不一致时把 thinking 转成普通文本块，`redacted` 块丢弃。
- pi 的 `estimateTokens` 计入 thinking 块字符，所以热会话每轮前的 80% 窗口检查已经把思维链算在内。
- server 事件入库时被规整：`assistant_text` 只留 `{content}`，`tool_call` 只留 `{toolCallId, toolName, args}`。事件带 `runId`。
- 助手消息在 `message_end` 之后才开始执行工具，`assistant_text` 总在它的 `tool_call` 之前发出。
- 每次 `turn.dispatch` 的 `snapshotBeforeSeq` 是这次用户输入事件在 server 的 `seq`，worker 知道。
- `context.append` 只发给在线的热 runner；冷 runner 和离线 worker 从 snapshot 读到同样的事件。`session.closed` 同样只发给连接着的 worker，离线的收不到。
- `Run` 记录 `workerId` 和所属 `turnRef.sessionId`。

## 3. 设计

### 3.1 取舍

journal 放 worker 本地，不放 server：

- 完整上下文含工具结果（平均约 17 KB）和思维链，只对"再发给模型"有用，不进入搜索和审计。放 server 要承担传输与永久存储。
- 空闲释放和重启在同一台 worker 上发生，本地 journal 直接覆盖。
- server 仍是会话真相：事件、序号、迁移依据不变。journal 缺失（新 worker、磁盘丢失、重置）时，退回今天的事件重建。

一个 session 同一时间只在一个 worker 上生效，journal 因此不需要跨 worker 一致，也不做对账；换 worker 时由 server 发重置信号（§3.5）。

### 3.2 journal 内容与位置

- 位置：`<dataDir>/journals/<sessionId>.jsonl`，与 `worker-id` 同在数据目录。不放进会话工作目录：工作目录是 agent 可读写的，journal 不能被模型改动，也不应跟随工作目录的回收周期。
- 内容：按顺序追加所有进入 `state.messages` 的消息，每行一条 JSON，带版本号 `v` 和递增序号 `n`：
  - **`message`** `{ v, n, kind: "message", runId, message, seqs? }`：pi 产生的消息，原样保存。包括用户消息（含 `<current-time>`、活动项目、图片说明等动态前缀）、助手消息（全部 `thinking` 含 `thinkingSignature` 与 `redacted`、`text`、`toolCall` 块，以及 `usage`、`stopReason`、`api`、`provider`、`model`、`timestamp`）、工具结果。用户消息的 `seqs` 是对应 server 用户事件的 `seq`（合并轮次的所有输入事件都列出）。不截断：带签名的思维块一旦被截断，供应商回放时校验失败。
  - **`history`** `{ v, n, kind: "history", messages, seqs }`：由 server 事件重建出的消息，包括冷启动的基础历史、冷启动时接上的尾部事件，以及热会话期间收到的 `context.append` 事件。`seqs` 是这些消息所对应的 server 事件 `seq`。
  - **`compaction`** `{ v, n, kind: "compaction", head, keepFrom }`：热压缩（含失败后的截断兜底）完成后，上下文变成 `head`（摘要或说明消息，含已合入的项目指令）加上 `n >= keepFrom` 的保留尾部。
- 图片：与 pi 自己的会话文件一致，用户消息和工具结果里的图片块都以内联 base64 原样写入 journal（同步 `appendFileSync`，不 fsync）。
- 冷启动重建出的基础历史也写入 journal（`history` 条目）。这样 journal 从第一条起就是完整的，不依赖后续再读 server。

### 3.3 写入时机

- 每条消息在 `message_end` 时追加；`context.append` 事件在真正放入上下文时追加；压缩完成时追加 `compaction`。ticket 不写（ticket 没有冷启动重建历史的场景）。
- 追加必须在这条助手消息对应的 `assistant_text` 和 `tool_execution_start` 事件交给 server 连接之前完成。这样 server 看到的助手事件，journal 里一定有对应消息；反过来 journal 可能多出 server 没收到的消息，无害。
- 只保证进程崩溃后不丢（写入已交给操作系统）；不做 fsync。主机掉电可能丢尾部几行，恢复时按 §3.4 的未配对工具调用处理补齐。
- 追加失败（磁盘满、权限）只记录日志，不影响本轮执行，也不阻塞事件上报。

### 3.4 冷启动恢复

1. **读 journal**：逐行解析，重放得到消息列表（`compaction` 按 `head` 加 `n >= keepFrom` 的保留部分重建）。无法解析的行（包括崩溃造成的半行）和 `v` 不认识的行直接跳过。journal 是磁盘输入，解析失败不中断恢复。
2. **取尾部**：journal 记录的最大 server `seq` 之后、且 `runId` 不属于 journal 已记录的 run 的 server 事件，是 worker 没看到过的部分（冷 runner 期间导入的群聊消息、系统备注、迁移说明）。用现有的 `session.snapshot`（`afterSeq` 从该 `seq` 开始，同样排除本次派发自己的用户事件）取回，经现有的 `restoreEvents` 渲染，接在 journal 重放结果后面，并作为 `history` 条目写入 journal。
   _Rationale: 一个 session 只在一个 worker 上生效，journal 之外只可能是 worker 离线或冷 runner 期间新增的事件，它们总是在 journal 末尾之后，不存在夹在中间的情形。从 journal 的位置开始取还让冷启动不必重读整段历史，也不重新做摘要。_
3. **补齐未配对的工具调用**：journal 里最后一条助手消息可能带着没有结果的 `toolCall`（崩溃发生在工具执行之后、结果入 journal 之前）。按 `(runId, toolCallId)` 取 server 的 `tool_result` 事件补上；没有就沿用现有的"结果未知"保护，合成 `isError: true` 的结果。
   _Rationale: 供应商要求每个 `tool_calls` 都有紧随其后的结果。_
4. **不按模型过滤**：助手消息原样放回，保留它记录的 `provider`、`api`、`model`。发给供应商前由 pi-ai 的 `transformMessages` 按当时的模型处理：模型一致保留思维块；换了模型则转为文本或丢弃。
   _Rationale: 换模型（例如同一供应商的两个型号）是常态，恢复时不丢信息，换回原模型时思维链还能完整回放；怎样降级是 pi-ai 的策略，不在 Meepo 里另写一套。热会话不换模型，所以今天没有走到这条路径；冷启动后模型已变是它第一次生效。_
5. **没有 journal 时**：走现有路径，用 server 事件重建全部历史（含前缀压缩），然后把结果作为 `history` 条目写入 journal。

恢复后，worker 的 `ProjectInstructionTracker` 仍扫描恢复出来的工具结果还原已发送的项目指令，这一路径不变。

### 3.5 换 worker 时的重置

会话换绑到别的 worker 时，旧 worker 的 journal 和热 runner 都已过期：旧 worker 可能离线，收不到 `session.closed`，回来后会话又被换回它，这时它本地的上下文缺了中间那些 worker 跑的 turn，不能再用。

由 server 决定，worker 不判断：

- server 派发 `turn.dispatch` 时，如果该会话最近一个 run 的 `workerId` 不是目标 worker，就在 envelope 里带 `resetContext: true`。
- worker 收到后，丢弃该会话的热 runner 和 journal，按 §3.4 第 5 点从 server 事件冷启动，新 journal 以重建的历史起头。会话工作目录里的文件不动。
- 该字段由 server 从已有的 `Run` 记录推导，没有新增持久状态，也不需要数据库迁移。`turn.dispatch` 只多一个可选字段，不破坏兼容。

几种情形：

| 情形                                              | 结果                                                                                 |
| ------------------------------------------------- | ------------------------------------------------------------------------------------ |
| 会话一直在 A 上                                   | 不带标记，A 用自己的 journal                                                         |
| A 到 B，B 跑过之后切回 A                          | 最近 run 在 B，派给 A 时带标记，A 重置并重建                                         |
| A 到 B，B 没跑过就切回 A                          | 最近 run 仍在 A，不带标记；迁移备注是 journal 末尾之后的新事件，按尾部接上           |
| B 的 run 派发了但没真正开始                       | 可能多发一次标记，只让这一次冷启动退回今天的行为                                     |
| A 掉线期间会话被换走又换回，A 内存里还有热 runner | 同样由标记让它丢弃（没有核实今天的代码是否真有此问题，从只按空闲超时清理的逻辑推断） |

### 3.6 与压缩的关系

- journal 的 `compaction` 条目记录热压缩后的上下文，冷启动直接恢复成热会话压缩后的样子，不会每次冷启动再摘要一遍。
- 有 journal 时，冷启动不重读 server 的整段历史，也就不触发 `loadDurableHistory` 的前缀摘要；只有无 journal 或重置时才走它。
- 重放后历史可能超过窗口：每轮前的热压缩（80% 窗口、`estimateTokens` 计入思维块）会处理，无需新增触发点。

### 3.7 回放深度

默认与热会话一致：journal 里的助手消息都带着思维链，未被压缩的部分全部回放。不新增"最近 N 轮"之类的配置；热会话今天就是这么工作的，冷启动只是对齐它。如果实际使用中上下文占用过大，再讨论深度限制。

## 4. 不在本提案范围内

- **journal 的任何清理**：包括过期、容量上限、`session.closed` 时删除。会话 id 不复用，遗留文件只占磁盘，不影响正确性。重置（§3.5）只在换 worker 时发生，那是语义，不是清理。清理是后期问题，等 journal 的实际增长数据出来再设计。
- **把思维链同步到 server**：见 §5。
- **ticket**。

## 5. 演进路径

- **叠加 server 副本**：需要换 worker 也能保住思维链时，worker 把思维块经新增的事件字段上报，server 存入独立的冷表（gzip 无损压缩，不做摘要；签名块不能改动）。这会改 `/ws/worker` 协议并需要保留策略，到时单独出提案。有了它，§3.5 的重置就不必丢思维链。

不采用"worker 为唯一真相"：worker 一旦丢失就无法迁移，Console 回放、搜索也读不到正文。

## 6. 对常青文档的影响（落地时更新）

- `architecture/worker-data-plane.md`：新增 journal 位置、记录格式、写入时机、重置语义；"Warm vs. Cold Runners"一节说明冷启动优先读 journal，缺失或被重置时退化为事件重建。
- `architecture/worker-protocol.md`：`turn.dispatch` 新增可选字段 `resetContext`。
- `features/prompt-and-context.md` §4：冷启动恢复先读本地 journal，再接 journal 之后的 server 事件；未配对工具调用保护；不按模型过滤。
- `architecture/server-control-plane.md`：派发时按最近 run 的 worker 计算 `resetContext`。
- 不涉及 `domain-model.md`。

## 7. 测试计划

- journal：追加与读取；半行与未知版本被跳过；追加失败不影响执行；`compaction` 重放结果与热压缩后的上下文一致。
- 恢复：用户消息（含合并轮次、含图片引用）；助手消息含思维块与签名；并行工具调用；journal 末尾助手消息有未配对工具调用（server 有结果、无结果两种）；尾部事件（导入消息、迁移备注）接在末尾并写入 journal；模型已变时消息原样放回；无 journal 时走旧路径并写入基础历史。
- 对齐热会话：用假 agent 跑多轮含思维链和工具调用的会话，冷启动重建后每条消息（含用户消息前缀、思维块、签名、工具结果）与热会话逐项一致。
- 重置：server 派发时最近 run 不在目标 worker 带标记，其余不带；worker 收到标记丢弃 journal 与热 runner，工作目录文件保留。
- 实现前核实的结论：
  - pi 的 `Agent` 会等待监听器；仍用同步追加，保证 journal 先于上报。
  - 合并轮次的输入事件 `seq` 由 `inputSeqs` 带到 `QueuedTurn.seqs`，写在第一条用户消息上。
  - `steer` 注入的消息没有 server 事件，不带 `seqs`，不参与尾部计算（server 目前也不发 `run.steer`）。
  - 派发时用 `runs` 的会话索引取最近一个已开始 run 的 `workerId`。

## 8. 待讨论

无。工具结果里的图片同样内联保存，跟随 pi。
