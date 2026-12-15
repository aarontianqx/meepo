# Meepo Rust 重构提案（2026-12-12）

状态：**提案，待评审**。本文是 point-in-time 的重构方案，覆盖背景、技术选型、目标架构、协议、迁移与切换。落地时按 `specs/README.md` §2.3 把契约写入常青文档，本文不被常青文档引用。文中库的版本与下载量取自 crates.io（2026-12-12 查询）；每条结论标注验证程度：**[spike]** 已用原型实测，**[源码]** 已读过源码或变更日志，**[待验]** 尚未验证。

## 1. 背景与动机

### 1.1 现状

| 部分          | 规模（src / test 行数） | 角色                                                                                                       |
| ------------- | ----------------------- | ---------------------------------------------------------------------------------------------------------- |
| meepo-server  | 12.4k / 8.8k            | Fastify + better-sqlite3 + 飞书 SDK；渠道网关、dispatcher、scheduler、卡片流、Console REST 与 `/ws/worker` |
| meepo-worker  | 3.8k / 3.4k             | 通过 WS 连 server；agent loop、本地工具、MCP、journal、压缩，全部建立在 `@earendil-works/pi-*` 之上        |
| meepo-console | 10.2k / 0.4k            | React SPA，仅通过 REST 与 Console WS 访问 server                                                           |
| packages/\*   | 0.95k                   | `core`（实体）、`protocol`（worker 线格式）、`sdk`（占位）                                                 |
| `specs/` 常青 | 1.5k 行                 | 写成「无需读代码即可 clean-room 重实现」的契约（域模型、协议、状态机、边界）                               |

### 1.2 为什么现在做

1. **没有生产用户。** 协议与存储可以一次定对，不背迁移与兼容成本。再晚做，每一条线格式都会变成需要兼容的历史。
2. **规格已经够完整。** 常青 specs 本来就要求实现无关，重写的主要成本是「按规格再实现一遍」，而不是重新发现需求。
3. **模型层需求变了。** 现在只接 OpenAI chat completions 一种方言，是为了先测通 server-worker 链路；后续要支持 OpenAI Responses、Anthropic、Gemini。这类兼容性要在协议和消息模型里一开始定调，不能事后补。
4. **插件机制在路上。** 需要进程隔离（MCP）和进程内沙箱（WASM）两种形态，Rust 是 WASM 宿主的原生语言。
5. **worker 的分发形态。** worker 装在用户主机上，Node + pnpm 的依赖面大；Rust 可以交付单个静态二进制。

### 1.3 要诚实面对的

- **Rust 不会让系统更快。** 瓶颈是模型与网络，不是 CPU。收益在于：单二进制分发、协议与分层由编译器强制、长期运行的内存与并发安全、WASM 插件宿主生态。
- **失去 pi 的现成能力。** worker 现在白拿的 agent loop、coding tools（read、write、edit、bash、grep、find、ls）、压缩策略、provider 层，在 Rust 里要么复用库、要么自研（§4、§7 逐项决策）。其中 coding tools 与压缩的移植是最大的体力活。
- **这是一次全量重写。** 约 16k 行 TS 业务代码（不含 Console）和 12k 行测试要重做。不是增量重构。

### 1.4 不做什么

- 不重写 Console，只把它的类型来源改成从 Rust 生成。
- 不迁移旧数据库与旧 journal。新栈从全新数据目录起步（§9.5）。
- 不做 Worker 协议 v3 的兼容层或 strangler 式逐段替换（§9.2 说明理由）。
- 不在本次引入新的产品功能。功能冻结与新功能的处置见 §9.6。

## 2. 目标与非目标

**目标**

1. 单一契约来源：协议与 API 类型只在 Rust 写一次，TS 类型与 JSON Schema 由它生成。
2. 多 provider 从第一天起：OpenAI chat、OpenAI Responses、Anthropic、Gemini 共用同一条 loop，且 reasoning 的签名与加密内容无损往返。
3. 分层由编译器强制：`domain` crate 不可能依赖传输、存储或飞书 SDK。
4. worker 单静态二进制、server 单进程，运维形态不比现在复杂。
5. 保留现有全部不变量（`system-overview.md` §2 的七条），包括围栏、lease、先落库再执行副作用的顺序。

**非目标**

- 横向扩展（Postgres、多副本）：沿用现有「单实例」假设，只保证不被架构堵死。
- 对旧协议、旧数据的任何兼容。
- 插件运行时的完整实现（只定清单与能力模型，见 §8）。

## 3. 决策摘要

| 议题         | 决策                                                                                                                              |
| ------------ | --------------------------------------------------------------------------------------------------------------------------------- |
| 语言与形态   | server 与 worker 用 Rust 重写；Console 保持 React/TS                                                                              |
| 仓库         | 同一仓库；Rust 放新增的 `crates/`，不占用现有 `apps/`、`packages/` 目录，**不需要先重命名 TS 项目**（§9）                         |
| Worker 协议  | 全新设计：JSON-RPC 2.0 over WebSocket，worker 主动外连；server 托管的工具改为通用 `tool.call`；deltas 与 canonical 事件分道（§6） |
| 模型层       | 复用 `genai`，包在自有 `ModelClient` trait 后；journal 存自有 `Message`，不存 genai 的类型（§7.1）                                |
| agent loop   | 自研薄循环（约 1 到 1.5k 行），不用 rig 或 genai-agents（§7.2）                                                                   |
| MCP          | 复用官方 `rmcp`                                                                                                                   |
| 飞书         | 复用 `larksuite-oapi-sdk-rs`，精确锁版本，放在 `ChannelAdapter` 之后                                                              |
| 存储         | `rusqlite`（bundled SQLite）+ 单写线程 actor + 读连接池；全新基线 schema                                                          |
| Console 对接 | REST 与 Console WS 契约保持不变（它们已经是清晰的），类型改由 JSON Schema 生成                                                    |
| 插件         | 第一阶段只做 MCP；清单与能力授权模型先定，WASM 宿主等第一个真实钩子需求出现再做                                                   |
| 迁移         | 竖切片推进，TS 实现冻结为「规格对照物」，Rust 达到回归目录全绿后一次性切换并删除 TS（§10、§9.5）                                  |

## 4. 技术选型

验证程度列：**spike** 为本次原型实测，**源码** 为读过源码或变更日志，**待验** 为尚未验证。

| 层                   | 选择                                                     | 依据                                                                                                                                                                                                                                       | 验证  | 退路                                                                       |
| -------------------- | -------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ----- | -------------------------------------------------------------------------- |
| 运行时与 HTTP        | tokio、axum 0.8、tower-http 0.7                          | axum 6.7 亿下载；HTTP 与 WS 同栈                                                                                                                                                                                                           | -     | -                                                                          |
| WebSocket            | axum 内置 ws（底层 tokio-tungstenite 0.30）              | tokio-tungstenite 4.1 亿下载                                                                                                                                                                                                               | -     | -                                                                          |
| HTTP 客户端          | reqwest 0.13                                             | 10 亿下载，genai 同栈                                                                                                                                                                                                                      | -     | -                                                                          |
| 静态资源与异步 trait | tower-http `ServeDir` 托管构建好的 Console；async-trait  | 现状是 server 直接托管 Console SPA；先用目录托管，嵌入二进制（rust-embed）留作后续                                                                                                                                                         | -     | -                                                                          |
| 存储                 | rusqlite 0.44（bundled，SQLite 3.55）                    | 1.9 亿下载；FTS5 `trigram` 分词在 bundled 构建下可用，记忆搜索的 CJK 与拉丁查询均命中                                                                                                                                                      | spike | sqlx 0.9（将来需要 Postgres 时）                                           |
| 序列化与契约         | serde、schemars 1.2                                      | schemars 7.6 亿下载；Rust 类型导出 JSON Schema                                                                                                                                                                                             | -     | -                                                                          |
| 定时                 | croner 5.0                                               | 现用 TS 侧也是 croner；1590 万下载；语义一致性靠 §11.2 的对照测试验证                                                                                                                                                                      | 待验  | cron 解析自写（5 字段，规模小）                                            |
| 加密与哈希           | aes-gcm 0.11、sha2 0.11                                  | RustCrypto                                                                                                                                                                                                                                 | -     | -                                                                          |
| 配置                 | toml 1.2                                                 | 替代 smol-toml；`worker.toml` schema 保持不变                                                                                                                                                                                              | -     | -                                                                          |
| 图片                 | image 0.25                                               | 替代 sharp：下采样与 EXIF 旋转                                                                                                                                                                                                             | 待验  | 如缺 EXIF 旋转则单独引入 EXIF 解析                                         |
| 模型接入             | **genai 0.7.7**                                          | 原生适配 openai、openai_resp、anthropic、gemini、vertex、bedrock 及多家 OpenAI-compat 厂商；变更日志里持续修复签名与加密 reasoning 回放；76 万下载，12 月 11 日仍在发版；仍是 0.x，且 0.8.0-alpha 已发布，锁稳定版 0.7.7，升级当作一次评审 | spike | 按协议自写适配器（OpenAI-compat 约 400 行），或 async-openai 0.43          |
| agent loop           | **自研**                                                 | rig-core 0.4x（538 万下载）是应用框架；genai-agents 0.3.4 仅 334 下载；均不满足插话取消、journal 精确回放、压缩、lease 围栏                                                                                                                | 源码  | -                                                                          |
| MCP                  | rmcp 3.13                                                | 官方 SDK，6340 万下载，stdio 与 streamable HTTP                                                                                                                                                                                            | -     | -                                                                          |
| 本地搜索与 diff      | ignore 0.4、similar 3.2                                  | ripgrep 同源；`codex-core` 未发布到 crates.io，只能当设计参考                                                                                                                                                                              | -     | -                                                                          |
| 飞书                 | **larksuite-oapi-sdk-rs 0.3.14**（`ws` 特性）            | 单人维护，约 5.6 千下载，但 12 月 5 日仍在发版；43 项 ws 单测在本机通过；MIT                                                                                                                                                               | spike | vendor 该 crate，或 reqwest + tokio-tungstenite + prost 自写（帧协议很小） |
| 插件宿主             | wasmtime 51.x（延后）                                    | 5060 万下载，Rust 原生                                                                                                                                                                                                                     | -     | -                                                                          |
| 可观测               | tracing（11.8 亿下载）、opentelemetry 0.33               | 每个 run 一个 span，带 `runId`                                                                                                                                                                                                             | -     | -                                                                          |
| 供应链               | cargo-deny、`Cargo.lock` 提交；0.x 关键依赖用 `=` 精确锁 | 与仓库的依赖固定策略一致                                                                                                                                                                                                                   | -     | -                                                                          |
| 测试                 | 内置 test + proptest 1.12；快照类用 insta 1.49           | -                                                                                                                                                                                                                                          | -     | -                                                                          |

### 4.1 关于「agent loop 和模型层维护成本高，应该复用」

两层分开看：

- **模型层：成本高，必须复用。** 成本来自厂商多样性（reasoning 字段形态、签名与加密 reasoning 往返、工具调用分片、缓存、usage 语义）。多协议是明确需求，所以复用 genai。spike 证明它能承载四种协议，但有 6 处差异需要自有层兜底，见 §7.1。
- **agent loop：成本低，不应复用。** loop 本身是个小状态机，贵的是它承载的 Meepo 语义：journal 精确回放、安全点取消与插话、提问暂停、压缩触发、事件映射到 canonical transcript、slot 优先级。通用框架没有这些，套上去会变成「绕开框架的 loop」。

