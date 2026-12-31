# Server Control Plane Architecture

> **Scope**: Specifies the internal subsystems, security and secret-management invariants, cross-entity atomic transaction boundaries, and background reconciliation loops of `meepo-server`. External HTTP/WebSocket route schemas live in [Control Plane API](control-plane-api.md); wire frames with workers live in [Worker Protocol](worker-protocol.md).

## 1. Core Subsystems

Interrupt and Unix `SIGTERM` request the same orderly shutdown. Stop the Server tasks and await their exit. Worker terminal reports that did not reach storage remain subject to reconciliation and lease expiry after startup.

### 1.1 Channel Gateway (Inbound IM Ingestion)

- **Dynamic per-channel connections**: Manages one outbound long-lived event stream per registered `Channel` in `ChannelRegistry`. Adding, rotating, or deleting a channel dynamically starts, reconnects, or closes only that channel's connection; all runtime caches (deduplication, window-to-session lookup, thread prewarm state) are partitioned by `channelId` so colliding provider message IDs across bots never interfere.
- **Crash-safe inbox and durable deduplication**: Incoming IM events are written to a persistent `InboundInbox` before external I/O and replayed on restart if interrupted. Finalized `message_id`s commit to `ProcessedMessages` in the **same atomic transaction** as the work they create (`TxEnqueueTurn` or `TxReset`), surviving restarts across a 7-day retention window to absorb reconnect redeliveries.
- **Recovery and ordering**. Start live subscription and durable inbox processing independently. Successful persistence permits acknowledgement (200). A write failure is logged and receives a failure acknowledgement (500). Do not depend on redelivery. Drain independent window heads concurrently with a separate urgent lane for stop. Attempts back off from 2 seconds to 5 minutes. The first receipt sets an immutable deadline (default 24 hours). Reject stale or invalid events, notify eligible senders of expiry when possible and erase terminal payloads. Delayed work must pass current binding and window fence checks. Never scan all chats during startup.
- **Routing authority**: Resolves `(channelId, chatId)` to the channel's bound `Space`, evaluates respond gates, and maps the conversation window to a `Session` (see [Interactive Session](../features/interactive-session.md)). `ChannelRegistry` is the sole routing authority; space-level `boundChatIds` is a read projection.
- **Retrieval**: [Read-only tools](../features/session-retrieval.md) use a separate audience-filtered projection. Authority is captured with enqueue, propagated with each derived task and revalidated before releasing results. Confirmation consumption and publication enqueue are atomic.
- **Card action authorization**. Require a held Run in the current window of the same Channel and a participant allowed to use that window. A stale Stop cannot affect a subsequent Run. Private sharing has separate sender-bound authorization.

### 1.2 Space & Memory Manager

- Owns `Space` configuration, membership roles, worker binding (`boundWorkerId`), and space-scoped `MemoryEntry` storage.
- Enforces optimistic concurrency (`expected_revision`) and tombstone-backed monotonic revisions across both Console HTTP writes and worker memory tool calls (`tool.call`) (see [Space Memory](../features/memory.md)).

### 1.3 Session & Execution Journal Store

- **Single source of truth**: Persists each session's ordered `SessionEvent` log (`seq = 1..N`) alongside materialized `Session`, `Run`, and `Ticket` state projections.
- **Incremental durability**: Worker events commit in atomic per-event transactions (`events.append`) during execution rather than buffering until turn completion. Streaming deltas (`run.delta`) are lossy notifications for live rendering, never acknowledged and never stored.
- **Sequence deduplication**: Deduplicates worker events on `(runId, seq)`, returning the cumulative `ackedThrough` ONLY after durable write, and reports it per run during `run.reconcile` so unacknowledged events replay without duplication.
- **Strict downstream channel separation**:
  - `run.dispatch` (kind `turn`) carries executable inputs requiring an agent turn (user messages, console mailbox injections, ticket receipts, schedule wakeups). Finalize each chat message against the dispatch clock and its own assigned history before checking the encoded size. Redispatch uses the same assigned events in order.
  - Passive, history-only canonical events (`system_note`, such as post-rebind migration notices, and imported chat history: thread seeding, group main-stream messages, other bots' messages and the bot's own posts) are written to the transcript without triggering model execution and have no channel of their own: the server prepends the entries a session has not yet delivered to the prompt of its next turn dispatch, and marks them delivered with that run. A re-dispatched run repeats its own prompt.
    _Rationale: Mixing executable prompts and passive history notes on one channel either triggers unintended model turns or drops required responses when a session is warm; a separate append channel would also have to be kept consistent with the transcript for warm, cold and offline workers alike. Riding in the next prompt serves all three the same way._
  - Each ordinary turn carries the main binding generation (`workspaceEpoch`). It changes on explicit transfer, even if no execution started elsewhere. Local data survives a transfer. See [Worker recovery](worker-data-plane.md).
