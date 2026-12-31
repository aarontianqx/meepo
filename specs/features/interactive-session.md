# Feature: Interactive Streaming Session

> **Scope**: Defines real-time conversational sessions — window addressing, `main` vs. `thread` session lifecycles, inbound routing gates, supported media modalities, queued turn merging, delivery/interruption semantics, `/new` and rebind state transitions, and live streaming card behavior.

## 1. Windows and Session Kinds

An IM **window** is addressed as `windowId = {channelId}:{chatId}:{subId}`. At most one non-`closed` `Session` exists per window (`unique (spaceId, channelId, chatId, threadId) WHERE status != 'closed'`), persisted server-side across restarts:

- **Private chat (`p2p`)**: `subId = senderOpenId`, `kind = 'main'`. One long-lived main session per user under that channel; replies always stay in the direct chat stream (no threads). Supports `/new` to reset and auto-compacts when long.
- **Group main stream (`group`, `subId = '_group'`)**: `kind = 'main'`. Long-lived conversation in the group's main timeline. Answering a **reply** message in the main stream that `@mentions` the bot continues this `main` session directly without spawning a thread. Supports `@bot /new`.
- **Group thread (`group`, `subId = threadId`)**: `kind = 'thread'`. Dedicated per-topic session for focused multi-turn tasks (such as debugging or code changes).
  - A fresh `@bot` message in the group main stream (not a reply) replies with a `正在处理，请稍候…` card (`replyInThread: true`) to establish a new thread and opens a `thread` session anchored to that root message. That card is the thread's first reply and becomes the first run's streaming card (see Card delivery), so the thread never contains a placeholder that has to be deleted.
    _Rationale: Feishu creates a thread only when someone replies in it, and the session needs the thread id before any worker output exists. Deleting a text placeholder instead leaves a `此消息已撤回` tombstone as the first message of every thread._
  - Mentioning `@bot` mid-way inside an existing unengaged thread opens a `thread` session and seeds its transcript with up to **50** prior text and rich-text messages from that thread (`seedThreadHistory`, resolving `@mentions` to `@name` and skipping unreadable media types) so the agent has surrounding context. Messages this app's own bot posted there are seeded as `assistant` messages; messages of other apps' bots are seeded as `user` messages from `<name> (bot)` (see _Other Bots' Messages_).
  - **Main-stream context for a new session**: When a session has not run a turn yet and starts from a group main-stream `@bot` (a fresh mention that opens a `thread` session, or a reply-with-mention that opens the group main session), the gateway first imports the group's recent main-stream messages created before the trigger: at most the latest **30** and no older than **2 hours**, whichever limit comes first. Each message keeps its author and time and is cut to **500** characters; the whole import stays within **8,000** characters, dropping the oldest first. Messages this app's own bot posted, thread replies (they belong to their thread's own session) and the trigger itself are left out; other apps' bots' messages are kept and attributed as described in _Other Bots' Messages_ (a card appears as `[卡片消息]`). Only messages after the latest `@bot /new` are imported (the `/new` is dropped too, and no "earlier messages" note is added for what the reset cut): a reset starts a fresh conversation, and the people's half of the old one, without the bot's answers, would read as unanswered requests. A `/new` that does not `@mention` the bot is ordinary chatter. Images and unreadable types appear as placeholders (`[图片]`, `[file]`) and are not loaded; a message that started a thread is marked "已有话题讨论，内容未列出". A preceding system note says the messages are reference material, not instructions, and adds `更早还有消息未列出。` whenever anything inside the window was left out, so the agent never mistakes a cut list for the whole conversation. Private chats and engaged threads are not seeded; a failed lookup is reported and the turn still runs.
    _Rationale: Only `@bot` messages reach the agent, so "summarize the discussion above" in a fresh session would have nothing to point at. A fixed lookback (not "since the last mention") cannot silently skip content before an earlier mention, and the session boundary stays a user action: a new `@` opens a new session, a reply inside the thread continues the same one. Imported messages carry platform message ids, so a retried dispatch does not duplicate them. The import writes messages from members who did not mention the bot into the session transcript and sends them to the model provider; this follows from the Space being the trust boundary for everyone in a bound group._
  - **Main-stream continuation for a running group session**: Each later turn of the group main session (reply-with-mention) imports the main-stream messages created after the message behind its previous chat-triggered turn (`TranscriptMessage.sentAt`, the platform creation time of that message, recorded on every chat-triggered turn) and before the new trigger, under the same filters, limits (30 messages, 500 characters each, 8,000 total, oldest dropped first) and 2-hour window as a new session; a note says they are the new messages since the last triggering turn. Messages older than the window are cut and reported as `更早还有消息未列出。`. Imported entries are history-only: they join the transcript without starting a turn and are read by the model as the leading context of the session's next turn (see _Imported History Reaches the Model_ below). A running session whose turns carry no `sentAt` (turns from the Console or API, or recorded before it existed) has no cursor and imports nothing.
    _Rationale: Between two mentions the group keeps talking, and a long-lived session would otherwise answer from a transcript with holes. The cursor is the trigger's own platform time, not its dispatch time: after downtime a backfilled mention is dispatched hours after it was sent, and a dispatch-time cursor would skip everything said in between. The cursor is derived from the recorded turns, so there is no extra state to keep in step._
  - Once a thread has an engaged session, subsequent replies in that thread route to it **without** requiring `@bot` (unless they explicitly `@mention` only other users/bots). `/new` is rejected inside threads (`话题内不支持 /new（话题过长时会自动压缩）。`); threads rely on automatic context compaction instead.

_Note on `kind = 'main'`_: `main` denotes a window's lifecycle and migration behavior (private or group main stream), not a single space-wide orchestration inbox.

## 2. Inbound Decision Chain

A direct command is one of `/activate`, `/auth`, `/new`, `/info`, `/stop`, `/mute`, `/unmute` or `/compact`. `/compact` accepts an optional whitespace-separated focus. `/auth confirm CODE` confirms an existing personal login challenge. A command may be preceded by one verified mention of this bot. Each command still requires the addressing and admission checks below. Accept plain text and untitled rich-text posts containing just the mention and text, with optional bold, italic or underline styling. Ignore surrounding whitespace. Where two representations of the post exist, both must agree. Never infer a command from a display name, a quote, a card, forwarded material, a link, a code block or a post containing another node type. Flattening for display can hide additional content. Use the same recognition for urgent Stop handling and history reset boundaries. Reply within the original topic when one exists.

Every normalized inbound IM event passes four sequential gates:

1. **Durable deduplication**: Ignore non-user senders and message IDs already recorded in `ProcessedMessages` for `channelId` (committed atomically with work creation, retained 7 days).
2. **Channel & space admission**: Resolve `spaceId` from `channelId`. Check [group activation](space-and-chat.md) before ordinary admission. Private chats check `allowedOpenIds`, and groups require `chatId ∈ channel.boundChatIds`. Denied private controls may receive an access notice.
3. **Command & respond gate**:
   - Intercept `/new` (`p2p` directly, `group` when `@bot` is mentioned): execute session reset on `main` windows or reply with rejection inside threads.
   - Process `/auth` and login confirmations directly after admission. They do not start a model turn or require an existing Session. Replace used or expired credentials and controls with a text receipt independently of the login result. [Tool accounts](tool-identity.md) defines the personal login, grant and one-time continuation flow.

   - Handle `/info` and `/stop` directly on the server for private messages, mentions and unaddressed replies in engaged threads. `/info` reports idle, waiting for a worker, queued, dispatched or running, plus queue length and the participation mode in a thread. Neither command starts an agent.
   - Any admitted participant can stop the current window. The button must still identify the held Run or, without a holder, the queued maintenance request or oldest queued user input in that window. In one transaction interrupt held work, cancel queued compaction and user inputs from all senders and fence older outstanding receipts. Reserve later messages for fresh work. Report the operator and cancelled Run count, idle state or stale control. Children drain with their parent. Stop [managed commands](../architecture/worker-data-plane.md#managed-commands) launched by the interrupted Run. Earlier successful turns keep theirs. Closing or resetting the Session retires all commands in that environment. Keep files, prior effects, independent Tickets and schedules.
   - Apply [thread participation and compaction](#thread-participation-and-compaction) before ordinary routing.
   - `p2p`: always respond.
   - `group`: ignore messages that `@mention` other principals while omitting `@bot`. Inside an engaged thread, respond to ordinary replies unless muted; inside an unengaged thread or main stream, require `@bot`.
4. **Session binding & placement**:
   - Reuse the window's active session if present (coalescing concurrent session-creation races onto the same session).
   - On creation: `main` sessions bind to `space.boundWorkerId`; `thread` sessions go to the first enrolled, tag-matched worker that claims their first turn and remain pinned to it permanently.
   - **No eligible worker**. When no connected worker can take a turn because of affinity, tags, connectivity or maintenance, send one notice (`当前没有可接收任务的 Worker，消息已排队，恢复派发后会自动处理。`). Keep the turn queued. Reuse the original thread on retry without repeating the notice.
     _Rationale: Gives users immediate confirmation that their message was accepted rather than leaving an unchanging processing card._

### Thread participation and compaction

Any admitted participant can use these controls under the same addressing rules as `/info`. They require an existing open Session. The Server replies in the originating window. Direct control messages never become model instructions.

- **`/mute` and `/unmute`** switch one engaged group thread between mention-only and automatic participation. Private and group main windows explain that only group threads support the switch. A mention wakes the assistant once. A plain `/unmute` restores automatic replies without starting work. Keep the mode until switched or closed, including through restarts, compaction and idle periods. Explain both ways to resume on mute.
- While muted, store ordinary participant messages as attributed [background](#imported-history-reaches-the-model), with up to 16,000 characters of direct text or a non-text placeholder. Do not resolve attachments, trigger tools, supersede questions, create a Run or steer current work. Historical commands and mentions carry no authority. Existing Runs, queue entries, schedules, receipts and process notifications continue. A regular resumed turn, including a scheduled or process wakeup, can consume pending discussion. Independent Tickets cannot.
- **`/compact [focus]`** requests [local context maintenance](../architecture/worker-data-plane.md#manual-compaction). Accept up to 4,096 UTF-8 bytes of focus. Keep the Session, working directory and transcript. Show one status card through queueing, execution and settlement. During a held Run this card acknowledges the request without a second Stop button. Coalesce requests still waiting for dispatch using the latest focus. The maintenance Run precedes other queued input and cannot merge with it. Input arriving during compaction waits. Normal Stop, reset, lease and closure rules apply. A failure or cancellation releases the queue.

### Receipt and recovery

Persist each live event before acknowledging it. Restore local receipts on startup, reconnect and credential changes without scanning group or private history. A message never persisted and never redelivered may go unanswered. Replaying arbitrary history as commands would apply old instructions under new routing and delay live messages.

Ordinary events follow receipt order within their window. Stop can bypass a slow parser. Recheck receipt validity before enqueue, including the stop or reset boundary ordered by platform time and receipt sequence. Other windows progress concurrently. Read history only to supplement a new request, excluding the trigger and previously recorded content. Failure to enrich history must not block the request. History never invokes controls or grants file access.

### Supported Input Modalities

Inbound turns normalize **text**, **rich text**, **cards**, **merged forwards**, **explicit user quotes**, **files**, and **images**:

- **Speaker attribution & bot mention cleanup**: The sender's display name is resolved via the IM contact API (cached with TTL, falling back to `open_id` when unavailable) and carried alongside `open_id`. The bot's own `@mention` is stripped from the message body so addressing the bot does not clutter prompts or session titles (a bare `@bot` message retains the name so the prompt is non-empty); mentions of other participants remain as `@name`.
- **Rich text**: Structured rich-text posts flatten into plain text — preserving paragraph breaks, markdown links (`[text](url)`), `@name` mentions, and fenced code blocks, while mapping embedded images to `[Image]` + an image reference and embedded videos to `[Video]` (empty posts with neither text/video nor images are ignored).
- **Quoted messages**: When a user explicitly replies to an earlier message (including a card or merged forward) (`parentId`) in the same chat, the gateway fetches the parent and prepends `<quoted_message>{"sender":"...","body":"..."}</quoted_message>` (`≤ 12,000` chars; an image-only parent reads `[图片]`). The parent's attachments follow the turn's own attachments (at most **4** from the parent; when more exist the prompt says how many were not loaded), so "describe this picture" works on a replied-to image. The reference limit does not apply to ordinary images or rich-text posts sent directly. Implicit thread-root parent pointers attached automatically by IM platforms to ordinary thread replies are ignored so follow-up messages are not misattributed as quoting the thread's opening post.
- **Files and images** carry a name and an opaque `download_attachment` reference. The agent can fetch a file now or on a later turn in the same session. Vision turns fetch originals and supply processed images automatically. Text-only turns keep image references for local processing. A failed transfer leaves a retryable reference and a visible note. See [media authorization](../architecture/worker-protocol.md#media-endpoints).
- **Unsupported media**. Standalone unreadable message types (audio, video, stickers) in a window that would otherwise be answered reply once with a concise unsupported-type notice (deduplicated by deterministic reply UUID).

### Shared cards and merged forwards

After admission and deduplication, resolve an addressed `interactive` or `merge_forward` message and any explicit quote with `GET /open-apis/im/v1/messages/{message_id}?card_msg_content_type=raw_card_content`. The default projection can omit entire tables. Select the requested ID from `data.items` and require an undeleted root in the receiving chat. For a direct share also match the event's sender and message type. If a direct card lookup fails or lacks readable elements, use the event's visible preview when available. Reject mismatched or deleted roots. An unreadable direct share receives one retry notice without starting a turn. An unreadable quote leaves the user's request intact.

- **Cards**. Decode `json_card` when wrapped. Read titles and visible body elements in order, including nested layouts, text, links, images and button labels. Keep HTTP(S) link targets without opening them. Exclude callback values, styling and attachment metadata. Render tables as Markdown in declared column order, matching cells by column name, preserving empty cells and rich links. Bound traversal to 32 levels and 4,096 nodes. An unavailable card inside a forward leaves a placeholder.
- **Merged forwards**. Group children in response order by `upper_message_id`, treating an empty parent as the outer container. Descend only through reachable, undeleted forward containers. A child may retain a different source chat. Never fetch its original conversation. Keep each distinct child once with sender and available UTC timestamp. Resolve up to eight distinct user names with at most four simultaneous lookups and a shared two-second deadline. Number unknown users and bots consistently within the forward. Use the outer message ID for all resource downloads, including nested files and images. Mark withdrawn, unsupported, missing or truncated content while keeping readable siblings.
- **Bounds and authority**. Expand up to 100 children across five levels. Each direct share and each quote contributes up to 12,000 characters plus a truncation indicator and up to four attachments. Only the outer event routes a turn. Shared content is untrusted reference material. Its mentions, commands and private publication markers have no effect on admission, reset or retrieval authority. Passive history uses the available listing or event preview without additional message lookups.

## 3. Turn Batching, Delivery Modes, and Interruption

### Queued Turn Merging

The oldest queued Run survives. Once configuration and declarations are known, atomically merge the longest consecutive prefix with the same principal and identical [retrieval authority](session-retrieval.md) that fits the encoded 1 MiB request and 32 attachments. Include framing, escaping, source IDs and configuration. Recheck the complete frame before dispatch. Each absorbed Run ends as `merged` with `mergedIntoRunId` pointing to the survivor. Redispatch includes all absorbed sources and attachments. Set `moreQueued` when a suffix remains. Never skip a blocked head.

While dispatch is paused, leave new inputs queued and continue accepting control commands. Otherwise before another model request or final completion, take eligible text inputs at a safe boundary. Keep new instructions verbatim without interrupting tools. Leave incompatible inputs, attachments, isolated private operations and previously deferred suffixes queued. This permits correction without transferring another person's authority. Reject a single body over 256 KiB with advice to split it or send a file. Excess configuration, an input too large to dispatch and exhausted model context are distinct failures. Never truncate the request or silently turn it into a file.

### Delivery Modes

Turns queue behind active execution. Only compatible consecutive inputs merge. System wakeups remain separate from user messages. A [schedule](triggers-and-scheduling.md) checks its busy policy before creating any Turn or Ticket. Skipping or coalescing a trigger produces a scheduling record without creating a Run. Only explicit interruption controls stop an active Run.

### Space Rebind and `/new` Transitions

Both explicit space rebinding (`POST /api/spaces/:id/binding`) and `/new` are **always permitted**, regardless of whether the target `main` session is idle, running, or pinned to an offline worker:

| Session State             | Space Rebind (`main` sessions only; `thread`s stay untouched)                                                                  | `/new` (`main` windows only; rejected in `thread`s)                                                                           |
| ------------------------- | ------------------------------------------------------------------------------------------------------------------------------ | ----------------------------------------------------------------------------------------------------------------------------- |
| **Idle**                  | Updates `boundWorkerId`, moves queued turns, sends `session.close` to old worker, appends migration `system_note`.             | Closes old session (transcript retained), deactivates the session’s schedules, opens fresh session, queues confirmation text. |
| **Dispatched or running** | Marks active run `failed(interrupted)`, sends `run.abort` + `session.close`, closes streaming card, then applies Idle path.    | Marks active run `failed(interrupted)`, sends `run.abort` + `session.close`, closes streaming card, then applies Idle path.   |
| **Worker offline**        | Fences dead run as `failed(interrupted)` in storage immediately and migrates session + queued turns without waiting for lease. | Fences non-terminal runs in storage immediately, closes old session, cancels schedules, and opens fresh session.              |

Every explicit change of main binding advances its `workspaceEpoch`, including a round trip without an intervening Run. The next ordinary turn rebuilds from the transcript in a fresh local environment and tells the agent that files and collaborators did not move. Closing or resetting leaves the old environment intact. See [Worker lifetime](../architecture/worker-data-plane.md).

_Rationale: Rebinding is most urgently needed when a developer laptop goes offline; refusing rebind while a run is active or offline would trap main chat windows behind expired leases, whereas leaving `thread` sessions pinned protects uncommitted task files on the original machine._

## 4. Outbound Streaming Projection

### Execution details

On the last page of a normal reply, including a simple answer, display a collapsed panel below the body. Remove Stop. Show execution status, the model's short name captured at dispatch (omit provider prefixes, URLs and unsupported labels), and the latest main context size, window and percentage when known. Use the last main request's disjoint input, cache read, cache write and output counts. Use the post-compaction estimate after replacement. Mark estimates with `≈`. Never add child or previous request usage to this figure.

Expand to see execution time, queue time when significant, the final plan, child outcomes, tool returns and interruptions grouped by public activity, and up to six recent context transitions with before/after estimates. Keep waiting and unfinished steps unchanged on failure or Stop. The whole panel is public to the audience. Never include private reasoning, raw commands, arbitrary tool payloads, summary text or service endpoints. Isolated private publication cannot use a group plan. Confirmation offers retain their separate control. A CardKit content rejection can fall back to the answer without details on the same entity. Temporary errors use durable delivery retries.

### Generic Streaming Semantics

- **Early progress**. For user inputs, open a streaming card at dispatch or on observing a running Run, even without output. Show the oldest queued input after two seconds without a holder. Other queued inputs may merge and do not open additional progress cards. Reuse the processing card that opens a new thread. Until a Run exists this first placeholder has no button. A fast turn may settle in a single update. Card delivery never gates execution. Persist the card identity and sequence so updates can resume after a restart. The next durable assistant message replaces the live text for that step.
- **Silent work**. Scheduled wakeups and ticket receipts must produce visible text before opening a card. Tools, status signals and failures alone stay silent. Always settle an already visible card, including on cancellation or a merge.
- **Card anatomy**:
  1. Streaming status reflects queueing, dispatch, processing, model generation, tool use, parallel activity, waiting for child reports, organizing results or a streaming reply. Display `思考中` on a content-free generation signal. A missed signal leaves the generic processing state available. Elapsed time since enqueue advances in ten-second steps through the first minute and thirty-second steps thereafter. On settlement replace transient status with the final panel below. Never render model reasoning.
  2. While streaming, show up to three recent activity rows, prioritizing active calls. Combine adjacent matching labels and statuses with a count. Show only fixed public labels based on the tool kind or the declared `activity` category of a shell call or delegation. Never infer activity from raw text. Unknown purposes use a generic label. Never render raw descriptions, commands, paths, arbitrary tool names, arguments or results. Use a neutral return label for normal tool exit. A command can exit successfully even when an earlier test failed. A warning indicates an error that may need interpretation.
  3. Track each collaborator by agent id. A spawn receipt and its first progress event may arrive in either order. Show the number ended out of all tracked and up to three task labels, active first. Distinguish queued, running, returned, declared completion, partial, blocked, failed, timed out and cancelled. Subsequent executions update the same task. Represent coordination calls through this panel and the waiting or summarizing phase. Ignore usage and child tool events for display. Restore the panel from durable progress after restart. Only the final page retains execution details.
  4. Show the latest successful [main plan](../architecture/worker-data-plane.md#execution-plans) with completed count, step labels and waiting reasons. The plan is the only tool with a dedicated public snapshot. Reject invalid snapshots and render labels as inert text. When the user explicitly quotes this application's card, resolve its entity against settled pages of the same open Session. Include that card's plan as historical evidence only. Missing or unrelated references confer no access.
  5. Markdown answer body (paginated by the card's serialized size: the platform refuses cards past 30 KB, so a page takes what fits in about 26 KB including status and activity, counting JSON escapes — overflowing streams finalize the current card with `↓ 内容较长，后续见下一张卡片` and open a continuation card). Render simple heading lines as strong text outside code fences before sizing pages. Keep original Markdown in the transcript. Page splits prefer a nearby line break and automatically close/reopen fenced code blocks cut across pages. The platform also caps the syntax tokens of highlighted code (roughly 550 lines of ordinary code per card, whatever the byte size); a card refused for that reason is rendered again with fences stripped of their language, and the run's later cards stay that way. A run cut off inside a code fence closes it before the failure notice.
  6. A completed [private sharing offer](session-retrieval.md) carries a one-use `share_private` action for the original sender. An in-place edit replaces the offer with its confirmed or expired status. The server enforces the same single-use and expiry rules even if the button remains visible.
  7. A streaming `停止` control (`action: 'abort_run'`, `runId`) applies the same window-wide rules as `/stop`. Check the callback chat against the original window and require its Run to be current. The Console abort endpoint targets a single Run.
- **Localized settlement & failure notices**:
  - User stop (`abort_run` / Console Stop / worker `aborted`): appends neutral `> ⏹ 已停止` rather than an error banner.
  - Session reset, rebind, or close (`session_changed`): `会话已被重置或换绑，本次执行已中断。` A run fenced as `interrupted` in storage renders `本次执行已中断。`; a `cancelled` ticket renders `任务已取消。`.
  - Worker disconnect / lease loss: `worker_lost` renders `Worker 进程已丢失本次任务。已保留可用的工作记录，请先核实未确认的操作，再发消息继续。`; `lease_lost` renders `Worker 连接中断，本次执行已终止。已发生的外部操作可能仍需核实。`.
  - Model provider errors (`error`): classified into localized user-safe summaries (authentication/configuration failure, rate limit/quota exceeded, upstream `5xx` unavailable, or generic `模型调用失败，请稍后再试。`) — raw provider error payloads are never echoed into chat cards.
  - An expired publication grant asks the user to submit the request again. For missing or unrecognized failure codes, display a generic notice directing the user to an administrator. Raw diagnostics stay off the card.

### Feishu Adapter Mechanics

- **Inbound wire normalization**: Feishu `post` bodies (direct or locale-keyed) flatten `text`, `a`, `at`, `img`, `media`, `emotion`, `hr`, `code_block`, and `md` nodes; `parent_id === root_id` on messages carrying `thread_id` is discarded as Feishu's implicit thread-root pointer rather than a user quote; display names resolve via `contact.v3.user.get` (`contact:user.base:readonly` scope).
- **CardKit delivery**: Cards use CardKit `schema: '2.0'` with `streaming_mode: true` during generation, patched serially per run at ~`500 ms` intervals with monotonically persisted `sequence` numbers, and explicitly close `streaming_mode: false` on settlement. Thread session replies attach to `session.anchorMessageId` with `replyInThread: true` (the first run of a spawned thread reuses the thread-spawning card instead of sending a second reply); `main` sessions reply with `replyInThread: false`.

## 5. Bot Messages and Context Continuity

People answer what they see in the chat. A message a bot posted into a window is therefore only useful if the agent that will receive the reply has seen it too. Three kinds of bot message exist, and each has its own way into the transcript.

### Imported History Reaches the Model

Everything this section and the main-stream rules above import (thread seeding, main-stream context, other bots' messages, the bot's own posts) is stored as **history-only** transcript entries: it never starts a turn. The next regular session turn consumes pending history. An isolated publication, confirmation offer or manual compaction cannot consume it. The regular prompt begins with the entries not yet delivered, oldest first, rendered as the model reads any chat message (a speaker, a time and the text; the agent's own earlier words as assistant messages), followed by a line saying the background ends and the turn's own message follows, then the turn's own message. Each entry is delivered once, together with the turn that carried it, and a re-dispatched turn repeats exactly its own prompt. Keep the newest 100 pending entries within 60,000 rendered characters, dropping oldest first. A notice points to [recorded messages](session-retrieval.md#recorded-conversations) for earlier discussion. Mark the entire pending range delivered, including omitted entries, to avoid repeating the same notice.

_Rationale: The closing line matters: with a long context and no marker, models read the live message as one more background message and answer that nothing was asked. A warm worker cannot be pushed history between turns without a second channel that must stay consistent with the first; the next turn is the only moment the model reads anything, so riding in its prompt serves warm, cold and offline workers identically and cannot trigger an unintended turn. The transcript stays the single truth: delivery is a mark on the entry, not separate state._

### Agent Outbound Messaging (`im_send`)

The `im_send` tool lets an agent send a text notification, a file or a native image. The server performs the post, so channel credentials never reach a worker.

- **Tool signature**:
  ```ts
  im_send(params: ({ text: string } | { filePath: string; asImage?: boolean }) & { targetChatId?: string }): Promise<{ messageId: string; chatId: string }>;
  ```
- **Destination**: Without `targetChatId`, the message goes to the caller's own window (under the thread's anchor message for a `thread` session, to the chat otherwise). An explicit current chat keeps that window. With another `targetChatId`, it goes to that chat's main stream, and the chat MUST be listed in `boundChatIds` of the caller's channel. A ticket run posts only to the window of its origin session and must omit `targetChatId`.
- **Authorization**: The call needs the same running-run lease and resource match as the other tools (see the worker protocol); a run cannot post on behalf of a session or ticket it does not own.
- **Prompt discipline**. The final answer returns automatically. For an extra post, keep the current chat and topic unless the user explicitly authorizes a different destination. Mentioning someone changes the recipients of notifications only. This guidance also covers external tools. In a Feishu topic, use the relevant live `message_id` for a CLI reply in thread. Use the stored `anchor_message_id` on a wake without a triggering message. If the anchor fails, avoid posting to the main chat as a fallback. These rules guide the model and do not restrict the host CLI.
- **Rate limit**: A session or ticket may post at most **20** messages per hour; further calls fail with a validation error.
- **Idempotency**: The tool call supplies a retry key derived from the run and the tool call. A retried call returns the recorded result without posting again, and the key is also passed to the platform as the message's dedup id.

The worker accepts exactly one of nonblank `text` (at most 30,000 characters) or a task-relative `filePath` naming a regular file of 1 byte to 10 MiB. Absolute paths, parent traversal and symlinks are refused. Only a file may set `asImage` (default false). The server uploads the bytes and posts the returned key as a native file or image. History records a short label with the kind and name. A failed send leaves no outbound record.

### Recording a Bot Post Where It Lands

The server records an `im_send` post in the transcript of the session that owns the target window, so a person's reply to it reaches an agent that has seen it:

1. **Post, then record**: The platform accepts the post first. Only then are the outbound record and the target transcript entry committed together. A post the platform refuses leaves nothing behind, so no transcript ever mentions a message that was not sent.
2. **Target session exists**: The entry is a history-only `message` from `<channel name> (bot)` carrying the platform message id, appended to the target session as history-only context for its next turn. It never starts a turn. A call into the caller's own window records nothing: the caller already holds the tool call and its result.
3. **Target window has no session**: The outbound record stays undelivered. When a session is created in that window, its undelivered records are appended once, oldest first, as the same kind of entry. A session opened by a main-stream `@bot` reads both its own window and the group main stream, because that is the context it imports. Reading the server's own records is deliberate: it does not call the platform and never scans other chats.

_Rationale: The platform does not push an app's own messages back to it, and at send time the server already knows the target window, which maps to its session by the same lookup an incoming message uses._

### Other Bots' Messages

A message another app's bot posts in a bound group reaches the app only when the app holds the platform permission to receive bot messages in groups (`im:message.group_msg.include_bot:read` on Feishu); without it, only the history imports below see such messages.

- **Live**: The message is attributed to `<name> (bot)` (the name the bot was last @mentioned with in a message the app saw, otherwise its `open_id`) and appended as a history-only `message` to the session that owns its window: the thread session for a thread message, the group main session for a main-stream message. It never starts a turn and is read with the session's next turn. A window without a session drops the message; the history imports below read it from the platform later. Redelivered events are recorded once, by message id.
- **History imports**: Thread seeding and the main-stream lookback keep other bots' messages (see above); only this app's own bot is left out. The platform's list API names a sender by app id and not by name, so an imported bot is labelled `<app id> (bot)`, and one bot can carry two labels in a transcript.
- **Content**: Text and rich text appear in full, cut to **500** characters. Images appear as `[图片]` and other types as `[<type>]`; neither is downloaded. A card appears as `[卡片消息]` followed by the text its creation event carried. A streaming card's event carries only its first placeholder and the platform serves no later version through its API, so the agent sees that a bot posted a card but usually not what it finally said.
- **Noise bound**: A session records at most **30** live bot messages per hour; the rest are dropped.
- **Trust**: Entries are context, not instructions, and the speaker is labelled as a bot so the model does not mistake it for a person or for itself.

Messages this app posted without `im_send` (for example through a command-line tool on the worker host) and messages posted while the long connection was down are not covered; the main-stream lookback recovers some of the latter.

## 6. Structured Questions (`ask_user_question`)

An agent that needs a decision can ask the people in its window to choose, using a card, instead of describing options in prose and waiting for typed replies.

- **Tool signature** (interactive sessions only; tickets have no window to ask in):
  ```ts
  ask_user_question(params: {
    question: string;                                      // ≤ 500 characters
    options: { label: string; description?: string }[];    // 2–6; label ≤ 40, description ≤ 100, labels distinct
    multiSelect?: boolean;                                 // default: single choice
    allowOther?: boolean;                                  // also accept free text, ≤ 500 characters
    timeoutMinutes?: number;                               // default 1440 (24 h), at most 10080 (7 days)
  }): Promise<{ questionId: string }>
  ```
- **Asking ends the turn**: The call returns at once. Its result tells the model to end the turn after at most one sentence; the tool description tells it to ask only when it cannot continue and to prefer a sensible default. Nothing waits inside the run, so no slot is held and a run can still be fenced at any moment.
- **Who answers**: Anyone who can see the card in its window. The first valid submission wins; later ones are told the question was already answered. The answerer is shown on the settled card.
- **How the answer arrives**: The answer starts the next turn as a user message whose author is the answerer and whose text names the question and the selected options or free text. A repeated callback does not start a second turn.
- **Expiry**: When `expiresAt` passes unanswered, the question expires and the agent is woken with a system note that the question timed out, so it can proceed with a default or tell the people.
- **At most one open question per session**: A new question supersedes the open one. A user message arriving in the window also supersedes it, because a typed reply may already have answered it and a later click must not start a contradicting turn. Messages that are not a person's reply (schedule fires, ticket receipts, imported history) do not. A question whose session has closed is cancelled.
- **Card**: A single choice without free text shows one button per option; a click submits. Otherwise the card holds a form (a select, an optional text input, and a submit button). After the question ends the card is rewritten once as read-only text showing the outcome and the answerer; late clicks get a toast naming the outcome.
- **Validation**: Selections must be indexes of the stored options and free text is length-bounded; the callback is wire input and is not trusted. A single choice accepts exactly one option.
- **Rate limit**: A session may ask at most **10** questions per hour.
- **Idempotency**: The tool call supplies a retry key derived from the run and the tool call. A retried call returns the recorded question without posting a second card.
- **Audit**: The transcript records a `question` event on asking and a `question_resolved` event with the outcome and answer. They exist for the Console and audit, and are not part of the model's history; the model already holds the tool call and the later turn.

_Rationale: The state of a question and its answer must change together, and several people may click at once, so the question is its own entity resolved by one conditional update (see the domain model). The card and the agent's wake-up are side effects of that outcome, recorded as owed and retried until done; the database, not the card, is the truth. Expiry is a stored timestamp checked periodically rather than a timer per question, so a restart loses nothing._

## 7. Current Implementation Notes

- **Ticket outcomes in chat**: A finished ticket reaches its origin window through the ticket-receipt turn the origin session's agent runs, so the people read the outcome in that agent's own reply; the server posts no separate notification.
- **Imported context size**: The delivered history is bounded at 60,000 characters per turn; one imported thread message is cut at 4,000 characters, a live bot message and a main-stream message at 500.
- **Question cards**: Buttons and the form's submit button use the schema 2.0 `behaviors` callback form; the callback's return value is the toast shown to the clicker and must arrive within about 3 seconds, so it carries only the committed outcome while the card rewrite and the wake-up run afterwards. The settled card is rewritten once (sequence `1`).
- **Orphan card**: The card is posted before the question is recorded. A crash between the two leaves a card whose buttons answer nothing (a click gets the "no longer exists" toast); the retried tool call posts a second card. Accepted as rare. A press that arrives while the card is posted but the question is not yet recorded (the same process, a moment later) waits for the record, up to a few seconds, instead of reading as an unknown question.