### 4.2 与 pi 的关系

现有 worker 的 loop、coding tools、压缩、provider 层都来自 `@earendil-works/pi-*`。Rust 版不再依赖 pi：模型层换 genai，loop 与 tools 自研，压缩策略与工具行为按现有 TS 输出做对照测试移植（§11.2）。pi 的 TS 源码作为行为参考保留在本机即可。

## 5. 目标架构

### 5.1 拓扑

```text
 IM platforms (Feishu now)        Console (React SPA)
        │ WS events + REST/CardKit        │ REST + Console WS (contracts unchanged)
        ▼                                 ▼
 ┌───────────────────────── meepo-server (Rust, single process) ─────────────────────────┐
 │ channel adapters │ HTTP API + console stream │ dispatcher + worker hub │ scheduler │ store │
 └────────────────────────────────────────┬───────────────────────────────────────────────┘
                                          │ WebSocket /ws/worker (worker dials out, JSON-RPC 2.0)
                       ┌──────────────────┴──────────────────┐
                       ▼                                     ▼
              meepo-worker (Rust)                   meepo-worker (Rust)
   run supervisor │ agent loop │ tools │ MCP host │ journal
        │ HTTPS+SSE            │ MCP stdio / HTTP
        ▼                      ▼
   LLM providers          MCP servers / plugins
```

形态与现有完全一致：server 是唯一真相，worker 只持有 live 状态，worker 主动外连。变化在实现语言、协议、以及 worker 内部的 agent 层来源。

### 5.2 Cargo workspace 与依赖方向

```text
crates/
  meepo-core/             实体、ID、领域错误码、canonical 事件类型     (无 I/O，无 tokio)
  meepo-protocol/         worker 线格式：信封、方法、事件、limits       (serde + schemars)
  meepo-infra/            SecretCodec、Authenticator 适配、限流          (无业务语义)
  meepo-agent/            loop、Message 模型、ModelClient trait、journal、压缩
  meepo-model-genai/      ModelClient 的 genai 实现
  meepo-tools/            本地工具、输出预算、AGENTS.md 发现、媒体
  meepo-mcp/              rmcp 宿主、reference-counted generation
  meepo-server-domain/    领域服务、状态机、consumer-owned ports (trait)   (不依赖 transport/store/SDK)
  meepo-server-store/     SQLite 适配器：Tx* 端口、单写 actor、迁移
  meepo-server-http/      axum：REST、Console WS、/ws/worker、webhook
  meepo-channel-feishu/   飞书渠道适配器（包装 larksuite-oapi-sdk-rs）
  meepo-server/           bin：composition root（等价于 bootstrap.ts）
  meepo-worker/           bin：WS 客户端、run supervisor、slot、目录管理
apps/meepo-console/       不变（类型来源改为生成）
```

依赖只能向下，由 Cargo 图强制：

```text
core ◄── protocol ◄── server-http ──► server-domain ◄── server-store
  ▲                                        ▲
  ├── agent ◄── model-genai                └── channel-feishu
  │      ▲
  │      ├── tools
  │      └── mcp
  └── infra
server (bin) 依赖全部服务端 crate；worker (bin) 依赖 protocol、agent、model-genai、tools、mcp、core
```

`backend-layering.md` 的规则原样保留，机制由 ESLint 的 `no-restricted-imports` 换成 crate 依赖：`server-domain` 的 `Cargo.toml` 里没有 axum、rusqlite、larksuite，就写不出违规的 import。`agent` 对线格式无感知，worker 在边界上把 `AgentEvent` 映射成协议事件。

### 5.3 运行时模型

| 关注点      | TS 现状                                                                       | Rust 方案                                                                                                                                                                                                                                                                                                       |
| ----------- | ----------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 并发        | 单线程事件循环                                                                | tokio 多线程运行时；每个 run 一个 actor 任务，`CancellationToken`（tokio-util）取代 `AbortSignal`，`JoinSet` 管理子任务                                                                                                                                                                                         |
| SQLite 写入 | better-sqlite3 同步                                                           | 一个专用写线程持有唯一写连接，`Tx*` 端口方法作为闭包投递，在 `BEGIN IMMEDIATE` 内执行；读走只读连接池（WAL）。写串行化变成显式设计，领域层仍然是 async；一旦提交，作业会整体执行完，调用方取消只是拿不到结果；闭包内禁止 I/O 与 `.await`（否则阻塞全部写入）；闭包 panic 回滚并让写线程继续服务（§14 第 4b 项） |
| 端口        | TS interface + 手工注入                                                       | trait + `Arc<dyn Port>`，在 `meepo-server` 里一次性装配；时钟 `Clock` trait 可注入，租约与调度测试仍然确定                                                                                                                                                                                                      |
| 错误        | `DomainError` 带稳定 code                                                     | `meepo-core` 里 `DomainError { code, ... }`，`thiserror` 派生；transport 统一映射；二进制入口才用 `anyhow`                                                                                                                                                                                                      |
| slot 优先级 | 自制 `SlotSemaphore`                                                          | tokio `Semaphore` 是 FIFO 公平的，无法表达「交互 turn 先于 ticket」，需自制双队列优先信号量（约 80 行）                                                                                                                                                                                                         |
| 周期任务    | 四个维护循环（1s 执行与调度、2s 渠道与 outbox、worker 存活扫描、1h 保留清理） | 各自一个 tokio 任务，`interval` 加「上一轮未结束则跳过」，每个条目的错误单独隔离，行为同 `server-control-plane.md` §3                                                                                                                                                                                           |
| 子进程      | node child_process                                                            | `tokio::process`，bash 工具必须按进程组终止（只 kill 直接子进程会留下孙进程），取消即 kill 进程组                                                                                                                                                                                                               |
| 流取消      | AbortSignal                                                                   | drop 模型流即取消 **[spike]**：服务端立即看到断连                                                                                                                                                                                                                                                               |

## 6. 协议

### 6.1 各条连线

| 连线                    | 传输与格式                                                          | 变化                                                                                   |
| ----------------------- | ------------------------------------------------------------------- | -------------------------------------------------------------------------------------- |
| Worker 与 Server        | WebSocket，worker 外连；JSON-RPC 2.0；子协议 `meepo.worker.v1`      | **全新设计**（§6.2）                                                                   |
| Console 与 Server       | REST（JSON）加 `GET /ws/console/:token?afterSeq=` 的 Console 实时流 | **契约不变**。Console 是我们保留的客户端，API 已经清晰；改 SSE 留作后续可选优化（§15） |
| IM 平台与 Server        | 平台原生（飞书 WS 长连接 + REST/CardKit）                           | 被 `ChannelAdapter` 隔离，核心只认归一化消息与渲染意图                                 |
| Worker 与 LLM           | HTTPS + SSE，经 genai                                               | 四种协议统一为 `ModelEvent`                                                            |
| Worker 与工具/插件      | MCP（rmcp）                                                         | 同现状                                                                                 |
| 外部 agent 后端（可选） | ACP over stdio                                                      | 新增出口，非主路径                                                                     |

### 6.2 Worker 协议 v1

**为什么重新设计。** 现行 v3 的语义（lease、`clientSeq`、reconcile、先落库后执行）都是对的，要保留。要改的是形态：

| v3 的问题                                                                                           | v1 的做法                                                                                                        |
| --------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------- |
| 每条事件（含高频 delta）都是 `stream.append` 请求，并带 `clientSeq` 与 ACK                          | delta 走无 ack 的通知通道（可丢可合并）；canonical 事件批量 `events.append`，累计 ack                            |
| 每个 server 托管工具一个 RPC（`memory.call`、`cron.*`、`im.send`、`question.ask`、`ticket.create`） | 统一为 `tool.call`；工具目录由 server 在派发时声明，加工具不需要升级 worker 与协议                               |
| `turn.dispatch`、`ticket.dispatch` 是通知，靠 worker 按 `runId` 去重                                | 统一为 `run.dispatch` **请求**，worker 立即回 accepted 或 rejected，反压与「已派发」确认变成显式                 |
| `media.read` 把最大 14 MiB 的 base64 塞进控制通道 JSON                                              | 媒体走带 worker 凭证的 HTTP 端点，控制通道帧上限 1 MiB                                                           |
| 整数协议版本锁步，不一致即拒绝                                                                      | `worker.hello` 协商版本范围与 features                                                                           |
| 自定义 `kind` 信封，错误只有字符串 code                                                             | 标准 JSON-RPC 2.0；错误 `data.reason` 为封闭枚举并带 `retryable`                                                 |
| token 放在 `worker.register` 的 body 里                                                             | 放在 WS 升级请求的 `Authorization: Bearer`，不合法在升级阶段就拒绝；socket 与 token 的绑定与逐帧吊销检查保持不变 |

**传输与信封。**

- `wss://…/ws/worker`，子协议 `meepo.worker.v1`；文本帧 JSON；单帧上限 1 MiB。
- 标准 JSON-RPC 2.0：请求带 `id`，通知不带 `id`，错误为 `{ code, message, data }`。`code` 取标准段（-32700、-32600、-32601、-32602、-32603）与 -32000 起的应用段，具体语义放在 `data.reason`：`unauthorized`、`not_found`、`validation`、`conflict`、`fenced`、`sequence_gap`、`rate_limited`、`payload_too_large`、`unavailable`；`data.retryable` 标明可否重试；领域细节放 `data.detail`（如记忆的 `revision_conflict` 与 `currentRevision`）。
- 请求超时 30 秒；超时或心跳失败则关闭并重连（同 v3）。

**握手（沿用 v3 的屏障顺序）。**

```text
Worker                                                Server
  │── WS upgrade  Authorization: Bearer <token> ──────►│ 校验 token 哈希、未吊销、与 workerId 1:1 绑定
  │── worker.hello {protocol:{min,max}, workerId,…} ──►│ 选定版本；新 socket 原子替换旧 socket
  │◄─ result {protocol, spaceIds, heartbeatSec, limits}│
  │── run.reconcile {active, recentlyFinished} ───────►│ 围栏缺失的 running turn；返回 valid/invalid 与已确认 seq
  │◄─ result {valid, invalid, ackedThrough{}} ─────────│   worker 中止 invalid，裁剪已确认的事件缓冲
  │── events.append (重放未确认事件) ─────────────────►│ 按 (runId, seq) 幂等提交
  │── worker.ready ───────────────────────────────────►│ 此后才允许 server 冲刷该 worker 的排队 turn
  │── worker.heartbeat (每 15s) ──────────────────────►│ 为列出的 activeRunIds 续租 3 × 间隔
```

v3 的 `server-control-plane.md` §4 记录了一个已知缺口：server 的 1 秒派发扫描可能略早于 `worker.ready` 把任务派给新连接，靠 worker 本地的就绪门控兜底。v1 把它改成协议规则：`worker.ready` 之前 server 不得向该连接发 `run.dispatch`，worker 的本地门控仍保留作防御。

**方法清单。**

Worker 到 Server（请求）：

