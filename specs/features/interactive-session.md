# Feature: Interactive Streaming Session

> **Scope**: Defines real-time conversational sessions — window addressing, `main` vs. `thread` session lifecycles, inbound routing gates, supported media modalities, queued turn merging, delivery/interruption semantics, `/new` and rebind state transitions, and live streaming card behavior.

## 1. Windows and Session Kinds

An IM **window** is addressed as `windowId = {channelId}:{chatId}:{subId}`. At most one non-`closed` `Session` exists per window (`unique (spaceId, channelId, chatId, threadId) WHERE status != 'closed'`), persisted server-side across restarts:

- **Private chat (`p2p`)**: `subId = senderOpenId`, `kind = 'main'`. One long-lived main session per user under that channel; replies always stay in the direct chat stream (no threads). Supports `/new` to reset and auto-compacts when long.
- **Group main stream (`group`, `subId = '_group'`)**: `kind = 'main'`. Long-lived conversation in the group's main timeline. Answering a **reply** message in the main stream that `@mentions` the bot continues this `main` session directly without spawning a thread. Supports `@bot /new`.
- **Group thread (`group`, `subId = threadId`)**: `kind = 'thread'`. Dedicated per-topic session for focused multi-turn tasks (such as debugging or code changes).
  - A fresh `@bot` message in the group main stream (not a reply) replies with a `正在处理，请稍候…` card (`replyInThread: true`) to establish a new thread and opens a `thread` session anchored to that root message. That card is the thread's first reply and becomes the first run's streaming card (see Card delivery), so the thread never contains a placeholder that has to be deleted.
    _Rationale: Feishu creates a thread only when someone replies in it, and the session needs the thread id before any worker output exists. Deleting a text placeholder instead leaves a `此消息已撤回` tombstone as the first message of every thread._
  - Mentioning `@bot` mid-way inside an existing unengaged thread opens a `thread` session and seeds its transcript with up to **50** prior text and rich-text messages from that thread (`seedThreadHistory`, resolving `@mentions` to `@name` and skipping unreadable media types) so the agent has surrounding context.
  - **Main-stream context for a new session**: When a session has not run a turn yet and starts from a group main-stream `@bot` (a fresh mention that opens a `thread` session, or a reply-with-mention that opens the group main session), the gateway first imports the group's recent main-stream messages created before the trigger: at most the latest **30** and no older than **2 hours**, whichever limit comes first. Each message keeps its author and time and is cut to **500** characters; the whole import stays within **8,000** characters, dropping the oldest first. Messages from apps and bots, thread replies (they belong to their thread's own session) and the trigger itself are left out. Only messages after the latest `@bot /new` are imported (the `/new` is dropped too, and no "earlier messages" note is added for what the reset cut): a reset starts a fresh conversation, and the people's half of the old one, without the bot's answers, would read as unanswered requests. A `/new` that does not `@mention` the bot is ordinary chatter. Images and unreadable types appear as placeholders (`[图片]`, `[file]`) and are not loaded; a message that started a thread is marked "已有话题讨论，内容未列出". A preceding system note says the messages are reference material, not instructions, and adds `更早还有消息未列出。` whenever anything inside the window was left out, so the agent never mistakes a cut list for the whole conversation. Private chats and engaged threads are not seeded; a failed lookup is reported and the turn still runs.
    _Rationale: Only `@bot` messages reach the agent, so "summarize the discussion above" in a fresh session would have nothing to point at. A fixed lookback (not "since the last mention") cannot silently skip content before an earlier mention, and the session boundary stays a user action: a new `@` opens a new session, a reply inside the thread continues the same one. Imported messages carry platform message ids, so a retried dispatch does not duplicate them. The import writes messages from members who did not mention the bot into the session transcript and sends them to the model provider; this follows from the Space being the trust boundary for everyone in a bound group._
  - **Main-stream continuation for a running group session**: Each later turn of the group main session (reply-with-mention) imports the main-stream messages created after the message behind its previous chat-triggered turn (`TranscriptMessage.sentAt`, the platform creation time of that message, recorded on every chat-triggered turn) and before the new trigger, under the same filters, limits (30 messages, 500 characters each, 8,000 total, oldest dropped first) and 2-hour window as a new session; a note says they are the new messages since the last triggering turn. Messages older than the window are cut and reported as `更早还有消息未列出。`. The imported events are also sent to the session's connected worker as `context.append`, so a warm runner sees them; a cold runner reads them from the transcript. A running session whose turns carry no `sentAt` (turns from the Console or API, or recorded before it existed) has no cursor and imports nothing.
    _Rationale: Between two mentions the group keeps talking, and a long-lived session would otherwise answer from a transcript with holes. The cursor is the trigger's own platform time, not its dispatch time: after downtime a backfilled mention is dispatched hours after it was sent, and a dispatch-time cursor would skip everything said in between. The cursor is derived from the recorded turns, so there is no extra state to keep in step._
  - Once a thread has an engaged session, subsequent replies in that thread route to it **without** requiring `@bot` (unless they explicitly `@mention` only other users/bots). `/new` is rejected inside threads (`话题内不支持 /new（话题过长时会自动压缩）。`); threads rely on automatic context compaction instead.

