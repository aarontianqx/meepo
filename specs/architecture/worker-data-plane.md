# Worker Data Plane Architecture

> **Scope**: Specifies the self-hosted `meepo-worker` execution daemon — registration and lease discipline, isolated working directories and media caches, built-in local and server-backed tools, MCP server hot-reloading, model resolution, and context compaction budgets. Wire framing lives in [Worker Protocol](worker-protocol.md); prompt text layout lives in [Prompt and Context Assembly](../features/prompt-and-context.md).

## 1. Registration, Identity, and Execution Leases

- **Stable local identity**: At first boot, the worker generates a UUID `workerId` and writes it with mode `0600` to `<dataDir>/worker-id` (honoring `MEEPO_WORKER_ID` on initial creation and rejecting subsequent mismatches). Preserving this file across restarts allows the server to restore session affinity and queued dispatches.
- **Outbound enrollment**: Connects outbound to `serverUrl` (`/ws/worker`) using its `enrollmentToken`, which binds 1:1 to `workerId` on first registration and defines the exact `spaceIds` the worker may serve.
- **Heartbeats and lease discipline**: Emits heartbeats at the server-advertised interval (default `15s`) carrying `activeSlots` and all owned `activeRunIds`. Each heartbeat extends the server lease of listed valid runs by `3 × heartbeatIntervalSeconds` (`45s` default, measured by the server clock).
  - Before every model request and after every non-delta agent step, the runner awaits `beforeExecution(runId)`, verifying that the WebSocket is registered/reconciled, buffered events for `runId` are flushed and ACKed, and `runId` has not been invalidated.
  - On disconnect, no new model or tool step begins; an already-running local subprocess may finish while events buffer in memory, but if the connection remains down past the local lease window (`45s`), the worker aborts all owned runs (`lease_lost`). On reconnect, `run.reconcile` aborts any run invalidated server-side before replaying buffered events and signaling `worker.ready`.

## 2. Working Directories and Media Cache

- **Per-task directory isolation**: Concurrent tasks never share a working directory:
  - Interactive sessions execute in `<sessionsDir>/<sessionId>`, preserved across turns and ordinary worker restarts so session-local state stays intact. Their conversation journals live apart, under `<dataDir>/journals`, and are neither swept nor deleted with the directory.
  - Ticket attempts execute in `<ticketsDir>/<ticketId>/attempt-<N>` (`N = 1..3`), giving every retry a clean workspace while retaining prior attempt directories for local inspection.
- **Repository neutrality**: Meepo never clones repositories or manages git credentials on behalf of tasks. Repository URLs on a space are optional prompt hints; cloning, branching, or creating a `git worktree` (required by the opt-in `coding` preset) is performed by the agent using the worker host's ambient SSH/git environment.
- **Directory lifetime**: Task directories are never reclaimed automatically, however long a session or ticket stays inactive: a session resumed weeks later finds its workspace and its journal as it left them, and disk space is only freed by an explicit user action (manual cleanup is a possible future operation, never a default policy). When `session.closed` arrives (from session close, `/new`, or `main`-session rebind), the worker aborts active runs on that session, waits for tool execution to settle, releases MCP leases, and deletes `<sessionsDir>/<sessionId>`. Graceful worker shutdown (`SIGTERM`/`SIGINT`) aborts active runs, flushes buffered terminal events, and **preserves** task directories on disk.

### Media retention

Images referenced in session turns (`ImageReference { messageId, fileKey }`) are fetched through the server's authorized `media.read` RPC (capped at `10 MiB` binary / `14 MiB` base64), saved with mode `0600` under the shared `<sessionsDir>/.media/<sha256(namespace:messageId:fileKey)>` cache, and kept independently of the session directory, which is deleted on `session.closed`. Only a downscaled JPEG copy (`≤ 2048×2048`, rotated per EXIF, quality `85`, `≤ 40` megapixels input) is passed as base64 `ImageContent` to the model, accompanied by `[Image original: <local-path>]` so local tools can inspect the untouched file if needed. Because `.media` is local to each worker, retiring a host requires preserving `<sessionsDir>/.media` if historical source images are no longer downloadable from the IM provider.

## 3. Agent Loop, Tools, and Output Budgets

### Concurrency Semaphore

A single worker-wide `SlotSemaphore(maxSlots)` (`1–128`, default `1`) gates both `SessionRunner` turns and `TicketRunner` attempts. Queued slot waiters are cancellable via `AbortSignal` (so cancelling a queued turn or ticket frees it immediately without waiting for a slot), and slot releases wake waiting interactive `session` turns strictly ahead of `ticket` attempts.