| 方法                 | 用途与约束                                                                                                                                                                                                             |
| -------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `worker.hello`       | 握手与能力声明（`protocol`、`workerId`、`hostname`、`os`、`arch`、`tags`、`capacity.maxSlots`、`version`、`features`）                                                                                                 |
| `run.reconcile`      | 同 v3                                                                                                                                                                                                                  |
| `worker.ready`       | 同 v3                                                                                                                                                                                                                  |
| `worker.heartbeat`   | 容量、`activeRunIds`；续租                                                                                                                                                                                             |
| `events.append`      | `{ runId, dispatchEpoch, events: [{ seq, event }] }` 批量提交 canonical 事件；返回 `{ ackedThrough }`。`fenced`（非属主、租约过期、终态后）worker 立即中止；`sequence_gap` 则从 `ackedThrough + 1` 重发                |
| `tool.call`          | `{ runId, name, args, idempotencyKey }`：调用 server 托管工具（记忆、定时、ticket、IM 发送、结构化提问……）。需要未过期的 `running` 租约；每个工具在 server 端声明 `availability`（仅会话或会话与 ticket）与参数 schema |
| `session.snapshot`   | 同 v3（分页、`afterSeq`、压缩缓存）                                                                                                                                                                                    |
| `session.compaction` | 同 v3                                                                                                                                                                                                                  |
| `prompt.prepare`     | 同 v3（仅冷启动与 ticket 拉取；暖会话不需要，所以不并入 `run.dispatch`，否则每次派发都要带一份用不上的提示词与记忆图）                                                                                                 |
| `prompt.record`      | 同 v3                                                                                                                                                                                                                  |

Worker 到 Server（通知）：

| 通知        | 用途                                                                                                                                                          |
| ----------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `run.delta` | `{ runId, channel: text \| thinking \| tool, … }`。不带序号也不确认；worker 在 50 ms 或 512 字节内合并；发送缓冲积压时优先丢弃。最终内容以 canonical 事件为准 |

Server 到 Worker：

| 方法或通知       | 用途                                                                                                                                                                                                                                       |
| ---------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `run.dispatch`   | **请求**。统一 `kind: turn \| ticket`，字段并集同 v3 两个 dispatch，另含 `dispatchEpoch`、`serverTools[]`（本次 run 可用的 server 托管工具声明：名称、描述、参数 schema）、`model`（见下）。worker 立即回 `accepted` 或 `rejected{reason}` |
| `session.append` | 通知。原 `context.append`，被动历史事件，从不触发执行                                                                                                                                                                                      |
| `run.abort`      | 通知，同 v3                                                                                                                                                                                                                                |
| `run.steer`      | 通知，保留位，语义同 v3（遗留钩子，`urgent` 送达仍是中止并开新 run）。loop 内部具备 steer 队列，但 server 目前没有发送方，不扩大范围                                                                                                       |
| `session.close`  | 通知，同 v3                                                                                                                                                                                                                                |

`model` 载荷：`{ kind, baseUrl, apiKey, model, contextWindow, maxTokens, reasoningEfforts, defaultEffort?, thinkingLevel?, imageInput }`。`kind` 取 `openai`、`openai_resp`、`anthropic`、`gemini` 等，对应域模型里 `Provider.kind` 的扩展；密钥仍是「派发时注入、静态不落盘」。

**围栏与顺序（保留 v3 的全部不变量，加一项）。**

1. 每个 run 的事件 `seq` 从 1 连续递增，`(runId, seq)` 幂等；重复返回 `duplicate`，缺口返回 `sequence_gap`。
2. 租约以 server 时钟为准：心跳续租 `3 × heartbeatSec`；终态之后到达的事件被拒绝。
3. **`dispatchEpoch`（新）**：`Run` 增加一个整数字段，首次派发为 1；server 在 `run_started` 之前对同一个 run 再次派发时加一（例如断线后重放尚未确认的派发）。worker 按 `(runId, epoch)` 去重：同 epoch 的重复投递忽略，更高 epoch 取代尚未开始的旧派发；`events.append` 与 `run.reconcile` 都带 epoch，旧 epoch 一律 `fenced`。v3 靠「属主 + 租约」已基本够用，epoch 只补上「同一 worker 收到同一 run 的旧派发」这一个窄缺口，代价是一个字段。
4. **屏障**：worker 在每个非 delta 边界（`tool_call`、`tool_result`、`message_end`）等待对应的累计 ack，再开始下一个工具或模型请求，保证 `tool_call` 在其本地副作用执行前已持久化。是否把屏障放宽到只覆盖 `tool_call` 是待定项（§15）。
5. `run_started` 是执行不可逆起点：之前 `dispatched` 可安全重放，之后丢失只能 `worker_lost` 或 `lease_lost`。
6. 单个 worker 的未确认事件有界（默认 256 条或 1 MiB）；达到上限就停止新的模型与工具步骤，这是屏障规则的流控推广。

**边界。** 工具 `args` 与 `result` 64 KiB；`events.append` 每批最多 64 条或 256 KiB；`session.snapshot` 每页 50 条、增量读取最多 500 条；控制帧 1 MiB。媒体通过 `GET /worker/v1/media/{sessionId}/{messageId}/{fileKey}`，携带同一枚 bearer，server 校验会话亲和与精确的 `ImageReference`，单个 ≤ 10 MiB。

### 6.3 状态与失败语义

上面的表只列了形状，下面把容易被漏掉的状态转换与失败路径写死。

**事件词表（沿用 v3，只改传输）。** canonical 事件与 v3 的 `WorkerStreamEvent` 一致：生命周期 `run_started`、`run_completed`（`resultSummary`、`usage`）、`run_failed`（`error`、`code`）、`run_merged`、`run_dropped`；内容 `assistant_text`、`tool_execution_start`（落库为 `tool_call`）、`tool_execution_end`（落库为 `tool_result`）、`context_note`（落库为 `system_note`）。v3 里三种流式事件 `text_delta`、`thinking_delta`、`tool_execution_update` 改走 `run.delta`，不再进入 `events.append`。

**响应按 epoch 关联。** worker 为每个在途请求记下它所属的 `dispatchEpoch`；来自旧 epoch 请求的响应（包括 `fenced`）一律忽略，不能中止或推进更新的那一轮派发。仿真里去掉这条规则后，约 4% 的种子出现新派发被误中止（见 §14 第 3 项）。

**`run.dispatch` 被拒。** worker 回 `rejected` 时带 `reason`：

| reason        | 含义                         | server 处理                                                                                                               |
| ------------- | ---------------------------- | ------------------------------------------------------------------------------------------------------------------------- |
| `draining`    | worker 正在优雅关闭          | 等同「`run_started` 之前 worker 丢失」：turn 回到可派发，ticket 走 `TxExpire` 的 pre-start 路径（attempt 回到 `pending`） |
| `unsupported` | 不支持该 `model.kind` 或特性 | run 以 `failed(dispatch_rejected)` 收尾，不重试；Console 可见，原因写入 `run_failed.error`                                |
| `invalid`     | 载荷校验失败                 | 同 `unsupported`                                                                                                          |

接受（`accepted`）只表示 worker 已入队，可能仍在等 slot；slot 排队与交互优先级规则不变。

**`tool.call` 的幂等与重试。** 请求里的 `idempotencyKey` 固定取模型的 `toolCallId`，它在 journal 里，重连后重试用同一个值。server 为 `effect: write` 的工具保存 `(runId, idempotencyKey) → result`（新增一张小表，随 run 保留），重复调用返回第一次的结果。v3 只有 `im.send` 与 `question.ask` 有这个性质，`cron.create`、`ticket.create` 在重连重试时会重复创建，v1 统一修正。工具失败经 JSON-RPC 错误返回（`data.reason` 加领域 `detail.code`，例如记忆的 `revision_conflict` 与 `currentRevision`），worker 把它转成 `isError` 的工具结果交给模型。

**delta 与 canonical 事件的先后。** 同一个 socket 上的帧由 server 按到达顺序逐个处理，所以某条消息的 delta 总先于它的 `message_end`。卡片投影在收到 canonical 的 `assistant_text` 时用完整文本覆盖当前的 delta 累积，因此丢 delta 只影响实时观感，不影响最终内容。断线重连后旧的 delta 不重放。

**`session.append` 的保证。** 尽力投递，无 ack：server 只发给已连接的绑定 worker；离线或冷 runner 在下次启动时从 transcript 快照读到同样的事件（同 v3）。正确性不依赖它是否送达。

**`run.abort` 与 ticket 取消。** 仍是「先提交数据库事务，再发 `run.abort`」，通知可丢，重复取消会重发（同 v3）。worker 本地的 45 秒租约计时器照旧：断线超过它就以 `lease_lost` 中止全部 run。

**媒体端点。** `GET /worker/v1/media/{sessionId}/{messageId}/{fileKey}` 每次请求都校验 bearer 的哈希与吊销状态、token 覆盖该会话的 space、会话仍绑定在该 worker、且 `(messageId, fileKey)` 是该会话持久化的 `ImageReference`；通过后由对应渠道适配器取回图片（飞书的租户 token 不出 server）。

**错误映射。** v3 的 `invalid_frame` 对应 JSON-RPC `-32700` 或 `-32600`（无法解析时 `id` 为 `null`），`unknown_method` 对应 `-32601`，`invalid_params` 对应 `-32602`，`internal` 对应 `-32603`；`unauthorized`、`not_found`、`validation`、`conflict` 等放在应用段并带 `data.reason`。

**沿用不变的行为。** 本提案没有提到的行为一律沿用现有常青规格，实现时按规格逐条移植，包括：worker 的稳定 `workerId` 文件、目录布局与生命周期、warm 与 cold runner 及 TTL、优雅停机、`resetContext`、静默机器 turn、卡片 30,000 字符续卡、工具胶囊的脱敏规则、webhook 令牌与限流、保留清理周期、Console 的一次性流授权，以及 `prompt-and-context.md` 的全部提示词与回合包装文本。

### 6.4 契约单一来源

- 域实体与 canonical 事件放在 `meepo-core`，worker 线格式放在 `meepo-protocol`，REST DTO 放在 `meepo-server-http`；它们都用 serde 定义、schemars 导出为一个 JSON Schema 包，同时导出一份常量 JSON（`limits`、`REASONING_EFFORTS`、`MIN_CONTEXT_WINDOW` 等）。
- Console 现在从 `@meepo/core` 与 `@meepo/protocol` 导入类型，也导入运行时常量与 `format.ts` 里的辅助函数（约 25 个文件）。所以**两个 TS 包都保留包名与入口**：类型与常量改为由 `json-schema-to-typescript` 加常量生成器写入各包的 `src/generated/`，仅 Console 用到的手写辅助函数留在包里。这样 Console 的导入路径不变，切片 S6 不需要改业务代码。CI 检查「生成结果与提交一致」。
- 只生成类型与常量，不生成客户端；路由表仍由 `control-plane-api.md` 作为权威。
- 请求参数类型 `deny_unknown_fields`（拼写错误尽早暴露）；事件与响应类型容忍未知字段（同一主版本内加字段不破坏接收方）。
- 插件作者也拿同一份 Schema 做校验，与语言无关。

## 7. Agent runtime（worker 内部）