- **Execution-start boundary**: Persisted `run_started` marks the irreversible start of execution. Before `run_started`, a `dispatched` turn can requeue under the same `runId` after loss of its lease or worker. Explicit reset, close and rebind follow their own interruption rules. After `run_started`, an abrupt worker loss marks a turn `failed(worker_lost)` or `failed(lease_lost)` rather than replaying potentially side-effectful tool calls.
- **Prefix compaction cache**: Stores rebuildable `CompactionCache` summaries keyed by `(sessionId, coversThroughSeq)`. A degraded summary (produced after summarization failure or derived from a degraded excerpt) never overwrites a valid summary at the same boundary and is excluded from future cold-start snapshots, ensuring the next cold start re-reads raw events after the last clean prefix while recording an explicit `system_note` about truncated context.
- **Provider usage accounting**: Persists provider-reported `{ inputTokens, outputTokens, costUsd? }` on each `Run` and aggregates space totals alongside explicit report-coverage counts (`reportedRunCount` / `runCount`), never fabricating zero values when usage or cost is unreported.

### 1.4 Dispatcher

Persist independent owner, administrator and per-Space pauses. Exclude a worker from claims for each affected Space and check again before finalizing a session dispatch. A Ticket claimed before the pause drains as held work because the attempt has already been counted. Preserve queued inputs, including new messages during a running turn. Previously consumed input batches remain replayable. Existing Runs and their children retain ordinary leases and deadlines. Pausing has no forced timeout. Resume dispatch only when all applicable pauses are lifted.

A global pause clears prior idle confirmation. A subsequent heartbeat must report zero active slots, zero active managed commands and no held IDs while the server also holds no work for that worker. Registration clears confirmation. An offline worker cannot confirm readiness for replacement. A local Space pause alone provides no machine-wide guarantee.

- **Work is pulled, in one transaction per worker**: A queued session turn is a `Run` in `queued` and a waiting ticket is `pending`; neither carries credentials at rest. A dispatch loop (woken by new work, and at least every second) visits every connected worker that has sent `worker.ready` and claims for it, in one transaction, as many runs as it has free slots (`maxSlots` minus the runs it holds in `dispatched` or `running`). Each claim fixes the run's lease and `dispatchEpoch`, and resolves the space's model and its key at that moment, so a key rotated while a turn waited is the one used. The claimed runs are then sent as `run.dispatch` requests; a send that gets no answer leaves the run `dispatched` until its lease expires and it returns to the queue.
- **Placement rules**:
  - **Main sessions** (`private`, `group-main`, console sessions) go strictly to `space.boundWorkerId` (while the space has none, to any enrolled worker).
  - **Thread sessions** go to the first enrolled worker that satisfies `space.requiredTags` and claims their first turn; the worker that starts that run becomes the session's worker for life.
  - **Tickets** go to the first enrolled worker that satisfies `space.requiredTags ∪ ticket.requiredTags` and has a free slot, oldest `pendingSince` first. A ticket whose space has no usable model stays `pending` and keeps its 24-hour window.
  - **Priority**: queued session turns are claimed before tickets, so tickets only take the slots left over. A session has at most one held run; the next queued turn of a session waits until it ends. A queued manual compaction takes precedence within that Session. It forms a barrier for both batching and live input. If an unstarted dispatch is lost while a newer compaction waits, cancel the older request.
- **Queueing and coalescing**: The server combines [queued session turns](../features/interactive-session.md) after the claim once the complete frame is known, including when a worker reconnects.
- **Per-item fault isolation**: A claim that cannot resolve a model fails that run with `no_model_configured`, and one whose key cannot be decrypted with `credentials_unreadable`; neither stalls the other runs or spaces. Periodic sweeps isolate errors per session/ticket/schedule in the same way.

### Process outcomes