### Warm vs. Cold Runners

- **Sessions** keep their in-memory runner warm across turns until idle past `sessionTtlMs` (default `1 hour`; a session with a dispatch still being prepared is never evicted), closed, or restarted. Warm sessions retain their initial model configuration (endpoint, API key and capabilities, including image input) and MCP tool generation for stability; a cold start re-renders the system prompt and rebuilds the context as described under _Conversation journal_.
- **Tickets** instantiate a single-turn runner per dispatch and tear it down immediately upon completion.

### Conversation Journal

The server's canonical transcript deliberately omits what the model produced but users never see (thinking blocks and their signatures) and how messages were exactly rendered (for example the per-turn `<current-time>` prefix). Rebuilding a context from the transcript therefore differs from the one the model last saw, which loses reasoning continuity and changes the cached prompt prefix. To make a cold start equivalent to a warm session, the worker keeps its own record of the exact context.

- **What is recorded**: every message pi appends to a session's context — user, assistant (including thinking blocks and signatures) and tool-result messages — verbatim, plus the messages rebuilt from the transcript when a context is first built or extended, and every compaction (the new head plus how many trailing old messages it kept). Images stay inline, as in pi's own session files. It is an append-only JSON-lines file per session under `<dataDir>/journals/<sessionId>.jsonl`, written synchronously before the corresponding events are sent to the server, so any event the server holds has a journal entry on this worker. A failed write is logged and never stops a run.
- **Cold start with a journal**: replaying the file yields the previous context byte for byte, with no filtering by model: the same-model check that decides whether thinking is sent happens in the model client at request time, so a session that changed models between turns replays as it ran. The worker then fetches only transcript events newer than the journal's last covered `seq` that belong to runs it did not execute (inputs it never saw: imported group messages, notes, runs that executed elsewhere), rebuilds them like a transcript cold start, and appends them to the journal. A tool call left without a result by a crash is answered with the transcript's recorded result when one exists, otherwise with the unknown-outcome message.
- **Cold start without a journal** (first dispatch to this worker, or after a reset): the context is rebuilt from the transcript as specified in [Prompt and Context](../features/prompt-and-context.md) and written to a new journal as the base.
- **Reset**: a dispatch carrying `resetContext` means the session last ran on another worker, so this worker's context is stale. The worker drops the warm runner and deletes the journal, then rebuilds from the transcript. Workspace files and the media cache are untouched. The decision is the server's alone; the worker never compares histories.
- **Retention**: journals are not cleaned up automatically, like the workspace they describe: the model's context and the files it refers to share one lifetime, so a cold start never pairs a context that mentions files with a workspace that lost them silently.

### Built-In Local Tools

Every session and ticket provides four local workspace tools rooted at the task's working directory:

1. **`read`**: Reads local text/image files from the worker filesystem.
2. **`write`**: Creates or overwrites local files (creating parent directories as needed).
3. **`edit`**: Applies exact string-replacement edits with diff feedback.
4. **`bash`**: Executes shell commands in a child process with streaming output and abort propagation (`SIGTERM`/process tree cancellation on `run.abort`). Subprocesses inherit the worker's environment **except** `MEEPO_*` variables (enrollment token, server URL, data paths); on ticket runs, subprocesses receive `MEEPO_IDEMPOTENCY_KEY=<ticketId>-<attempt>`. When the session (or ticket) has a frozen timezone from `prompt.prepare`, subprocesses also get `TZ=<timezone>`; without one they keep the worker host's zone.
   _Rationale: Any participant in a bound chat can ask the agent to inspect environment variables; stripping `MEEPO_*` keeps worker enrollment credentials unreachable from tool subprocesses. `TZ` makes `date`, logs and commit timestamps agree with the clock the agent is shown instead of the host's, without touching the worker process or other sessions._

### Tool Output Bounding

Every local, server-backed, and MCP tool is wrapped by an output budget guard before results enter model context or wire events:

- Payloads up to `64 KiB` UTF-8 pass through intact.
- Results or thrown errors exceeding `64 KiB` write their full serialized JSON to `<taskDir>/.tool-output/<uuid>.json` (`0600`) and return an `8,000`-byte head/tail preview plus the local artifact path to the model and execution journal. `.tool-output/` follows its parent task directory's lifecycle and is not downloadable from the server.