### 7.1 模型层契约

spike 的结论：同一段 loop 代码，在 OpenAI chat（reasoning_content 方言）、OpenAI Responses、Anthropic Messages、Gemini 上都跑通了流式、思考、工具调用、结果回传、再生成 **[spike，mock 服务，无真实账号]**。要点：

- 签名与加密 reasoning 往返由 genai 完成：Anthropic 的 thinking 与 signature 放在 `tool_use` 之前原样回放；Responses 用 `store=false` 加 `reasoning.encrypted_content` 做无状态回放；Gemini 的 `thoughtSignature` 贴回对应 `functionCall`。无状态回放与 Meepo「上下文由 journal 持有」一致。
- drop 流即取消。
- `ToolCallChunk` 的 `arguments` 是累积值而不是增量。

自有层必须兜住的 6 处差异：

| #   | 现象（spike 实测）                                                                                                      | 自有层做法                                                           |
| --- | ----------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------- |
| 1   | OpenAI-compat 的 `reasoning_content` 只在 `captured_reasoning_content`，不在 `captured_content`；不补回去，下一轮不回传 | `Done` 事件由我们组装完整 assistant `Message`，reasoning 必在其中    |
| 2   | Responses 带工具调用时 stop reason 也是 `completed`；Anthropic 是 `tool_use`；OpenAI 是 `tool_calls`                    | 是否继续循环只看有没有 `ToolCall`                                    |
| 3   | Gemini 无工具调用 id，genai 合成 `call#read#0`，跨轮重复                                                                | 用自己生成的 `CallId`，在适配边界映射                                |
| 4   | usage 语义不一：Anthropic 的 prompt 含缓存读取，Gemini 的 completion 含 thoughts                                        | 自有 `Usage`：input、cache_read、cache_write、output、reasoning 归一 |
| 5   | 429 不在调用处返回，而是流里 `Start` 之后的 `Err`，错误带响应头（含 `retry-after`）                                     | 重试覆盖「Start 之后、首个内容之前」，读取 `retry-after`             |
| 6   | 服务端中途断流时流静默结束：既无 `End` 也无 `Err`                                                                       | 无 `End` 即 `Truncated` 错误，可重试。漏掉会把半截回答当成完整回答   |

契约草图（定调用，细节在 S2 落成 `meepo-agent` 的公开 API）：

```text
trait ModelClient {
  fn stream(&self, req: ModelRequest, ctx: &Ctx) -> impl Stream<Item = ModelEvent>;
  async fn complete(&self, req: ModelRequest, ctx: &Ctx) -> Result<Done, ModelError>;   // 压缩摘要用，无输出上限
}

ModelRequest { model: ModelRef, system, messages: Vec<Message>, tools, options }
ModelRef     { provider: Provider, id: String }          // openai | openai_resp | anthropic | gemini | ...
Options      { reasoning_effort, max_output, cache: CachePolicy }

enum Message { User(Vec<Part>), Assistant { parts: Vec<Part>, origin: Provider }, ToolResult { call: CallId, parts } }
enum Part    { Text, Image, ToolCall { id: CallId, name, args },
               Reasoning { text: Option<String>, opaque: Option<Opaque> } }
Opaque       { provider: Provider, kind: String, data: Json }   // signature、encrypted_content、redacted_thinking

enum ModelEvent { TextDelta, ReasoningDelta, ToolCallArgsProgress,
                  Done { message: Message, usage: Usage, stop: Stop },
                  Failed(ModelError) }
enum ModelError { Retryable { after: Option<Duration> }, Truncated, Fatal(code), Cancelled }
```

规则：

- journal 存自有 `Message`（JSONL，带格式版本号），**不存 genai 的序列化格式**，升级 genai 不会让历史失效。
- `Opaque` 块只回放给同一个 provider；会话中途换模型时，其他 provider 的 `Opaque` 在适配层丢弃（genai 自己也这样处理 **[源码]**）。
- genai 的类型只出现在 `meepo-model-genai`。

没验证的：真实账号下 reasoning_content 方言的实际行为、图片输入、缓存断点（`cache_control` 选项存在但未测）、Vertex 与 Bedrock。S2 的出口条件包含用真实 key 在四种协议上复测同一份原型。

### 7.2 loop

```text
Idle ─dispatch─► Streaming ─tool calls─► ToolExec ─all results─► Streaming ... ─no tool call─► Done
                    │                        │
                    │                        └─ 取消 / steer 在安全点生效
                    └─ question.ask 的工具结果返回后本轮收尾（提问即结束本轮）
```

取消靠工具自觉响应（§14 第 5 项），所以 bash 要有进程组强杀兜底，其他工具要有硬超时，loop 不无限等待。

自研范围：turn 状态机、安全点取消与 steer、并行工具执行、journal 追加与精确回放、压缩触发、事件发射。借用的部分：`ModelClient`、`ToolProvider`（本地工具、rmcp）、`Clock`、journal sink。

### 7.3 journal、压缩与提示词

- **journal**：每会话一个追加写 JSONL，先写 journal 再发事件，语义同 `worker-data-plane.md`「Conversation Journal」。内容是自有 `Message`，无需再引用 pi 的文件格式。
- **压缩**：保持两级策略与阈值（冷启动前缀压缩 256 KiB、至少保留 40 条；暖 runner 80% 触发、保留约 20%），不拆分 `tool_call` 与 `tool_result`。token 估算先用 chars/4，必要时再引入 tokenizer。
- **提示词与回合包装**：契约不变，仍以 `prompt-and-context.md` 为准。
- **输出预算**：64 KiB 直通，超出落盘到 `.tool-output/` 并返回 8,000 字节首尾预览，不变。

### 7.4 本地工具与项目指引

- 工具集 `read`、`write`、`edit`、`bash`、`grep`、`find`、`ls`；`edit` 保持精确字符串替换与 diff 反馈（`similar`）；`grep` 与 `find` 基于 `ignore`。
- 行为契约以现有 TS 输出为准，用**对照测试**移植（§11.2）。
- `AGENTS.md` 的惰性发现、去重、压缩时随带，逻辑不变，放在 `meepo-tools`。
- 媒体：服务端图片经 HTTP 获取，`image` crate 下采样到 ≤ 2048×2048、EXIF 旋转、JPEG 质量 85。

### 7.5 server 托管工具

记忆、`CronCreate`/`CronList`/`CronDelete`、`TicketCreate`、`ImSend`、`AskUserQuestion` 全部是 server 托管工具，走 `tool.call`。server 在 `run.dispatch` 里给出本次 run 的工具声明（名称、描述、JSON Schema 参数、可用范围），worker 把它们当作普通工具暴露给模型，并原样转发调用。

- 好处：新增一个 server 工具不需要发布新 worker，也不需要升级协议；插件将来向 server 注册工具时走同一条路。
- 保持：暖会话沿用启动时的工具集，只在冷启动时变化（保护 prompt cache，与现行规则一致）；声明按名称排序，保证字节稳定。
- 授权不变：每个工具声明 `availability`，server 在调用时按 run 的类型与租约再校验一次，worker 声明的内容不被信任。

### 7.6 MCP

`meepo-mcp` 以 rmcp 实现现有语义：`mcp__<server>__<tool>` 命名、30 秒连接超时与 60 秒调用超时、reference-counted generation（热重载失败保留旧 generation）、子进程环境剥离 `MEEPO_*`、ticket 运行时附带 `meepoIdempotencyKey`。`worker.toml` 的 schema 保持不变。

## 8. 插件机制

分四层，按真实需求启用：

| 层  | 形态               | 传输与隔离                                                                        | 适用                               | 何时做                   |
| --- | ------------------ | --------------------------------------------------------------------------------- | ---------------------------------- | ------------------------ |
| 1   | MCP server         | stdio 或 streamable HTTP（rmcp）；进程隔离                                        | 第三方工具，任意语言               | 第一阶段，现状已有       |
| 2   | WASM 组件          | wasmtime + WIT（WASI p2）；进程内沙箱，按清单授权 net、fs、secret，带 fuel 与超时 | 提示词与 transcript 钩子、轻量工具 | 出现第一个真实钩子需求后 |
| 3   | 外部渠道连接器进程 | 与 worker 同一套 WS 信封，增加 `channel.*` 方法                                   | 新 IM 平台，任意语言               | 第二个 IM 平台出现时     |
| 4   | 外部 agent 后端    | ACP 子进程                                                                        | 用其他 agent 替代自研 loop         | 可选                     |

**现在就定、因为它属于协议的部分**：统一的插件清单与能力模型。

```toml
id = "acme.release-notes"
kind = "mcp"                    # mcp | wasm-hook | channel
entry = "…"

[capabilities]
net     = ["api.acme.example"]
fs      = ["task:read"]
secrets = ["ACME_TOKEN"]
```

WASM 宿主、`channel.*` 方法、ACP 出口不在本次实现范围。没有具体使用者就先上宿主属于推测性基础设施。不采用 dylib 动态加载（Rust 没有稳定 ABI）。

## 9. 仓库布局与迁移

### 9.1 回答「是否需要先重命名现有项目」

**不需要。** 理由：

1. Rust 放在新增的 `crates/` 与根 `Cargo.toml`，TS 在 `apps/`、`packages/`。两棵树路径不冲突，二进制名 `meepo-server`、`meepo-worker` 只存在于 `target/`。
2. 重命名现有 TS 项目会牵动 pnpm workspace、Moon 项目、`@meepo/*` 的 import、AGENTS.md、规格里的路径，收益为零。
3. 终点是删除 TS 的 server 与 worker，而不是长期共存；重命名只是多一次无意义的改动。

唯一需要处理的重名是**运行时**：同一台部署主机上旧新两套同时存在时，数据目录与端口必须不同（§9.5）。

### 9.2 备选方案

| 方案                                           | 结论                                                                                                                                                                       |
| ---------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| A 同仓库 `crates/` 新增、不改名（**采用**）    | 共享 specs、Console、CI；切换时删除 TS，历史由 git 保留                                                                                                                    |
| B 新建独立仓库                                 | specs 与 Console 要跨仓库同步，契约单一来源会被拆开                                                                                                                        |
| C 先重命名 TS 为 `legacy-*` 再让 Rust 占用原名 | 大量无意义的改动；原名占位没有实际价值                                                                                                                                     |
| D strangler：先用 Rust 实现 worker，说 v3 协议 | 能更早交付一部分 Rust，但 v3 的形态（逐事件请求、每工具一个 RPC、媒体走 JSON）会把新设计锁在旧协议里，还要写双栈适配层。在零用户的前提下，这笔适配成本超过它换来的增量价值 |

### 9.3 目标目录

```text
meepo/
  Cargo.toml                  workspace；resolver 3；统一 lints 与依赖版本
  rust-toolchain.toml         固定 stable 版本（MSRV 随 larksuite 的 1.95 起）
  deny.toml                   cargo-deny：许可证、advisory、重复依赖
  crates/…                    §5.2
  apps/meepo-console/         保持
  apps/meepo-server/          TS，冻结，切换后删除
  apps/meepo-worker/          TS，冻结，切换后删除
  packages/core/、protocol/   切换前保持原样（TS server 与 worker 仍在用）；S7 删除 TS 后，包内类型与常量换成生成产物，包名与入口不变，Console 的导入不用改
  packages/sdk/               占位，切换后删除
  specs/                      随切片就地改写（§9.7）
```