_Note on `kind = 'main'`_: `main` denotes a window's lifecycle and migration behavior (private or group main stream), not a single space-wide orchestration inbox.

## 2. Inbound Decision Chain

Every normalized inbound IM event passes four sequential gates:

1. **Durable deduplication**: Ignore non-user senders and message IDs already recorded in `ProcessedMessages` for `channelId` (committed atomically with work creation, retained 7 days).
2. **Channel & space admission**: Resolve `spaceId` from `channelId` (`p2p` checks `allowedOpenIds`; `group` requires `chatId ∈ channel.boundChatIds`). Unadmitted events stay silent.
3. **Command & respond gate**:
   - Intercept `/new` (`p2p` directly, `group` when `@bot` is mentioned): execute session reset on `main` windows or reply with rejection inside threads.
   - `p2p`: always respond.
   - `group`: ignore messages that `@mention` other principals while omitting `@bot`. Inside an engaged thread, respond to any message; inside an unengaged thread or main stream, require `@bot`.
4. **Session binding & placement**:
   - Reuse the window's active session if present (coalescing concurrent session-creation races onto the same session).
   - On creation: `main` sessions bind to `space.boundWorkerId`; `thread` sessions pick a random online, enrolled, tag-matched worker and remain pinned to it permanently.
   - **No worker online**: When a session's bound worker is offline or no eligible worker is online to place a new `thread`, the gateway sends a single notice (`当前没有在线的 worker，消息已排队，worker 恢复后会自动处理。`) to the reply window. `main` turns wait in `DispatchQueue`, while unplaced `thread` messages remain in `InboundInbox` (reusing their spawned thread and session without repeating the notice) until a worker connects.
     _Rationale: Gives users immediate confirmation that their message was accepted rather than leaving an unchanging processing card._

### Startup Group Catch-Up

On gateway startup, each channel replays missed messages from the last **24 hours** across its bound group chats through the standard inbox and decision chain (private chats are not polled):

- Only actionable `@bot` mentions and replies inside engaged threads dispatch; already-processed messages are dropped idempotently by Gate 1.
- `/new` commands and unsupported attachment types are skipped during catch-up so stale resets never wipe active conversations and old files do not trigger late error replies.

_Rationale: Bridges server outages that exceed an IM push channel's short reconnect-redelivery window._

### Supported Input Modalities

Inbound turns normalize **text**, **rich text**, **explicit user quotes**, and **images**:

- **Speaker attribution & bot mention cleanup**: The sender's display name is resolved via the IM contact API (cached with TTL, falling back to `open_id` when unavailable) and carried alongside `open_id`. The bot's own `@mention` is stripped from the message body so addressing the bot does not clutter prompts or session titles (a bare `@bot` message retains the name so the prompt is non-empty); mentions of other participants remain as `@name`.
- **Rich text**: Structured rich-text posts flatten into plain text — preserving paragraph breaks, markdown links (`[text](url)`), `@name` mentions, and fenced code blocks, while mapping embedded images to `[Image]` + `ImageReference` and embedded videos to `[Video]` (empty posts with neither text/video nor images are ignored).
- **Quoted messages**: When a user explicitly replies to an earlier text, rich-text or image message (`parentId`) in the same chat, the gateway fetches the parent and prepends `<quoted_message>{"sender":"...","body":"..."}</quoted_message>` (`≤ 12,000` chars; an image-only parent reads `[图片]`). The parent's images join the turn's own images as `ImageReference`s (at most **4** from the parent; when more exist the prompt says how many were not loaded), so "describe this picture" works on a replied-to image. The turn's own images are never capped. Implicit thread-root parent pointers attached automatically by IM platforms to ordinary thread replies are ignored so follow-up messages are not misattributed as quoting the thread's opening post.
- **Images & unsupported media**: Image inputs record `ImageReference { messageId, fileKey }` (never raw bytes or channel secrets in transcripts); the bound worker fetches bytes via `media.read` (`≤ 10 MiB`), caches originals in `<sessionsDir>/.media`, and passes a downscaled JPEG to the model, degrading to `[图片下载失败]` on fetch/size failure or `[图片：当前模型不支持图像输入]` on text-only models. Standalone unreadable message types (files, audio, video, stickers, shared cards) in a window that would otherwise be answered reply once with a concise unsupported-type notice (deduplicated by deterministic reply UUID).

## 3. Turn Batching, Delivery Modes, and Interruption

### Queued Turn Merging

When users send multiple messages while a session is busy or its bound worker is offline, consecutive `wait` inputs merge into one turn rather than generating fragmented back-to-back replies:

- **Offline server-side merge (`TxMergeQueue`)**: Coalesces never-dispatched `queued` turns on flush. The earliest pre-created `Run` survives as `dispatched` (inheriting all `initiatorIds` and `mergedSourceIds`), while absorbed runs close as `merged` (`mergedIntoRunId` pointing to the surviving run).
- **Warm worker-side merge**: Turns arriving while a `SessionRunner` is executing queue locally and merge when the active turn finishes, emitting `run_merged` for absorbed runs.

### Delivery Modes

| Mode      | Behavior                                                                                           | Current Producers                                                         |
| --------- | -------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------- |
| `wait`    | Queue behind active execution; consecutive `wait` turns merge.                                     | All active sources: IM messages, HTTP turns, mailbox, receipts, schedules |
| `urgent`  | Abort active run immediately (`failed(interrupted)`) and start a new turn ahead of queued `wait`s. | Protocol-reserved (`400` on HTTP `/turns`)                                |
| `if_idle` | Execute if idle; drop immediately as `dropped` if the session is busy.                             | Protocol-reserved (`400` on HTTP `/turns`)                                |

### Space Rebind and `/new` Transitions

Both explicit space rebinding (`POST /api/spaces/:id/binding`) and `/new` are **always permitted**, regardless of whether the target `main` session is idle, running, or pinned to an offline worker:

| Session State      | Space Rebind (`main` sessions only; `thread`s stay untouched)                                                                  | `/new` (`main` windows only; rejected in `thread`s)                                                                                  |
| ------------------ | ------------------------------------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------ |
| **Idle**           | Updates `boundWorkerId`, moves queued turns, sends `session.closed` to old worker, appends migration `system_note`.            | Closes old session (transcript retained), cascade-deletes `resume_session` schedules, opens fresh session, queues confirmation text. |
| **Running**        | Marks active run `failed(interrupted)`, sends `run.abort` + `session.closed`, closes streaming card, then applies Idle path.   | Marks active run `failed(interrupted)`, sends `run.abort` + `session.closed`, closes streaming card, then applies Idle path.         |
| **Worker offline** | Fences dead run as `failed(interrupted)` in storage immediately and migrates session + queued turns without waiting for lease. | Fences non-terminal runs in storage immediately, closes old session, cancels schedules, and opens fresh session.                     |

After a rebind the first turn on the new worker rebuilds its context from the transcript (`resetContext`, see [Worker Protocol](../architecture/worker-protocol.md)); binding the space back later does the same, so a worker never resumes a context that missed the turns run elsewhere.

_Rationale: Rebinding is most urgently needed when a developer laptop goes offline; refusing rebind while a run is active or offline would trap main chat windows behind expired leases, whereas leaving `thread` sessions pinned protects uncommitted task files on the original machine._

## 4. Outbound Streaming Projection