### Project Instructions (lazy `AGENTS.md` discovery)

A worker has no launch directory, so a project's `AGENTS.md` cannot be loaded at startup; the project only appears once the agent works in it. Sessions and tickets share one tool wrapper (outside the output-budget guard) that discovers instructions on first touch and appends them to that tool result as an extra text block. The system prompt and its prefix cache never change.

- **What counts as a touch**: the `path` of `read`, `write`, `edit`, `grep`, `find`, `ls` (relative paths resolve against the task directory), and for `bash` the absolute, `./`, `../` and `~/` paths in the command plus `cd` targets. The path must exist; shell commands consider at most 20 distinct paths.
- **Boundary**: the nearest ancestor containing `.git` (a file or directory) is the project root. Without one, only paths inside the task directory count and the task directory is the root. Nothing outside the root, and no `AGENTS.md` above it, is read. Only the exact file name `AGENTS.md` is recognized.
- **What is appended**: `AGENTS.md` of every directory from the root down to the touched directory, root first, each as `[Project instructions: <file> (project <root>, sha256:<12 hex>) — applies to files under <dir>]` followed by the content. A file is cut at `16 KiB` with `[truncated; read <file> for the rest]`.
- **Deduplication**: a file is not sent again while its content digest matches what the conversation already contains; an edited file is sent again with its new digest. If appending would push the whole tool result past the `64 KiB` journal bound, the instructions are left for the next touch instead of being truncated.
- **Restore**: on a cold start the worker rebuilds what the conversation contains by scanning the restored messages (the journal replay or the rebuilt transcript) for the marker line, so no separate record is kept. Projects touched before the latest compaction cache and not touched since are sent again on their next touch.
- **Carry-over at compaction**: compaction replaces the history, which would drop instructions appended to old tool results while the dedupe record still believed they were sent. Whenever history is compacted (the warm compaction before a turn, including its truncation fallback, and the transcript cold-start compaction while loading), the worker merges a `[Project instructions carried over]` section into the summary message, inside the same `<system_note>` when there is one, and lists the projects worked in, most recent first. Files are re-read from disk, never replayed from the old text; missing files are skipped silently. Order: every project's root `AGENTS.md` first (most recent project first), then nested files by recency; each file is cut at the per-file limit and the section stops at the total limit. A file whose current content the retained tail still carries is skipped. After a compaction the dedupe record equals what the new history contains, so whatever did not fit is sent again on its next touch. If the follow-up fails, the compacted history is used unchanged.
- **Limits**: `16 KiB` per file and `32 KiB` carried per compaction by default; worker settings `projectInstructionFileBytes` / `projectInstructionTotalBytes` (`worker.toml`) or `MEEPO_PROJECT_INSTRUCTION_FILE_BYTES` / `MEEPO_PROJECT_INSTRUCTION_TOTAL_BYTES`. The per-file limit must be at least `1024` and not exceed the total.
- **Active project**: sessions prepend `<active-project root="<path>"/>` to the turn input (after `<current-time>`) when the most recently touched project differs from the one last announced, so the model knows where it is after a compaction. It is not repeated while unchanged, except that a compaction clears the announcement so the next turn states it again.
- **Failure**: discovery never fails a tool call; errors are logged and the result is returned unchanged.

_Rationale: appending to the conversation tail keeps the cached prefix intact and lets the agent that starts in project A and moves to project B pick up each project's conventions where it first uses them. The `.git` boundary stands in for the launch directory that a general agent lacks._

### Server-Backed Tools

- **Memory tools** (`MemoryList`, `MemorySearch`, `MemoryRead`, `MemoryWrite`, `MemoryDelete`): Available identically in both sessions and tickets; proxy over `memory.call` RPC with the active `runId` so the server enforces lease validity and space ownership.
- **Orchestration tools** (`CronCreate`, `CronList`, `CronDelete`, `TicketCreate`): Provided **only to interactive sessions** — tickets have no conversational session to wake up and cannot recursively spawn tickets or schedules.

### MCP Tool Lifecycle and Hot Reload

Worker owners configure external MCP servers in `worker.toml` / `.json` under `[mcp.<server>]` using either `command` + `args` + `env` (stdio) or `url` + `headers` (Streamable HTTP):