### 9.4 构建与质量门

- **Moon 继续作为统一入口。** 在 `.moon/toolchains.yml` 增加 Rust 工具链，Rust 项目的 `moon.yml` 显式声明 `lint`（`cargo fmt --check` 加 `cargo clippy -D warnings`）、`typecheck`（`cargo check`）、`test`（`cargo test`）、`build` 任务，使 `pnpm check` 仍是唯一入口，pre-commit 的 `--affected` 机制照常工作。不依赖 Moon 对 Cargo 的任务推断（S0 验证）。
- **codegen 任务**：`cargo run -p meepo-protocol --bin export-schema` → `json-schema-to-typescript` → 先写入各包的 `src/generated/`，与现有手写类型并存；CI 校验提交内容与生成结果一致，并用一个类型层面的测试断言生成类型与现有 `@meepo/core` 实体、`CanonicalEvent` 互相可赋值（S6 的契约对齐依据）。S7 才把包的对外导出切到生成产物。
- **Rust 质量规则**：clippy 全开并 `-D warnings`；生产代码禁止 `unwrap` 与 `expect`（测试除外，用 lint 强制）；`#![forbid(unsafe_code)]` 为默认，需要时（进程组、信号）在单点显式放开并注释理由。
- **依赖**：`Cargo.lock` 提交；0.x 关键依赖（genai、larksuite-oapi-sdk-rs）用 `=` 精确锁，升级单独提交并附变更日志阅读结论；`cargo deny` 检查许可证与 advisory。

### 9.5 数据与切换

- **新栈使用全新的数据目录与数据库。** 不迁移旧 SQLite，也不迁移旧 journal（旧 journal 是 pi 的消息格式，与新 `Message` 不同，且没有用户）。schema 以当前最终结构为**基线迁移 1**，此后保持 append-only。
- **配置不变**：`worker.toml` 的 schema 与 `MEEPO_*` 环境变量保持，运维习惯不受影响。
- **可选的轻量导入**：只导入不含密钥的配置与记忆，即 Space 配置、成员、Model 与 Channel 的非密钥字段、记忆条目。做成一次性脚本，读旧 server 的 REST，写新 server 的 REST。**不能导入的**：Model 的 `apiKey`、Channel 的 `appSecret`（REST 从不返回明文，规格要求它们不离开 server）、worker 的 enrollment token 与 space 的 webhook token（只存哈希）。这些在新栈里重新录入或重新签发，worker 用新 token 重新注册。不导入会话与 transcript。
- **飞书连接是排他的**：同一个飞书应用的长连接事件只投递给一个连接的客户端，所以新旧两栈不能同时持有同一个应用。预发布验证用**另一个测试应用**；切换时先停旧栈再启新栈；回滚同理，先停新栈。
- **切换步骤**：预发布环境（测试应用）回归目录全量通过 → 停旧栈 → 以新数据目录启动 Rust server 与 worker → 重新录入密钥、签发 token → 导入脚本灌配置与记忆 → 在真实飞书应用上冒烟。
- **回滚**：旧 TS 构建打 tag（`legacy-ts-final`）并保留到切换后稳定期结束；回滚就是停新栈、用旧数据目录重启旧栈。切换后在新栈产生的数据不回流旧栈，这在零用户阶段是可接受的。稳定期结束后一次提交删除 `apps/meepo-server`、`apps/meepo-worker`、`packages/sdk`，并把 `packages/core`、`packages/protocol` 换成生成产物。

### 9.6 冻结规则

- 从 S1 开始，TS 的 server 与 worker **只接受缺陷修复，不加功能**。TS 作为已部署系统继续服务，同时是 Rust 的行为对照物。
- 必须赶在切换前上线的新功能：先改规格，再同时落到 TS 与当前切片的 Rust，或者推迟到切换后。这是需要你拍板的一条（§15）。

### 9.7 规格同步

规格已经实现无关，所以只有几处需要随切片改写，其余原样复用。每个切片完成时就地改写对应常青文档（不留补丁式记录）：

| 文档                                                         | 改动                                                                                                           | 时机           |
| ------------------------------------------------------------ | -------------------------------------------------------------------------------------------------------------- | -------------- |
| `architecture/worker-protocol.md`                            | 整篇按 §6.2 重写为 v1                                                                                          | S1             |
| `architecture/worker-data-plane.md`                          | 去掉对 pi 的引用；journal 改为自有 `Message` 格式；模型选择改为多 provider；工具列表与输出预算保持             | S2             |
| `architecture/domain-model.md`                               | `Provider.kind` 扩展为多协议；`Run` 增加 `dispatchEpoch`；新增 `tool.call` 的幂等记录（随 run 保留）；其余不变 | S1             |
| `architecture/backend-layering.md`                           | 「Current Implementation Notes」由 TS monorepo 改为 Rust workspace，强制机制由 ESLint 换为 crate 依赖          | S1             |
| `features/prompt-and-context.md`                             | 明确压缩摘要请求的序列化格式（不再沿用 pi 的实现）；其余提示词与回合包装不变                                   | S2             |
| `architecture/system-overview.md`、`server-control-plane.md` | 仅「Current Implementation Notes」中与实现语言相关的句子                                                       | S4             |
| `testing/regression-catalog.md`                              | 增加多 provider 与协议故障注入用例                                                                             | S2             |
| `AGENTS.md`、`README.md`                                     | 项目结构、构建与校验命令、编码约束（TS 严格模式换为 Rust 约束）                                                | S0 起，S7 终稿 |

## 10. 切片计划

竖切片，每个切片都是端到端可运行的，不做「先写完所有 crate 再联调」。规模用相对大小 S、M、L 表示，不给日期。

| 切片 | 内容                                                                                                                                                                                                                                                                       | 规模 | 出口条件                                                                                                                                                                |
| ---- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| S0   | 脚手架：Cargo workspace、Moon 的 Rust 工具链、CI、cargo-deny、schema 到 TS 的生成流水线（协议故障注入、写 actor、loop 原型三个 spike 已完成，见 §14）                                                                                                                      | M    | `pnpm check` 同时跑 TS 与 Rust 的 lint、typecheck、test；生成类型与提交一致；三个 spike 的结论已写入规格与实现                                                          |
| S1   | `protocol` + `core` + `store` 的最小集（Space、Model、worker enrollment、Session、Run、事件）+ server 的 worker hub、Authenticator、Console mailbox 与对应的最小 REST + worker 的 hello、reconcile、heartbeat、dispatch、events、`tool.call`（一个回显工具）+ 脚本化假模型 | L    | 从 Console 发 mailbox 消息 → run → 事件落库 → Console 可见；断线重连、围栏、缺口重发、旧 epoch 重放的故障注入测试全过；`worker-protocol.md` 已重写                      |
| S2   | `agent` + `model-genai` + `tools` + journal + 压缩 + 输出预算 + 项目指引 + 媒体（HTTP 端点）+ 提示词拼装（记忆图在 S4 之前为空）                                                                                                                                           | L    | 工具输出、提示词、项目指引、压缩的切点与截断逻辑的对照测试通过（§11.2）；四种协议用真实 key 复测通过，含 reasoning 强度到各 provider 参数的映射；journal 冷启动精确回放 |
| S3   | `channel-feishu`：inbox 与去重、决策链、卡片流与 outbox、提问卡、媒体代理、停机补读；server 托管工具 `im.send`、`question.ask`                                                                                                                                             | L    | 回归目录中 IM 相关用例全部通过                                                                                                                                          |
| S4   | tickets、schedules、记忆、webhooks、其余 `Tx*` 与各类 sweep、鉴权与加密；server 托管工具 `memory_*`、`cron_*`、`ticket_create`                                                                                                                                             | L    | ticket、schedule、记忆相关回归用例通过                                                                                                                                  |
| S5   | MCP 宿主与 `worker.toml` 热重载（只涉及 worker，可与 S3、S4 并行）                                                                                                                                                                                                         | M    | MCP 相关回归用例通过                                                                                                                                                    |
| S6   | REST 逐路由与 Console 契约对齐（类型层面的互相可赋值测试，Console 仍用现有包）；预发布环境全量回归                                                                                                                                                                         | M    | 回归目录全绿；Console 业务代码零改动即可对接                                                                                                                            |
| S7   | 切换与清理（§9.5）；包内类型换为生成产物                                                                                                                                                                                                                                   | S    | 新栈在真实飞书应用上冒烟通过；稳定期后删除 TS；`AGENTS.md`、`README.md` 定稿                                                                                            |

排序理由：S1 先把协议与围栏这条最容易出错的链路打通并做故障注入；S2 把工作量最大的 agent 层放在飞书之前，这样飞书阶段可以用真实 agent 联调；S3 与 S4 是把现有功能逐块搬过来，其中 server 托管工具跟随各自的领域落地；S5 与它们互不依赖。

**S0 交付状态与结转。** S0 已交付：Cargo workspace、Moon 任务、schema 到 TS 的生成与一致性检查、`cargo deny`、三个种子 crate（`meepo-protocol`、`meepo-server-store`、`meepo-agent`）。留给后续切片的事项：

- **事件平面参考模型（已删除）**：原 `meepo-protocol/tests/event_plane_model.rs` 是 S1 之前的可执行模型。真实实现现在由 `meepo-e2e` 覆盖：断线续传、丢 ACK 去重、过期 epoch 围栏、重连对账、租约过期与 pre-step barrier 各有定向测试（经变异验证），`tests/chaos.rs` 在 12 个种子下对真实 server 与 worker 随机切断连接、丢弃上行或下行字节，断言事件逐条恰好存一次、`seq` 无缺口、转录只有一条回复且 run 完成（关掉去重与缺口规则会让它超时失败）。单条 TCP 连接内不会乱序或重复请求，旧连接与旧 epoch 的重放由 `raw_protocol` 覆盖，所以模型中的“乱序/重复”组合没有对应的新场景。规则只剩一份。
- `meepo-agent` 的 `ModelRequest` 只有消息列表；系统提示词、工具声明、推理强度在 S2 随 `model-genai` 加入。`Agent` 的 steer 队列只在回合内的安全点消费，上一回合遗留的 steer 会进入下一回合，S2 接入真实发送方时一并明确。
- journal 目前不做 `fsync`：只防进程崩溃，不防断电；断电后的丢失由 `run.reconcile` 与 server transcript 兜底，是否需要 `fsync` 在 S2 根据开销决定。

**S1 交付状态与结转。** S1 已一次性交付：协议完整类型与 `worker-protocol.md` v1 重写；`meepo-core`、`meepo-rpc`、`meepo-server-domain`、`meepo-server-http`、`meepo-server`、`meepo-worker`、`meepo-e2e` 七个新 crate（依赖 DAG 见 `backend-layering.md`）；Console mailbox 消息 → 派发 → 事件落库 → 可见的闭环，以及断线重连、fencing、gap 重发、过期 epoch、租约过期的故障注入测试。留给后续切片的事项：