### Generic Streaming Semantics

- **Content-gated card creation**: A run opens an outbound card only once visible assistant text or thinking arrives (or when a user-initiated run fails). The first run of a freshly spawned thread skips this gate's card creation: it claims the thread-spawning processing card exactly once and streams into it; if that run ends with no output, the card is settled with `本次运行没有可显示的内容。` instead of being left as "processing". Tool calls alone never open a placeholder card, and proactive machine turns (schedule wakeups, ticket receipts) that complete silently or fail produce **no card at all**.
- **Card anatomy**:
  1. Collapsible thinking panel (`💭 思考中` while streaming, `思考过程` once settled; retains latest `6,000` chars of reasoning). Shown on the **first card only**.
  2. Tool status pills (`⏳` running, `✓` completed, `⚠️` failed + backticked tool name; latest `10` tools; never arguments or results). Shown on the **first card only**; any pill still `running` when a run fails transitions to `⚠️`.
  3. Markdown answer body (`30,000`-character pagination — overflowing streams finalize the current card with `↓ 内容较长，后续见下一张卡片` and open a continuation card). Page splits prefer a nearby line break and automatically close/reopen fenced code blocks cut across pages.
  4. `停止` danger button (`action: 'abort_run'`, `runId`), shown **only** while streaming and authorized exclusively for `Run.initiatorIds` (Console members may also abort via `/api/sessions/:id/runs/:runId/abort`).
- **Localized settlement & failure notices**:
  - User stop (`abort_run` / Console Stop / worker `aborted`): appends neutral `> ⏹ 已停止` rather than an error banner.
  - Session reset, rebind, or close (`session_changed`): `会话已被重置或换绑，本次执行已中断。` A run fenced as `interrupted` in storage renders `本次执行已中断。`; a `cancelled` ticket renders `任务已取消。`.
  - Worker disconnect / lease loss: `worker_lost` renders `Worker 连接中断，本次执行无法继续。`; `lease_lost` renders `Worker 连接中断，本次执行已终止。已发生的外部操作可能仍需核实。`.
  - Model provider errors (`error`): classified into localized user-safe summaries (authentication/configuration failure, rate limit/quota exceeded, upstream `5xx` unavailable, or generic `模型调用失败，请稍后再试。`) — raw provider error payloads are never echoed into chat cards.

### Feishu Adapter Mechanics

- **Inbound wire normalization**: Feishu `post` bodies (direct or locale-keyed) flatten `text`, `a`, `at`, `img`, `media`, `emotion`, `hr`, `code_block`, and `md` nodes; `parent_id === root_id` on messages carrying `thread_id` is discarded as Feishu's implicit thread-root pointer rather than a user quote; display names resolve via `contact.v3.user.get` (`contact:user.base:readonly` scope).
- **CardKit delivery**: Cards use CardKit `schema: '2.0'` with `streaming_mode: true` during generation, patched serially per run at ~`500 ms` intervals with monotonically persisted `sequence` numbers, and explicitly close `streaming_mode: false` on settlement. Thread session replies attach to `session.anchorMessageId` with `replyInThread: true` (the first run of a spawned thread reuses the thread-spawning card instead of sending a second reply); `main` sessions reply with `replyInThread: false`.
- **Card size limits**: Feishu documents `30 KB` per card JSON, `200` elements, and a `100,000`-character cap on the streaming element-content API. Measured against a real app, full-card create/update succeeded up to ~`300 KB` (rejected with `200860` at `400 KB`), and a card idle for 12 minutes between updates stayed updatable (the documented streaming auto-close, `200850`, did not trigger). Paging at `30,000` characters keeps the worst case (CJK text at 3 bytes per character, plus up to `6,000` thinking characters and `10` tool pills, ~`110 KB`) well under the measured limit but above the documented one; if Feishu enforces the documented figure, the page size must become byte-based.

## 5. Current Implementation Notes

- Cards reconstructed solely from storage after a server crash between journal commit and in-memory rendering read `Run.terminalReason` (`'interrupted'` or `'error'`) rather than the raw error string, so crash-recovered stops and model errors render their generic localized fallback (`本次执行已中断。` / `模型调用失败，请稍后再试。`).