- Server names must match `[a-zA-Z0-9_-]+`; discovered tools are exposed as `mcp__<server>__<normalizedToolName>` (colliding normalized names fail reload). Stdio servers inherit the worker host environment with `MEEPO_*` variables stripped, overlaid with any explicit `[mcp.<server>.env]` entries. Connection timeout defaults to `30s`; call timeout defaults to `timeoutSeconds ?? 60s` and propagates run `AbortSignal`. On ticket runs, `callTool` attaches `_meta: { meepoIdempotencyKey: "<ticketId>-<attempt>" }`.
- **Reference-counted generations**: Watching `worker.toml` (2-second poll) reloads `mcp` and `modelDefaults` atomically. If any MCP server fails validation or connection, the new generation closes and the previous generation remains active. Newly started tickets and cold-started sessions acquire a lease on the latest generation; warm sessions hold their existing generation lease until evicted or closed, after which zero-reference old generations close their connections cleanly.

## 4. Model Resolution and Context Compaction

### Model selection and reasoning effort

Spaces reference a `modelId` from the server's `ModelRegistry`, injected per dispatch alongside its endpoint, API key and capabilities (`contextWindow`, `maxTokens`, `reasoningEfforts`, `defaultEffort`, `imageInput`). Model calls use the OpenAI Chat Completions streaming wire protocol (`supportsDeveloperRole: false`), with `reasoningEffort` passed explicitly on every turn of a reasoning model (none is sent for a model whose `reasoningEfforts` is empty); compaction summary calls request reasoning only when a supported level was chosen. Effective effort resolves by precedence:

```text
Space model.thinkingLevel  ──►  Worker modelDefaults.thinkingLevel / MEEPO_THINKING_LEVEL  ──►  Entry defaultEffort
```

A requested level the model does not list in `reasoningEfforts` is ignored and the entry's `defaultEffort` applies.

The worker holds no capability table: window, output limit and reasoning support are exactly what the dispatched entry declares (the server fills them in when the entry is created). Image input is likewise exactly the entry's `imageInput`: when it is `false`, attached images are replaced by a short note instead of being sent.

### Two-Tier History Compaction

Raw canonical events on the server are never deleted or overwritten; workers bound context size through two complementary paths that never split `tool_call` / `tool_result` pairs:

1. **Transcript prefix compaction on a cold start without a journal (`loadDurableHistory`)**:
   - Reads `session.snapshot` in `50`-event pages starting from the latest non-degraded server `CompactionCache` (if any).
   - Tracks serialized byte size incrementally (omitting base64 image payloads from summary text). Once buffered relevant events exceed **`256 KiB`**, it selects a prefix leaving at least **40** recent events, shifting the cut earlier as needed so no `tool_call` is separated from its `tool_result` (and waiting for the next page if an open call might close later).
   - Summarizes in chunks (`≤ min(32,000 bytes, contextWindow / 4)` per call, bounded to `16,000` bytes output) and records `{ coversThroughSeq, summary, degraded }` via `session.compaction`.
   - **Degradation propagation**: If summarization fails, it falls back to a bounded `8,000`-byte excerpt prefixed with a Chinese truncation warning and marks `degraded = true`; every subsequent summary chained onto a degraded excerpt inherits `degraded = true` until a later cold start re-summarizes from raw events.
   - **Hard safety ceiling**: If accumulated uncompacted events exceed **`4 MiB`** or **`4,096` events** (for example, an unresolved tool group preventing a safe split), cold recovery aborts explicitly without inventing tool outcomes or dropping history, instructing the user to inspect the Console and start a new session.
2. **Pre-turn compaction (`SessionCompactor`)**:
   - Before each turn on a warm runner, estimates context tokens (the last reported usage, which includes the system prompt and tool definitions, plus the messages after it) and triggers compaction above **80%** of `contextWindow`, retaining approximately the most recent **20%** of tokens with intact tool pairs.
   - The older prefix is summarized in **one** request over the messages themselves, serialized compactly by pi (tool results cut to `2,000` characters, no thinking signatures). The request sets no output cap, so a reasoning model cannot exhaust a fixed budget in its thinking; the provider sizes the output from the model's limit. A summary that stops at the token cap, or has no text, counts as a failure and is never kept. The prefix is below the context window by construction, which is why it needs no chunking.
   - Summaries are recorded in the conversation journal rather than inventing canonical `seq` boundaries, so a later cold start resumes the compacted context instead of summarizing again. If summarization fails on a warm runner, it emits a durable `context_note` (`system_note` in Console) and falls back to recent messages within the token budget (or a bounded `16,000`-byte excerpt if a single message/tool group exceeds the budget).