- 方法名按实现定为 `events.append` / `ackedThrough`（S0 spike 中的旧名不再使用）。
- 模型凭据在 SecretCodec 之前明文入库（S4）；工具载荷 64 KiB 上限、run `timeoutSeconds`、工单派发（目前以 `unsupported` 拒绝）、`session.snapshot`、compaction、`prompt.*`、media、memory、cron、IM 工具均未实现。
- worker 只支持 `ws://`（跨网络需反向代理终结 TLS）；推理片段不产生事件；`run.delta` 尚未合并发送。
- 真实模型与飞书的 spike 6、7 需要用户经环境变量提供凭据，未执行。

**S2 分步交付状态。** S2 体量为 L，按下列步骤交付，每步独立可验证。

- **S2.1（已交付）模型契约与 genai 适配**：`ModelRequest` 带系统提示词、按名称排序的工具声明、推理强度与输出上限；`Usage` 归一为互不重叠的五个计数；错误分为可重试（读取 `retry-after-ms` / `retry-after`）、截断、致命；loop 按 1、2、4 秒退避重试 3 次，取消可打断等待，超过 60 秒的服务端提示直接失败，输出被截断的响应丢弃其中的工具调用并以 `output_limit` 失败。新 crate `meepo-model-genai`（genai 精确锁 `=0.7.7`）在四种协议上用 mock 服务验证：流式文本与推理、工具调用拼装、usage 归一、签名/加密 reasoning 的无状态回放（Anthropic、Gemini、Responses，及 OpenAI 兼容的 `reasoning_content`）、跨协议丢弃他家 reasoning、Gemini 无 id 调用的唯一化、HTTP 错误经 `WebStream` 装箱的还原、无终态事件的流判为截断、丢弃接收端即断开连接。worker 把 `ModelConfig` 映射为端点，`MEEPO_MODEL=echo` 保留无模型冒烟；server 工具声明（名称、描述、参数 schema）进入请求。`meepo-e2e` 增加经真实协议客户端的一轮 server 工具往返。
- **S2.2a（已交付）本地工具四件套与输出预算**：新 crate `meepo-tools`（read / write / edit / bash，`local_tools()` 返回已套预算守卫的工具集）。行为契约取自 pi 的同名工具：read 流式取行窗口（2,000 行 / 50 KiB，续读提示、超长首行提示、offset 越界错误、macOS 截图文件名变体），write 建父目录并按文件串行，edit 针对原文匹配、唯一且不重叠、精确失败后退到归一化比较（NFKC、行尾空白、弯引号、破折号、特殊空格）并保留 BOM 与 CRLF，容忍 `edits` 为 JSON 字符串、单个对象与顶层 `oldText/newText` 三种畸形参数；bash 独立进程组、超时与取消整组强杀（macOS 先 SIGSTOP）、stdout/stderr 合并、退出后 100 ms 静默即放弃仍占管道的后台进程、尾部 2,000 行 / 50 KiB 与完整输出落 `.tool-output/bash-<uuid>.log`（0600）、非零退出 / 超时 / 取消均为失败结果；子进程环境去掉 `MEEPO_*`（`.cargo/config.toml` 为此给测试进程设一个 `MEEPO_TEST_SECRET`）。输出预算守卫 `Budgeted` 包住本地与 server 工具：64 KiB 直通，超出写 `<taskDir>/.tool-output/<uuid>.json`（0600）并返回 8,000 字节首尾预览加路径。worker 的会话目录为 `<dataDir>/sessions/<sessionId>`，journal 移到 `<dataDir>/journals/<sessionId>.jsonl`（与规格一致，不再与目录混放），`session.close` 同时删除两者；server 工具与本地工具重名时本地优先。`meepo-e2e` 增加 write → bash → read 经真实 worker 的往返。
- **S2.2b（已交付）grep / find / ls 与项目指引**：`grep`（`grep-regex` + `grep-searcher` + `ignore`，限制与上下文逻辑对照 pi 的 `hits` 状态机，行超 500 字符截断、遇 NUL 的文件按二进制放弃）、`find`（`globset`，无 `/` 的模式匹配任意深度的名字，含 `/` 的匹配相对路径，全小写模式忽略大小写）、`ls`；三者都遵守 `.gitignore`、包含隐藏文件、永不进入 `.git`，并按路径排序输出（pi 依赖 rg/fd 的无序输出，这里为提示前缀稳定改为有序；另外 `.gitignore` 在非 git 目录里也生效，与 rg 略有差异）。`AGENTS.md` 惰性发现：`touch`（各工具的触点与 bash 命令的路径词法）、`instruction_files`（`.git` 根判定、根到触点目录的链、sha256 前 12 位摘要、16 KiB 截断）、`InstructionLedger`（每次 run 从消息里扫标记行重建，不另存）、`WithInstructions` 包装器套在预算守卫内侧（附加后超 64 KiB 则留待下次触点）。worker 在 `Agent::resume` 后调用 `ledger.restore`，e2e 验证跨 run 不重发。`edit` 的 diff 详情仍未生成（pi 只给 UI）。
- **S2.2 结转**：（1）对照测试由阅读 TS 源码手写期望值，未对 TS 工具做逐字节比对；若要机械对拍，需要在 pi 仓库装依赖后用同一批夹具跑出黄金输出。（2）bash 的 `MEEPO_IDEMPOTENCY_KEY` 与 `TZ` 随 ticket 派发与 `prompt.prepare` 的冻结时区落地时接入。（3）`session.close` 目前不等待工具收尾就删目录，规格要求等待。（4）read 遇到图片只返回“当前不能附图”的说明，随 S2.4 接入 `Part::Image`。（5）read 的 `offset`/`limit` 只接受非负整数，pi 额外容忍小数与负数 limit。
- **S2.3a（已交付）压缩对齐与项目指引收尾**：`meepo-agent` 的压缩拆成 `agent/compaction.rs`：触发估算改为“最近一次完整响应上报的 usage（含系统提示词与工具声明）+ 其后消息”与纯文本估算取大；摘要请求改为单次纯文本请求（`[User]` / `[Assistant]` / `[Assistant tool calls]` / `[Tool result]` 序列化，工具结果截 2,000 字符，推理只留文字不带签名，不带工具、不设输出上限，`ModelRequest.max_output` 因此改为 `Option<u32>`，推理强度沿用回合设置）、结构化提示词、过程静默不向 sink 发 delta；摘要失败（出错、空文本、撞 token 上限）不再保留全量历史等下一轮，而是丢弃旧消息、保留预算内的尾部并写入说明（尾部超预算则改为对话文本末尾 16,000 字节的摘录），经 `Compacted` 事件落成 `context_note`；新增 `CarryOver` 钩子（阻塞线程调用），由 `InstructionLedger` 实现：按“根文件优先、最近项目优先、嵌套文件按新近度”重读磁盘上的 AGENTS.md，逐文件与总量上限（默认 16 KiB / 32 KiB，环境变量可调，文件上限不得小于 1 KiB 且不得超过总量），尾部仍持有同摘要的文件跳过，合并进 `<system_note>` 内；账本新增项目与文件的新近度、`active_project_note()`（项目变化或压缩后才再次声明）；worker 每回合在输入前加 `<current-time>`（UTC，暂无冻结时区）与 `<active-project>`。e2e 覆盖跨 run 的项目声明与压缩把指引带进摘要。
- **S2.3b（已交付）提示词两阶段**：协议新增 `prompt.prepare` / `prompt.record`（都要求持有租约的 `running` run）；server 在 session 首次提示时渲染 `base`（人设、空间描述、时区规则、通道、创建时刻、执行边界、空间指令、项目指引规则、仓库提示、coding 预设）并连同时区冻结在 session 记录上（`INSERT … WHERE identity IS NULL`，并发首次提示取先到者），此后原样返回；全局指令与记忆纪律、Memory Map 在 S4 前缺省。`spaces` 新增 `description / instructions / timezone / prompt_preset / repo_url / default_branch`，`PATCH /api/spaces/:id` 校验 IANA 时区（`jiff` 内置时区库，`meepo-core::format_time` 是 server 与 worker 共用的模型可见时间格式）。worker 渲染第二阶段（工作目录、投递规则、按名称排序的工具目录、派发的 contribution），并把渲染结果 `prompt.record` 回 server；`<current-time>` 改用冻结时区带偏移量，bash 的 `TZ` 同步设置。冻结身份与快照存为 session 列而非规格中的 `prompt_identity` / `prompt_snapshot` 事件，因为 server 还没有 session 级事件日志（见 S2.3c）。技能索引、Cron/Ticket 编排语句随各自功能落地。
- **S2.3c（部分交付于 S5）转录重建**：`session.snapshot`、无 journal 冷启动时的转录重建与 `resetContext` 的服务端语义已交付（见下方 S5）；`session.compaction` 与冷启动压缩已于 S5.5 交付（项目指引随带见 S5.6、S5.7）。
- **S2.3d（已交付）steer**：协议新增通知 `run.steer {runId, dispatchEpoch, text}`；worker 在 agent 创建前先暂存、创建后转交，回合结束后静默丢弃。`Agent` 的 steer 队列归属明确为“同一个 `Agent` 实例的回合”，而 worker 每个 run 新建 `Agent`，所以遗留的 steer 不会泄漏到之后的回合；最终回复期间到达的 steer 会触发多一次模型请求，不再被吞掉。server 仍无发送方（`urgent` 送达仍是中止并开新 run），所以没有端到端测试，只有 agent、worker 层与协议的测试。
- **S2.4（已交付，端点除外）媒体**：`Part::Image` 与 `ToolOutput.images`；provider 只接受用户消息里的图片，所以循环在一步的全部工具结果之后追加一条带图片的用户消息（journal 原样保存，压缩摘要里以 `[image]` 标记、估算每张按 1,200 token）；`read` 对图片文件按 `image` crate 解码、应用 EXIF 方向、长边缩到 2048、透明处铺白、重编码 JPEG（质量 85），拒绝超过 10 MiB 或 40 百万像素的文件；`imageInput=false` 时只回一条带路径的说明。genai 适配对 OpenAI Chat 与 Anthropic 的图片请求体做了 mock 验证（Gemini 与 Responses 未单独验证，需真实 key 复测）。HTTP 媒体端点、`media.read` 与 `.media` 缓存延后到 S3：目前没有产出图片引用的 IM 来源。
- **S2.5（已交付，从 S4 提前一部分）模型注册表**：真实 key 复测需要在后台配置 provider，而不是靠环境变量，所以把 `Provider → ModelEntry` 注册表与加密提前做了。`/api/providers`、`/api/models`、`/api/model-options`（GET/PUT/DELETE，规格已有）、`PUT /api/spaces/:id/model { model?: { modelId?, thinkingLevel? } }`；provider 的 key 用 AES-256-GCM（`aes-gcm` 0.11，随机 nonce，以 provider id 作关联数据，复制到别的行就解不开）加密存库，`MEEPO_SECRET_KEY`（64 位十六进制）**必填**，Rust 版没有“开发模式明文”回退。`kind` 取 `openai / openai_resp / anthropic / gemini`（原规格的 `openai-completions` 是 TS 时代的单协议名）。`Space.model` 改为 `{modelId?, thinkingLevel?}`，无选择时跟随注册表默认；第一个登记的模型自动成为默认。dispatch 在领取 run 时解密并只在 `thinkingLevel` 属于该模型强度集合时带上；解密失败只让该 run 以 `credentials_unreadable` 失败，不阻塞其他空间。旧的平铺 `models` 表与 `POST /api/models` 被替换，不做兼容。仍未做（S4/S6）：全局 admin 与空间成员鉴权（现在只有一把 admin token）、`/api/settings/instructions`、渠道注册表、Console 所需的 `/api/me` 等，所以 TS Console 暂时接不上。
  **S4 分步交付状态。** 记忆已先行交付；本步交付 tickets、schedules、webhooks 与对应的 agent 工具。