For [managed commands](worker-data-plane.md#managed-commands), validate the snapshot and group previously unseen completions by Session. Commit each conditional system Turn, its transcript event and receipts keyed by Worker and process ID atomically with the new snapshot. Only identifiers, status and exit codes enter the wake prompt. Previous delivery or a command launched from a process wake cannot trigger a second wake. The system Turn uses normal routing and queue ordering and carries no new user authorization. Hold its card until settlement and omit delivery for a silent completion.

### 1.5 Outbound Card Streamer & Replies

- **Delivery**. Track queued and executing work without an age cutoff. For undelivered final results, retry for 72 hours from completion with exponential delays from 2 seconds to 5 minutes. Store attempts, next attempt and failure category with each card. A permanent target failure or expiry terminates delivery independently of execution. Serialize updates per card and allow up to 16 concurrent flushes. The Channel limits platform calls to eight concurrent requests with starts spaced by 25 ms.
- **Full-snapshot projection**. Track each pending Run by id. Use its originating user event to distinguish interactive work from unsolicited wakeups. Fold durable events and live fragments into the [streaming card](../features/interactive-session.md) at half-second intervals. Reconstruct transient progress from Run status and creation time after restart. Save the next sequence before a network update. Card retries do not delay model or tool execution.
- **Crash-resilient reconciliation**: Before retrying an uncertain initial card reply after a crash, the streamer queries recent channel replies using deterministic reply UUIDs and `sendStartedAt` watermarks to avoid duplicate cards within the IM provider's query/dedup guarantees. The same lookup lets a retried thread-opening mention reuse the "processing" card the first try already sent. Lease-expired runs converge to closed, non-streaming cards through a 2-second recovery loop.
- **Private sharing controls**: Once per second per Channel, independently of answer streaming, select up to 16 settled offers due for an edit. Derive the status from durable confirmation and completion time so even a click that preceded card settlement is observed. Only edit the original card entity. Before each attempt, persist the next sequence and retry schedule. Allow five seconds per request and up to four retries after 2, 8, 30 and 120 seconds, measured from the preceding attempt start. A restart resumes pending edits. Success removes the control and clears retry state. Exhaustion leaves the last projection in place. No delivery, consent or Run transition depends on this edit.
- **Command replies**: Notices and command confirmations (`/activate`, `/new`, the unsupported-type and no-worker notices) are sent from the handler of the inbound message with a reply UUID derived from `(channelId, messageId, purpose)`; a retry or a replay of the stored inbox event sends each once while the platform's one-hour UUID window lasts.

### 1.6 Scheduler

- Evaluate active one-shots, fixed intervals and calendar schedules once per second. Use the intended calendar time directly. Collapse missed ticks, apply the busy policy and record skips and work atomically. See [Triggers and Scheduling](../features/triggers-and-scheduling.md).
- Withhold automatic IM delivery on conditional checks until settlement. A successful silent result suppresses the card or Ticket wakeup.

### 1.7 Authentication, Authorization & Secret Protection

- **Authenticator port**: Extracts `UserIdentity` from request headers/tokens into request context; business logic never reads identity from payloads.
- **Role separation**: Space `owner` and `operator` roles govern space resources (`owner` exclusively controls space deletion, member removal, identity links, retrieval grants and ownership transfer). Global `admin` (bootstrapped via `MEEPO_ADMIN_USER_IDS`) manages only the global `Models` and `Channels` registries and the global instructions.
- **Cryptographic storage boundaries**:
  - [Tool account](../features/tool-identity.md) credential bundles, channel `appSecret`s and model `apiKey`s are encrypted at rest with AES-256-GCM using `MEEPO_SECRET_KEY` (32 bytes as 64 hex characters; the server refuses to start without it). A key that cannot decrypt a stored credential fails the affected runs with `credentials_unreadable` and leaves every other space dispatching.
  - Worker enrollment tokens and space webhook tokens are stored exclusively as SHA-256 hashes; plaintext values are returned once at issuance.
  - Queued runs and pending tickets carry no credentials; a model key is decrypted when the run is claimed and travels only inside that `run.dispatch` frame over the worker's socket.
  - [Managed accounts](../features/tool-identity.md) use encrypted credential bundles. Grant changes and Run pins share the store transaction boundary. Status checks verify the live Run without retrieving credentials. The Server sweeps expired login state and eligible continuations every two seconds.
  - Channel app secrets and OAuth refresh tokens stay on the Server. A Channel connection caches its application token until 120 seconds before upstream expiry. Changes to the app ID or secret replace the connection. For [managed tool identities](../features/tool-identity.md), check the selected application and connection credentials before issuance, then recheck the lease, Space policy and application after any asynchronous token request. Never persist the token in Run records. The [media endpoints](worker-protocol.md#media-endpoints) use the Server connection directly.

### 1.8 Server tool installations

Deployment administrators grant a list of Spaces and exports for each installation. The Space owner selects one installation and export for each visible alias. A Space can disable the selection without uninstalling the component. A deployment without a manifest offers no extensions. Native names remain reserved across both hosts, including when the corresponding native capability is off.

A manifest groups installations by transport, `mcp` or `plugins`. Each has a unique installation id, `spaces`, `exports`, optional `deferred` export names, optional `aliases` keyed by original export, and `allowTickets` (default false). Server installations require nonempty lists. The [shared tool contract](worker-data-plane.md#extension-contract) defines declaration validation and execution limits. The server uses an explicit environment and absolute working directory for stdio. The model and Console cannot install code or change the destination. Secrets stay on the host. A Space authorization value can be supplied only to HTTPS component targets explicitly accepting it. It replaces the deployment default header on those targets. Rotating or clearing it cancels earlier bindings for that alias.

The server validates a candidate before publishing it. An invalid initial manifest prevents startup. A failed update keeps the last working generation, exposes degraded status, and excludes withdrawn grants. On each dispatch, resolve only enabled, authorized exports for the stored Space and task kind. Keep the resulting handles alive for the Run and epoch. Switching implementations leaves the old Run pinned. Removing an authorization or disabling an alias cancels affected handles and refuses further calls. Reclaim handles after the Run ends or loses its epoch. An unavailable handle fails closed after restart. A replacement with the same name cannot resume the old invocation.

## 2. Atomic Cross-Entity Transactions

PostgreSQL holds authoritative Server state. Each read observes one repeatable, read-only snapshot. A state transition runs at serializable isolation. Retry serialization failures and deadlocks by replaying the entire transaction, at most eight attempts in total. Only database effects may occur inside a replayable transition. Caller cancellation does not cancel an accepted write. Errors and panics roll back all its changes.

Worker capacity and eligible queue entries are locked during dispatch. At most one dispatched or running Run may belong to a Session, and a Ticket attempt may have at most one Run. Session change revisions are allocated in commit order within a Space. Gaps are valid. Event payloads retain escaped control characters for replay even when the corresponding text cannot be represented in a searchable field.

The schema administrator provisions tables, views, functions, indexes and lifecycle triggers before application startup. The runtime checks object availability and permissions without applying DDL. `GET /healthz` reports process liveness. `GET /readyz` returns 200 when a writable primary answers the Server probe and 503 on failure or timeout. Worker and Channel availability do not gate database readiness.

Domain services compute state transitions, while persistence ports commit multi-entity mutations atomically so crashes or concurrent requests never leave orphaned runs, duplicate transcripts, or lost receipts.

### Transaction boundaries and cancellation contract

| Atomic Operation        | Invariant & Mutated Entities                                                                                                                                                                                                                                                                                    |
| ----------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `TxEnqueueTurn`         | Deduplicates `(channelId, messageId)` (when from IM/receipt), appends the input `SessionEvent` and creates the `queued` `Run` that is the turn's queue entry.                                                                                                                                                   |
| `TxMergeQueue`          | At dispatch finalization or an eligible model boundary, coalesces only the initial contiguous sequence of compatible `queued` inputs with the same principal and retrieval authority into the earliest `Run` (`dispatched` with lease and combined inputs), marking absorbed runs `merged` (`mergedIntoRunId`). |
| `TxClaimTicket`         | Within the worker's claim transaction, takes a `pending` ticket the worker may serve while it has a free slot; increments `attempt`, sets `claimed` + `assignedWorkerId`, and inserts a `dispatched` `Run` with lease.                                                                                          |
| `TxAppend`              | Validates worker ownership, active lease, and contiguous `seq`; records `RunEvent` / `SessionEvent`, advances `Run` (`running` / `completed` / `failed`), settles `Ticket`, and enqueues receipt.                                                                                                               |
| `TxMaintenance`         | Check the caller and stored enrollment in the same transaction as the pause change or scoped cancellation. End held turns, settle cancelled Tickets and their receipts, fence late events and notify affected workers after commit.                                                                             |
| `TxExpire`              | Requeue an unstarted turn or fail an unstarted Ticket attempt with `worker_lost`. A started Run fails with `timeout` at its deadline or `lease_lost` on earlier recovery expiry or enrollment loss. Apply Ticket retry and receipt rules atomically.                                                            |
| `TxFire`                | Check revision and cursor, evaluate busy state, record a decision, advance status and create any resulting work and authority atomically.                                                                                                                                                                       |
| `TxReset` (`/new`)      | Closes active `main` session, fences its non-terminal runs (`interrupted`) including the queued ones, cancels its `resume_session` schedules, opens replacement session, and dedups the command.                                                                                                                |
| `TxRebind`              | Interrupts dispatched and running `main` turns held by a different worker, moves queued inputs and session bindings to the new worker, and appends migration `system_note`s. `thread` sessions remain untouched.                                                                                                |
| `TxClose` / `TxDelete`  | Closes session (or deletes space cascade), fences non-terminal runs including queued turns, and cancels bound `resume_session` schedules.                                                                                                                                                                       |
| **Ticket Cancellation** | Atomically transitions `pending \| claimed \| running \| manual_review` ticket to `cancelled` (checked against expected `status`/`attempt`), fences related non-terminal runs as `failed(cancelled)`, and enqueues a deduplicated origin receipt (`ticket:<id>:<attempt>:<status>`).                            |

**Post-commit abort delivery on cancellation**:
When cancelling a ticket (`POST /api/tickets/:id/cancel`), the database transaction commits **before** sending `run.abort` over WebSocket. Because associated runs are already persisted as `failed` with `terminalReason = 'cancelled'` once the transaction commits, the post-commit stop notifier selects runs on that ticket by `terminalReason === 'cancelled'` and sends `run.abort` to their assigned workers. Repeating a cancel request on an already-`cancelled` ticket returns the existing ticket unchanged (without rewriting `completedAt` or duplicating receipts) and re-emits `run.abort` so lost network frames are recoverable. Completed or failed tickets reject cancellation with `409`; if completion and cancellation race, optimistic `(status, attempt)` guards ensure the first committed state wins irrevocably.

## 3. Background Loops and Bounds

The control plane runs these periodic loops, each isolating the error of every item it visits:

1. **Dispatch Loop (woken by new work, at least every `1s`)**: Claims runs for every ready worker and sends them (§1.4).
2. **Lease Sweep (1s)**. Apply `TxExpire` at dispatch expiry, execution deadline, enrollment expiry or the [recovery cutoff](worker-protocol.md). While a started Run is recoverable, reserve its slot without granting execution rights. Serialize expiry, cancellation, revocation and reconciliation. Confirmed loss on reconnect immediately settles the missing started Run as `worker_lost`. Revocation settles held Runs in the revocation transaction. Notify the worker of fenced Runs after commit.
3. **Schedule Tick (`1s`)**: Commits due `Schedule` fires, each in its own transaction (§1.6).
4. **Channel Recovery (per channel)**: Rescans the channel registry every `10s` to start, restart or close channel connections; replays unfinished inbox events (once at start); re-reads missed group messages (once at start); retries pending card updates and replies every `2s`; and, once an hour, forgets processed-message records older than 7 days.
5. **Maintenance Loop (`60s`)**: Fails `pending` tickets nobody claimed for 24 hours (`unclaimed`) and forgets webhook idempotency keys older than 30 days.

The Console shows a worker offline on disconnect, build mismatch or heartbeat silence beyond three intervals. Queued inputs retain their affinity.

Query bounds: incremental session event reads (`seq > afterSeq`) return at most **500** events per call; cold-start worker snapshots with compaction enabled page in **50**-event batches.

## 4. Current Implementation Notes

- **Single-replica assumptions**: In-process timers, in-memory console stream grants (`30s` TTL), and per-space webhook rate counters (`60/min`) assume a single `meepo-server` instance.
- **Worker readiness barrier**: The server sends no `run.dispatch` to a connection before its `worker.ready`; workers also gate locally.
- **Webhook rate limit**: A fixed one-minute window per space held in memory; a restart resets the counters.
- **Tool rate limits**: `im_send` (20 posts per hour per session or ticket) and `ask_user_question` (10 questions per hour per session) use in-memory sliding windows that a restart resets.