- **S4.2（已交付）tickets、schedules、webhooks**：`tickets` 表与 `runs` 重建（`session_id` 可空，`ticket_id`、`attempt`，二者恰有其一）；迁移在 `PRAGMA foreign_keys=OFF` 下重建表，并在结束时自查 `foreign_key_check`。工单状态机、三次上限、24 小时未认领失败、保守重试（`retry_decision`：未开始、`idempotent` 或工具轨迹只读才自动重试，否则 `manual_review`）、取消围栏与 origin 回执都在同一个 SQLite 事务内完成，所以没有单独的回执队列要恢复。调度：5 字段 cron（jiff 处理时区与夏令时，空缺取平移后的瞬间、重叠只触发一次）、确定性抖动、错过触发合并、7 天过期、50 条上限、`TxFire` 原子触发（`last_fired_at` 乐观校验）；调度器每秒一拍，每条调度各自一个事务。Webhook：空间令牌（只存哈希）、`Idempotency-Key` 30 天去重、每空间每分钟 60 次的内存窗口（`429` 带 `Retry-After`）。agent 工具 `CronCreate`/`CronList`/`CronDelete`/`TicketCreate` 仅对 session 开放，`tool.call` 对工单 run 拒绝 `SessionOnly` 工具。worker 执行工单：每次尝试独立目录 `<dataDir>/tickets/<id>/attempt-N` 与全新 journal，`MEEPO_IDEMPOTENCY_KEY` 进入提示词与 bash 环境，最终文本作为 `resultSummary`。
- **S4.2 结转**：认领时不做 `activeSlots/maxSlots` 的负载比偏好；限流器进程内存；MCP 的幂等键元数据等 MCP 宿主（S5）；工单的 run 超时（`timeoutSeconds`）仍未实现。

**S3 分步交付状态。** 飞书渠道按下列步骤交付。

- **S3.1（已交付）核心链路**：新 crate `meepo-feishu`（pbbp2 帧手写编解码、长连接含重连/心跳/分片/确认、OpenAPI 客户端含租户 token 缓存与失效重试、CardKit 卡片、入站规范化、网关、流式卡片投影、按渠道的运行时监督）。server 侧新增 `ImStore`（`0007_im.sql`：`processed_messages`、`run_cards`、`sessions.anchor_message_id / prewarm_card_id`、`session_events.external_id`）、`ImService`、纯函数 `decide`（对应 TS 的 `decideInbound`）、`WorkerLink` 与 `LiveBus`（`run.delta` 转发给卡片）。dispatch 现在带真实的 `sessionKind`、`source` 与图片引用。渠道在后台增删改后 10 秒内生效；路由类编辑（绑定群、白名单）不重连。e2e 用假飞书（HTTP + WebSocket）覆盖私聊、去重、无 worker 提示、`/new`、群聊话题（处理中卡片被首个 run 接管）、停止按钮、不支持类型。
- **S3.2/S3.3（已交付）聊天上下文与工具**：引用消息折叠、话题历史与主流上下文导入（新会话与运行中的 `_group` 会话）、其他 bot 消息实时记录、启动补漏（24 小时、每群 200 条）、入站图片（`POST /worker/media`，租约加"本 run 自己的图片"双重校验；worker 缓存原图、给模型降采样的 JPEG）、`ImSend`（出站记录与无会话窗口的积压投递）、`AskUserQuestion`（卡片、回调、取代、到期扫描、唤醒回合）。迁移 `0008_chat_context.sql`（`session_events.history_only/delivered_run_id`、`bot_posts`、`questions`）。与 TS 的差异：不再有 `context.append`，仅历史条目随会话下一个回合的 prompt 一起送达（热、冷、离线 worker 同一路径，且不可能误触发回合）；工单结果经由被唤醒的发起会话自己的回复进入聊天，不设单独的会话通知；失败的入站事件在内存中重试三次（2 s、4 s）后才记日志丢弃。

**S5 分步交付状态。** MCP 宿主、`worker.toml` 热重载与转录重建。

- **S5.1（已交付）MCP 宿主与热重载**：新 crate `meepo-mcp`（rmcp 3.13 客户端，stdio 与 Streamable HTTP）。`[mcp.<name>]` 的名字、`command/args/env` 与 `url/headers` 校验在连接前完成；工具名 `mcp__<server>__<normalized>`，规范化后重名拒绝；子进程环境剥离 `MEEPO_*`；连接 30 秒、调用 60 秒（或 `timeoutSeconds`）；ticket 运行的 `callTool` 带 `_meta.meepoIdempotencyKey = <ticketId>-<attempt>`。一代（generation）按引用计数存活，取出的工具也持有它，所以最后一个使用者结束后旧一代才关闭。worker 每 2 秒轮询 `worker.toml` 内容（被拒的内容 30 秒后重试），`mcp` 与 `modelDefaults` 一并原子重载；环境变量钉住的思考强度高于文件；启动时连接失败中止 worker（与 TS 一致），之后重载失败保留上一代。Rust worker 没有常驻 runner，所以“warm 会话固定一代”落为：会话从启动它的回合起固定“MCP 一代 + 默认思考强度”，空闲超过 `sessionTtlMs` 或 `session.close` 时释放；ticket 与冷会话取最新。
- **S5.2（已交付）转录重建**：协议新增 `session.snapshot { runId, dispatchEpoch, afterSeq?, limit? }`（需持有租约的 `running` turn；页默认 50、最多 500 条，另按 512 KiB 载荷截断以保证单帧放得下）。服务端只返回该 run 自己的输入条目之前的条目，并去掉该 run 的 prompt 已携带的仅历史条目，所以排在它后面的回合与随 prompt 送达的导入都不会重复。`turn.dispatch` 的 `resetContext` 由服务端按“会话最近一个已开始的 run 在别的 worker 上执行”计算。worker 在 journal 缺失或为空时分页读取，按字节预算保留最新条目（约每 token 2 字节的窗口），映射为消息（说话人包装与时间、`system_note`、`assistant_text`、按序配对的 `tool_call/tool_result`、未完成调用的“结果未知”合成结果），写入新 journal 后再恢复。差异：转录没有推理块，也不记录哪些调用同属一条助手消息，按出现顺序分步；历史图片以说明替代；`tool_call` id 不做跨 run 去重（本 worker 的 id 唯一）。共用的历史渲染下沉到 `meepo-core`，server 注入 prompt 与 worker 重建同源。
- **S5 结转**：冷启动压缩的项目指引随带；对已有 journal 的 worker 不再补取转录增量（依赖 `resetContext` 保证 journal 是当前的）。
- **S5.4（已交付）持久化收件箱**：迁移 0010 的 `inbound_inbox(channel_id, message_id, event, received_at)`。实时消息事件先落库再确认，处理成功后删除；三次处理失败后保留，下次启动先重放（跳过超过 24 小时的，并删除），再做群补读。重放靠 `processed_messages` 去重，所以重复无害。补读的消息不入库。与 TS 的差异：TS 的恢复循环每 2 秒重试未完成的事件，这里只在启动时重放。
- **S5.5（已交付）冷启动压缩**：迁移 0011 的 `session_compactions`；`session.snapshot` 首页返回最新的非降级摘要（须不触及该 run 自身输入及随 run 递送的 history-only 条目），`session.compaction` 记录 worker 的摘要（触及上述范围的一律拒绝，worker 视为非致命）。worker 的 `restore`/`cold_summary` 按 `min(256 KiB, 2×窗口)` 触发、保留最新 40 条且不拆工具调用对、分块（`min(32000, 窗口/4)`）续写摘要、失败降级为首尾摘录并向后继承降级、4 MiB / 4096 条硬上限显式失败。
- **S5.6（已交付）收尾四项**：①技能索引：worker 的 `skills` 模块按技能标准扫描 `skillsDir`（默认 `<dataDir>/skills`，支持 `~`，引入 `serde_yaml_ng` 解析 frontmatter），在 session 冷启动/ticket 起跑时渲染进系统提示词，session 在 `LiveConfig` 的租约里固定该索引直到闲置过期或关闭；未做 `.gitignore` 规则。②合并回合的发起人：`run_initiators` 并入被并入 run 的作者（停止按钮据此授权），`mergedSourceIds` 填平台消息 id（缺则 run id）；不新增存储列。③冷启动压缩的项目指引随带：被摘要替换的条目里的指引标记连同保留条目一并进入账本，摘要笔记内附 `[Project instructions carried over]`；服务端缓存的旧摘要所覆盖的前缀的标记由 S5.7 补上。④摘要请求的 token 用量计入 run 的 `usage`。
- **S5.7（已交付）摘要缓存携带指引标记**：迁移 0012 给 `session_compactions` 加 `instruction_markers`（JSON 数组）；`session.compaction` 带 `instructionMarkers`（≤256 条、每条 ≤2 KiB，服务端校验），`session.snapshot` 的 `compaction` 原样返回。worker 从缓存摘要起步时把其标记并入账本，写回新摘要时带上“缓存标记 + 新替换条目的标记”（去重取最新 256 条）。这超出 TS 版（TS 在缓存摘要之前的前缀上同样丢失标记）。另修 `ask_user_question` 的一个竞态：卡片已发出、问题尚未记录时到达的按钮点击，现在等待记录而不是回“该问题已结束”。
- **S6（已交付）REST 契约对齐与全量回归**：`meepo-e2e/tests/rest_contract.rs` 把 Console 读取的每个响应从真实 server 抓成 `apps/meepo-console/src/api/contract-fixtures.generated.ts`，逐条 `satisfies` Console 自己的类型，漂移会让 Console 的 typecheck 失败（`MEEPO_UPDATE_CONTRACT=1` 重新生成）。审计发现并修复三处偏差：run 的 REST 形状（`work` / `terminalReason` / `usage`，不再外露 `prompt`）、工单尝试的事件改为转录形状、TS `Run` 补 `dispatchEpoch` / `ackedSeq`；规格里没有实现的 `GET /api/sessions/:id/snapshot` 从规格删除。回归目录的 API 与 FAULT 用例在测试部署上全部通过；IM-19 与合并作者的停止按钮仍只有 e2e 与存储测试覆盖。
- **S7 准备（已交付）**：`scripts/import-from-ts.mjs`（只导配置与记忆，按用户的身份头逐个导入其拥有的空间，缺 provider 密钥时在写入前中止，渠道缺密钥则跳过并报告；`meepo-e2e/tests/import_script.rs` 覆盖）与 README 里的切换与回滚步骤。切换本身（预发布全量回归、停旧栈、导入、打 `legacy-ts-final` 标签、稳定期后删除 TS）仍待执行。
- **S5.3（已交付）排队回合合并**：认领会话最旧的 queued run 时，服务端在同一事务内把该会话其余 queued run 并入它：被并入者落 `run_merged`、状态 `merged`、`merged_into_run_id`（迁移 0009），幸存者的 prompt 改为 `[queued message N]` 分块，图片合并。worker 不排队，所以没有 worker 侧合并；`initiatorIds` 与 `mergedSourceIds` 未填充。run 终态码：rebind/close/new 围栏的 run 记 `failed(interrupted)`。

- **出口条件中未满足的部分**：用真实 key 在四种协议上复测（需要你经环境变量提供，从未写入仓库）；`cache_control` 断点与 `prompt_cache_key` 未验证；Vertex 与 Bedrock 未覆盖；工具结果的 `is_error` 目前不随请求发给 provider（genai 的 `ToolResponse` 没有该字段，错误只体现在文本里）。

## 11. 测试与验证

### 11.1 测试迁移

- **领域与存储**：现有 8.8k 行 server 测试按聚合逐个移植，测试名保持对应，便于核对覆盖。`Tx*` 的多实体原子性只在 SQLite 实现上验证（与现有规则一致：内存替身不强制事务）。
- **协议**：新增故障注入层（断连、乱序、重复、延迟、旧 epoch 重放），属于 S1 的出口条件。
- **端到端**：`regression-catalog.md` 的用例是跨实现的验收标准，S3 起每个切片对照执行。

### 11.2 对照测试（利用 TS 仍然可运行这一优势）

下面这些部分用同一组夹具分别跑 TS 与 Rust 并对比。对我们自己定义文本的部分要求逐字节一致；对由 pi 生成文本的部分只要求逻辑一致，因为 Rust 版不再复用 pi 的序列化实现，也没有必要复刻它的字节：

- 工具输出：`edit` 的 diff 反馈、`read` 的截断、输出预算预览（逐字节）；
- 提示词拼装与回合包装、项目指引的发现、去重与携带（逐字节，文本由 Meepo 定义）；
- 压缩：切点选择（保留量、不拆分 tool_call 与 tool_result）、触发阈值、降级与继承规则（逻辑一致）；送入摘要请求的序列化格式在 `prompt-and-context.md` 里自行定义，不要求与 pi 相同；
- `croner` 的触发时间与 jitter 的确定性结果（逐值）。

夹具生成后存入仓库，之后只对比 Rust 与夹具；TS 删除后夹具依然有效。

### 11.3 模型层的验证

用真实 key 在四种协议上跑同一份原型（工具调用、reasoning 往返、取消、429、断流），并纳入回归目录；mock 服务保留为 CI 里的快速版本。

## 12. Rust 特有的注意点

1. **取消安全**：`tokio::select!` 会丢弃未完成的分支，持有部分状态的分支必须用取消安全的 API；每个 `.await` 持有的锁与缓冲都要想清楚。
2. **阻塞调用不进异步线程**：SQLite、文件系统大读写、图片解码用专用线程或 `spawn_blocking`。
3. **进程组**：bash 工具以新进程组启动，取消时杀整个组，否则孙进程残留。
4. **不在持锁时 `.await`**：用消息传递或把状态收进 actor，避免死锁与长持锁。
5. **异步 trait 的对象安全**：端口需要 `dyn` 时用 `async-trait`，装配点只有一个，装箱开销可忽略。
6. **流的终态**：任何外部流（模型、MCP、WS）「无终态事件就结束」都要显式当作错误处理（spike 发现 genai 在这点上静默）。
7. **大小写与单位**：持久化与线格式里的时间、大小、枚举用明确字段名与单位，serde 的 `rename_all` 统一为 `camelCase`（与现有 JSON 一致）。
8. **构建时间**：crate 切细、共享 `target`、CI 缓存；protocol 与 agent 可脱离 server 单测，开发反馈不依赖完整构建。
9. **静态链接**：Linux worker 目标 musl 静态二进制；bundled SQLite 与 rustls 避免系统依赖；提前验证 musl 下 genai、reqwest、image 的构建（S0）。
10. **版本与特性漂移**：关键 0.x 依赖精确锁，升级当作代码评审。

## 13. 风险与缓解

| 风险                                             | 影响                                 | 缓解                                                                     |
| ------------------------------------------------ | ------------------------------------ | ------------------------------------------------------------------------ |
| coding tools 与压缩的移植量大                    | worker 最大的工作量，pi 原本免费提供 | S2 先做四件套加现有压缩策略，用 §11.2 的对照测试当验收                   |
| 关键依赖仍是 0.x（genai、larksuite-oapi-sdk-rs） | 小版本升级可能破坏                   | 全部藏在自有 trait 后；精确锁版本；升级单独提交                          |
| 飞书的 Rust 生态薄，单人维护                     | 长连接或 CardKit 行为差异；上游停更  | S3 用真实应用回归；退路是 vendor（MIT）或自写帧层                        |
| 切换期 TS 与 Rust 并存的认知负担                 | 改错地方、规格漂移                   | 冻结规则（§9.6）；规格是唯一权威；每个切片对照规格验收                   |
| 团队 Rust 熟练度与编译反馈慢                     | 进度不确定                           | crate 切细、早期用 S1 的协议与故障注入积累经验；复杂并发集中在少数 actor |
| 模型层真实账号下的行为与 mock 不一致             | reasoning 回传、缓存、图片等         | S2 出口条件要求真实 key 复测；mock 仅作 CI 快速版                        |

## 14. Spike 记录

| #   | 问题                                                                                                                                                                                                           | 结果                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| --- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 1   | genai 能否承载四种协议                                                                                                                                                                                         | 通过（mock 服务）。同一段 loop 在四种协议上跑通；有 6 处差异由自有层兜底（§7.1）。原型：本机临时目录，未入库                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| 2   | Rust 对接飞书                                                                                                                                                                                                  | 离线部分通过：类型化入站消息（含 thread、parent、mentions）、`card.action.trigger` 的 `value`、`form_value`、`options` 与 toast 经 ack 帧回传、CardKit 的 `card_json` 字符串 body 可原样复用现有卡片 JSON、假凭证连真实网关得到预期的 `app_id is invalid`；SDK 自带 43 项 ws 单测本机全过。缺口：`idConvert` 无类型化封装（用 raw request）；`WsClient::start()` 出错时返回 `Ok`，错误只走 `on_error` 回调                                                                                                                                                                                                                                                                         |
| 3   | seq/ack/epoch 在断线重连下的正确性                                                                                                                                                                             | **通过（仿真）**。2 万个随机种子，注入丢请求、丢响应、重复请求、乱序、连接中断与新连接顶替、租约过期、`run_started` 之前换 epoch 重派（交给另一个 worker，或交回同一个 worker）。安全不变量全部成立：seq 连续无重复、只有当前 epoch 的事件被提交、`tool_call` 在副作用执行前已被服务端提交、终态后不再有写入。变异检查：去掉 epoch 校验、去掉屏障、去掉去重，各自都会被抓到。**发现一条必须写进协议的规则**：worker 必须按请求的 epoch 关联响应，旧 epoch 请求得到的 `fenced` 不能中止新一轮派发；不做的话，约 4% 的种子里新派发被误中止，run 以 `worker_lost` 收场（805 对 34）。局限：只仿真单个 run 的事件面与逻辑时钟，不含真实 WS、`run.dispatch` 被拒、ticket 语义           |
| 4a  | rusqlite bundled 的 FTS5 trigram                                                                                                                                                                               | 通过：CJK 与拉丁子串查询均命中，SQLite 3.55                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| 4b  | 单写 actor 能否承载 `Tx*` 语义                                                                                                                                                                                 | **通过**。单写线程加 `BEGIN IMMEDIATE`、4 个只读连接（WAL）。验证了：领域错误整体回滚；闭包 panic 后回滚且写线程继续服务；调用方取消（future 被丢弃）后已提交的作业仍整体执行完（全有或全无）；3000 个并发争抢 400 张 ticket 与 3 个各 2 槽的 worker，赢家数、claimed、runs 三者相等，槽位从未超限；写入突发期间 4 个读者无 locked 错误且读数单调；单行事务 4.8 万 tx/s（逐个 await）到 6.7 万 tx/s（并发提交）。**约束**：作业闭包里不能有 I/O 或 `.await`，否则会阻塞所有写入；取消语义要写进端口契约：一旦提交就会执行完，调用方只是拿不到结果                                                                                                                                  |
| 5   | 自研 loop 原型                                                                                                                                                                                                 | **通过（脚本化模型）**。约 250 行：先写 journal 再发事件；工具结果按调用顺序且并发执行；冷启动重放与现场上下文字节一致，且模型看到的前缀（含 reasoning 签名）与上一轮完全相同；模型流中取消不留半截 assistant 消息；工具运行中取消，工具收到取消并写入配对的 aborted 结果；steer 只在「工具结果之后、下一次模型请求之前」的安全点生效；崩溃遗留的未答工具调用在恢复时补写「结果未知」；无 `Done` 的流视为截断并重试；超过窗口 80% 触发压缩，保留尾部起点不落在工具结果上，journal 重放与现场一致。**约束**：取消靠工具自觉响应，工具不响应时 loop 会一直等，所以 bash 必须有「进程组强杀」的兜底，其他工具要有硬超时。局限：模型是脚本化的，没有接 genai；压缩切点用的是简化启发式 |
| 6   | 真实 key 与真实飞书应用复测                                                                                                                                                                                    | **待做**（需要测试凭证；凭证只走环境变量，不入库）                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| 7   | reasoning 强度到各 provider 参数的映射（OpenAI `reasoning_effort`、Responses `reasoning.effort`、Anthropic thinking budget、Gemini thinking budget）以及 `reasoning_content` 一类 OpenAI-compat 方言的真实行为 | **待做**（S2，需要真实 key）                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |

## 15. 待决策与开放问题

1. **冻结点**：是否从 S1 起冻结 TS 新功能？现有路线图里尚未完成的项（见 `20261206-capability-gaps-roadmap.md`）怎么处置：推迟到切换后，还是同时落两边。
2. **目标平台（已定）**：首版只覆盖 macOS 与 Linux（Linux 为静态 musl 二进制）；Windows 后补，届时 bash 工具用 job object 代替进程组，发布流水线（交叉编译、签名、分发）放在 S7 或之后。现有 worker 注册里的 `win32` 取值保留在协议枚举里，worker 在 Windows 上不会注册。
3. **屏障是否放宽到只覆盖 `tool_call`**：`tool_result` 与 `message_end` 之后不再等待 ack，才能显著减少往返；前提是 journal 先写已经保证了本地可恢复，且 reconcile 能处理「工具已执行、结果事件未确认」。涉及不变量，需要单独论证。
4. **Console 实时流是否改 SSE**：认证更简单（不需要一次性 token），但现有 WS 已可用且契约清晰，倾向保持。
5. **Postgres**：单实例假设保持；port 与 `Tx*` 的划分已经为将来留好缝，不在本次范围。
6. **`meepo-core` 是否承载 canonical 事件类型**：server 与 worker 共享的事件枚举放在 `core` 还是 `protocol`；倾向 `core`（它是领域概念，protocol 只负责信封与方法）。
7. **预发布环境**：切换前的全量回归需要一个与生产隔离的预发布部署（含测试用飞书应用与各协议的测试 key）。
