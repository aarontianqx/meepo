# Worker Protocol

> **Scope**: Defines the wire protocol of the `/ws/worker` channel between `meepo-worker` (client) and `meepo-server` — framing, handshake and reconciliation, request and notification contracts, durable event sequencing, fencing, leases, and payload bounds.

## 1. Transport and Framing

A worker keeps one outbound WebSocket to `/ws/worker` (`wss://` across untrusted networks) negotiated with the subprotocol `meepo.worker`. The enrollment token travels in the upgrade request as `Authorization: Bearer <token>`; an upgrade without it is refused with HTTP 401. The server stores only the SHA-256 of the token.

The channel is symmetric JSON-RPC 2.0 over text frames (one JSON object per frame, at most **1 MiB**). Either side may send requests and notifications; ids are integers or strings and unique per sender and connection.

Application errors use codes `-32001..-32009` and always carry `error.data = { reason, retryable, detail? }`. `reason` is a closed set:

| Reason              | Meaning                                                                                       |
| ------------------- | --------------------------------------------------------------------------------------------- |
| `unauthorized`      | Unknown, revoked or foreign token; request before `worker.hello`; superseded socket.          |
| `not_found`         | Unknown tool or resource.                                                                     |
| `validation`        | Malformed or rule-breaking payload (also: mismatched build, bad event ordering).              |
| `conflict`          | Request not allowed in the current state (for example a second `worker.hello`).               |
| `fenced`            | The caller no longer owns the run: wrong worker, stale epoch, expired lease, or terminal run. |
| `sequence_gap`      | `events.append` skipped a sequence number; `detail.ackedThrough` says where to resume.        |
| `rate_limited`      | Back off and retry (`retryable`).                                                             |
| `payload_too_large` | A bound in §7 was exceeded.                                                                   |
| `unavailable`       | Transient server fault (`retryable`).                                                         |

Standard JSON-RPC errors (`-32700` parse, `-32600` invalid request, `-32601` unknown method, `-32602` invalid params) carry no `data`. Request params of worker-to-server methods and of `run.dispatch` reject unknown fields; results and events tolerate them, while connection setup still requires matching builds. A request unanswered after **30 s** counts as a dead connection: the sender closes the socket and reconnects.

## 2. Handshake, Ownership and Leases

```text
Worker                                              Server
  │── worker.hello (version, workerId, …) ────►│ authenticate token, check build, bind token↔worker
  │◄─ { version, spaceIds, heartbeatSec, limits } ───│ attach socket (replacing any older socket of this worker)
  │── run.reconcile (active runs, recently finished) ►│ fence, requeue or confirm every run the worker holds
  │◄─ { valid, invalid, leasesMs{}, ackedThrough{} } ─────────────│
  │   (abort invalid runs and apply lease and deadline bounds)
  │── worker.ready ──────────────────────────────────►│ dispatching to this worker may begin
  │── worker.heartbeat (every heartbeatSec) ─────────►│ renew leases of the listed runs
```

- **Build identity**. Both peers send `version`. The server accepts 1–96 ASCII letters, digits or `.-_+` and requires exact equality with its own build. A mismatch after authentication records the reported build for diagnosis and returns `validation` with both identifiers. No socket is attached and no default Space binding is created. The worker checks the reply before reconciliation.
- **Development build format**. `dev-<revision>-<wire>` uses the first 16 hex characters of the Git commit and the first 16 hex characters of a SHA-256 digest of the shared protocol sources. A source archive without Git uses `src` plus 13 hex characters of a digest of the crate sources instead of a commit. Source digests visit relative file names in sorted order, normalize CRLF to LF and omit host paths. This identifies builds for coordination. Enrollment remains the authority for access.
- **Token binding**: A token belongs permanently to the first `workerId` that uses it, and a `workerId` to one token. The server re-checks the token on **every** request, so revocation takes effect immediately and a revoked worker's socket is closed.
- **One socket per worker**: A new `worker.hello` for a `workerId` replaces the older socket, which is closed; frames still arriving on it fail with `unauthorized`.
- **Ready before dispatch**: Require one successful `run.reconcile` followed by `worker.ready` before run traffic. Reject out-of-order or duplicate steps with `conflict`. _Rationale: the worker must first apply the reconciliation verdict, otherwise a dispatch could race with the abort of a run it still holds._
- **Execution leases**. The server grants up to three heartbeat intervals (normally 45 seconds), capped by the Run deadline. A heartbeat renews listed live leases only. The start acknowledgment includes `leaseMs`, and heartbeats and reconciliation report remaining lease times by Run. `remainingMs` separately bounds the total execution time when a deadline exists. Measure from the local request send time to account conservatively for transit.
- **Recovery**. An expired dispatch follows the unstarted loss rules. A started Run keeps its owner and slot until the earlier of its execution deadline or a persisted recovery cutoff (normally 600 seconds after lease expiry). While expired it admits no tool calls, new events or input pulls. A matching, authorized reconciliation before the cutoff restores the lease up to that cutoff. Only successful heartbeat renewal establishes a new cutoff. Stop, close, rebind, lost authority and confirmed process loss take precedence. See [settlement](server-control-plane.md).
- **Reconciliation**: For each run the worker reports as active, the server answers `valid` when worker, epoch, enrollment, status and time limits allow execution or recovery, otherwise `invalid` (the worker must stop it without emitting more events). A held run the worker does **not** report is requeued if it was only `dispatched`, and failed with `worker_lost` if it was `running`. `ackedThrough` gives the highest durable event sequence for every reported run and for every `recentlyFinished` run of this worker.

## 3. Worker-to-Server Requests

| Method               | Params                                                                                                          | Result                                                                                                                                                                                     |
| -------------------- | --------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `worker.hello`       | `workerId`, `hostname`, `os` (`darwin\|linux`), `arch`, `tags[]`, `capacity{maxSlots}`, `version`, `features[]` | `version`, `spaceIds[]`, `heartbeatSec`, `limits{frameBytes, eventsBatchMax, eventsBatchBytes, maxUnackedEvents, maxUnackedBytes}`                                                         |
| `run.reconcile`      | `active[{runId, dispatchEpoch}]`, `recentlyFinished[]`, `localSessions[]`                                       | `retiredSessions[]`, `valid[]`, `invalid[]`, `ackedThrough{runId: seq}`, `remainingMs{runId: milliseconds}`, `leasesMs{runId: milliseconds}`                                               |
| `worker.ready`       | `{}`                                                                                                            | `{ accepted: true }`                                                                                                                                                                       |
| `worker.heartbeat`   | `extensionFailures{name: reason}`, `cleanupWarnings`, `activeProcesses`, `activeSlots`, `activeRunIds[]`        | Map of renewed `runId` to remaining lease milliseconds. Reconcile if a still-executing Run is missing.                                                                                     |
| `run.inputPending`   | `runId`, `dispatchEpoch`                                                                                        | Boolean hint for a live, owned Run. True only if the first queued input can currently join this turn under the same rules as `run.takeInput`. Never reserve, merge or return message text. |
| `run.takeInput`      | `runId`, `dispatchEpoch`, `batchId`                                                                             | Ordered array of appended prompts. Require a running interactive lease. Repeating a consumed batch returns the same inputs. Bound encoded prompt contributions to 256 KiB.                 |
| `events.append`      | `runId`, `dispatchEpoch`, `events[{seq, event}]`                                                                | `{ ackedThrough, remainingMs?, leaseMs? }`                                                                                                                                                 |
| `access.resolve`     | `runId`, `dispatchEpoch`, `provider`, `command`, `operation` (read, write or exec), `readOnly`, `wait`          | `{status}` with required or forbidden, or `{status:"granted",grant,fields}` with a grant ID and confidential string map. A wait can only arm a previous miss on this Run.                  |
| `access.check`       | `adapters` mapping provider IDs to command arrays (16 KiB), `grants` listing up to 1024 active grant IDs        | Array of stale grants to stop on this Worker. Sent on connect and while granted processes are alive.                                                                                       |
| `history.resolve`    | `runId`, `dispatchEpoch`, `sessionRef?`                                                                         | Nullable `{sessionId, workspaceEpoch}`. See [history resolution](#history-resolution).                                                                                                     |
| `tool.call`          | `runId`, `dispatchEpoch`, `name`, `args`, `idempotencyKey`, `bindingId?`                                        | `{ result }`                                                                                                                                                                               |
| `prompt.prepare`     | `runId`, `dispatchEpoch`                                                                                        | `base`, `timezone`, `global?`, `instructions?`, `skill?`, `window?`, `conditional?`                                                                                                        |
| `session.snapshot`   | `runId`, `dispatchEpoch`, `afterSeq?` (default `0`), `limit?` (default `50`, at most `500`)                     | `{ entries[{seq, type, payload, timestamp, runId?}], hasMore, compaction?{coversThroughSeq, summary} }`                                                                                    |
| `session.compaction` | `runId`, `dispatchEpoch`, `coversThroughSeq`, `summary`, `degraded`                                             | `{}`                                                                                                                                                                                       |

`prompt.prepare` requires the current Worker, dispatch epoch and live running lease. The optional `window` carries `chatId`, `chatLabel?`, `threadId?` and `anchorMessageId?`. The anchor belongs to the Session. Per-message IDs travel in the attributed input. Only a conditional check may request silent completion. The response includes the frozen identity, the frozen timezone, the latest Global and Space instructions and, for a direct command, the text after `/skill`. Prompt text assembled on the Worker stays local. The optional `measurement.prompt` contains `{reason, systemBytes, workerBytes, skillCount, truncated}`. Reasons are `initial`, `resume`, `update` and `compaction`.

`session.snapshot` returns a page of the session's transcript, oldest first, for a worker that has to rebuild the model's context. It needs the same live lease and is only valid for a turn (a ticket has no transcript). The page holds the entries recorded before the run's own input (queued turns behind it are not part of its past) except the history-only entries the run's prompt already carried; a page is cut at 512 KiB of payload so it always fits a frame, and `hasMore` tells the worker to ask again with the last `seq` as `afterSeq`. On the first page (`afterSeq = 0`) the result may carry `compaction`: the latest usable (non-degraded) summary of the transcript's beginning that stays clear of the run's own input and of the history the prompt carries; the entries then start after the `coversThroughSeq` it names. `session.compaction` keeps a summary a worker made while rebuilding, so the next worker reads less. It needs the same live lease, accepts a summary of 1 byte to 32 KiB, and is refused (the worker carries on without it) when `coversThroughSeq` reaches the run's own input or any history-only entry delivered with that run, because a summary there would hide entries the prompt does not repeat. A clean summary replaces the one at the same boundary; a degraded one (made from an excerpt after a failed summarization) never replaces a clean one, is never returned by `session.snapshot`, and leaves a `system_note` in the transcript saying that early context was truncated. Plus one notification, `run.delta` (§5). Every method after `worker.hello` requires the worker's current socket and a valid token.

### History resolution

`history.resolve` is a Worker-only read. Without a reference, a successful null reply verifies the calling Worker's running Run, epoch and live lease. An isolated private publication has no access. With a reference, apply the same checks as a visible Session read, including current grants, the original source and a surviving visible row. Return the internal Session ID and current workspace epoch only if still bound to the requesting Worker. Return null for a different binding. A stale, foreign or unauthorized reference fails. Resolution returns no message text and does not create references. The Worker verifies the local epoch before opening the journal and checks the target again before releasing results. Keep internal locators out of CLI responses.

### Process synchronization

After readiness the Worker sends `process.sync({processes, notify})` for changed snapshots, pending completions, ownership rechecks and at least every 15 seconds with live managed commands on a healthy connection. The snapshot includes up to 768 [process records](domain-model.md#managed-processes). It carries no command text, output, OS process identifier or credential. `notify` contains terminal process IDs eligible for a conditional wake. The Server returns `{retire, acknowledged}` with process IDs to discard and accepted notification IDs, respectively. Retry unacknowledged notices after reconnect within the retention bounds. A matching receipt cannot cause another wake. The next registration discards the previous snapshot.

The Server checks the enrolled Worker, stored Space, started Run and current Session generation. A Session Run may still be running or have completed successfully. A Ticket attempt must still be running. Isolated private publications have no processes. Invalid records are retired. Session close notifications request an authoritative recheck to avoid a late close stopping a newer generation. A completion can enqueue work only after the launching Run completed. Process metadata confers no authority to invoke tools.

## 4. Server-to-Worker Messages

| Message         | Kind         | Params                                                                                                                               | Behavior                                                                                                                                                                                                                                                                                         |
| --------------- | ------------ | ------------------------------------------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `run.dispatch`  | request      | `runId`, `dispatchEpoch`, `spaceId`, `target`, `source`, `currentTime`, `model`, `serverTools[]`, `timeoutSeconds?`, `privateShare?` | Answered immediately with `{status: "accepted"}` or `{status: "rejected", reason: draining\|unsupported\|invalid, message}`. A rejection returns a `draining` run to the queue and fails the others with `dispatch_rejected`. A repeat of a dispatch the worker already holds is accepted again. |
| `process.stop`  | request      | `processId`, `runId`                                                                                                                 | Boolean. Signal only a matching managed command. Return false for a missing record or owner mismatch.                                                                                                                                                                                            |
| `run.abort`     | notification | `runId`, `reason?`                                                                                                                   | Stop the run silently; the server already decided its fate.                                                                                                                                                                                                                                      |
| `session.close` | notification | `sessionId`                                                                                                                          | Release the in-memory pin. Cancellation and lease fencing are independent. Preserve local data.                                                                                                                                                                                                  |

`target` is `turn { sessionId, sessionKind, prompt, workspaceEpoch, moreQueued, mergedSourceIds[], attachments[] }` (a turn inside a session's conversation) or `ticket { ticketId, attempt, objective, contextSummary? }` (an isolated task). For a turn, `mergedSourceIds` lists the surviving input first, then the absorbed inputs in order. Each entry is its platform message ID or, if absent, its run ID. `model` carries the provider kind, endpoint, credential and capabilities of the model for this run; it is injected per dispatch, never stored by the worker, and never logged.

- **Private publication**: For a Turn, `privateShare` is either `{mode: "offer"}` (confirmation notice without a model request) or `{mode: "answer", request: string}` (isolated answer). Both bypass regular Session execution. The latter may use only the [retrieval tools](../features/session-retrieval.md) for the verified sender's private scope. No private evidence is included in dispatch. Only final text, metrics and lifecycle events travel back.
- **Dispatch epoch**: Each claim of a run raises `dispatchEpoch`. Every later worker request names the epoch it was dispatched with, so a stale holder (an earlier dispatch that was requeued and handed to someone else) is fenced even if its connection comes back.
- **Session affinity**: A session binds to the worker that appended its `run_started`; only that worker is offered the session's later runs, one at a time. Before `run_started` a dispatch is replayable; after it, the run is committed to that worker.

A Turn with `source.kind = "compact"` is a [manual compaction](worker-data-plane.md#manual-compaction). Its `prompt` contains only optional summary emphasis, empty by default. It carries no attachments or user authority. It follows ordinary dispatch, lease, cancellation and terminal event rules. The completion summary reports the outcome without exposing the generated summary.

## 5. Canonical Events and Streaming Deltas

`events.append` carries canonical events, numbered per run from `seq = 1`:

- Lifecycle: `run_started { workerId, sessionId?, ticketId? }` (always first), and exactly one terminal event: `run_completed { resultSummary?, usage?, silent? }`, `run_failed { error, code? }`, `run_merged { mergedIntoRunId }` or `run_dropped`.
- Content: `assistant_text { content }`, `tool_call { toolCallId, toolName, args }`, `tool_result { toolCallId, result, isError }`, `context_note { content }`.
- Accounting uses `run_metric { activity, measurement }` with activity `model`, `summary_request` (individual cost), `summary` (committed replacement), `context` (measurement or refresh without summarization), `rebuild`, `retry` or `repeating`. Measurements include disjoint token counts `input`, `output`, `cacheRead`, `cacheWrite`, nullable `estimated`, `window`, `after` in tokens, a `degraded` flag and `elapsedMs` since execution began. They share canonical sequencing and never become conversation messages. The terminal total includes cached inputs once and replaces provisional totals. A missing report is unknown.
- A `subagent { progress }` record belongs to the parent Run and dispatch epoch. Required progress fields are `agentId`, `executionId`, `profile`, `instructionSeq`, `state`, `queueMs` and `elapsedMs`. Nullable fields are `toolCallId`, `toolName`, `argsDigest`, `activity` and `measurement`. States are `queued`, `running`, `tool_call`, `tool_result`, `tool_error`, `usage`, `completed`, `failed`, `cancelled` and `timeout`. Terminal progress may include an optional `outcome` (`done`, `partial`, `blocked` or `unknown`) for the covered instruction. This self-assessment is independent of the execution state. Child tools require acknowledgement before execution. External calls match one acknowledged call by id, tool name and SHA-256 of serialized JSON arguments (lowercase hex). No child text, arguments or tool results appear in this progress record.

`run.delta` carries `{runId, channel: "text", text}` or `{runId, channel: "generating"}`. The latter signals model activity without reasoning content. Match the sending Worker to the tracked Run. These notifications are lossy, unacknowledged and never replayed. Durable events determine the final answer.

### Ordering, Dedupe and Fencing

1. **Contiguous batches**: A batch holds 1 to 64 consecutive events (at most 256 KiB of event JSON). The server stores the events it has not stored yet, skips duplicates silently and answers the cumulative `ackedThrough`. A batch that starts beyond `ackedThrough + 1` fails with `sequence_gap`.
2. **Fencing**: A batch from a worker that does not hold the run, or names a stale epoch, or arrives after the lease expired or the run ended fails with `fenced`; the worker stops the run. _Exception_: a retry of a batch that is already durable succeeds even after the run ended, so a lost response to the terminal batch does not make the worker believe it was fenced.
3. **Event rules**: Content before `run_started` and events after a terminal event are `validation` errors. The first `run_started` moves the run to `running`; a terminal event ends it. A `run_failed` code is stored as the run's error code.
4. **Server-originated failure**: When the server ends a run itself (`lease_lost`, `worker_lost`, `dispatch_rejected`, missing model), it appends a `run_failed` event after the last durable event, so the event log is complete without the worker.
5. **Barrier**: The worker waits for the acknowledgment of every non-delta boundary before taking the next step: an `assistant_text` and its `tool_call`s are durable before any tool runs, and a `tool_result` is durable before the next model request. _Rationale: after a crash the server's log never lacks the fact that a tool was invoked, which recovery needs to decide what is safe to repeat._
6. **Backpressure**: A worker stops starting new model and tool steps beyond 256 unacknowledged events or 1 MiB of them.
7. **Reconnect**: On a new connection the worker keeps its runs, reports them in `run.reconcile`, aborts the ones the server declares `invalid`, and resends every event beyond `ackedThrough` after `worker.ready`. Duplicates are harmless by rule 1. Workers report in-memory session pins. A confirmed close or transfer allows their release. Heartbeats carry the cumulative count of prolonged writer waits and extension failures. Only generic categories and ordinal labels reach the console.

## 6. Server-Hosted Tools

`tool.call` executes a tool that lives on the server; the dispatch lists the tools the run may use (`name`, `description`, JSON-Schema `parameters`, `effect: read|write|external`, `availability`, `upload`, `binding|null`). The call requires a run that is `running` under the caller's worker, epoch and live lease, otherwise `fenced`.

_Idempotency_: for `write` tools the server keeps a receipt per `(runId, idempotencyKey)`; a repeated key returns the **first** result without running the tool again, whatever the new arguments. The worker uses the model's tool-call id as the key, so a call retried after a lost response never writes twice. An unknown tool is `not_found`.

An `upload` declaration routes calls carrying `filePath` through the binary endpoint. An external declaration has a binding containing `id, source, installationId, exportName, generation, contractDigest`. Only the name, description and parameters are model-facing. External calls echo the opaque id as `bindingId`. The server verifies the Run, epoch, alias, current grant and live lease, and requires exactly one acknowledged `tool_call` with the same call id, name and arguments. The reservation and lease check share a transaction. Concurrent duplicates wait for the receipt. A reservation with an unknown outcome cannot be replayed. These rules prevent automatic retries of a potentially billable operation after disconnection. A missing binding fails closed.

### Media Endpoints

Both endpoints use HTTP on the worker channel's origin, with the same TLS policy and bearer worker token. They require a running lease for the specified worker, run and dispatch epoch. Each binary payload is limited to 10 MiB. Keeping bytes outside the WebSocket avoids competing with event traffic and exceeding the frame limit.

- `POST /worker/media` accepts JSON `{workerId, runId, dispatchEpoch, attachmentId}` and streams raw bytes with the media type and optional `X-Attachment-Name` (base64-encoded UTF-8 file name). Validate the live lease and resolve `attachmentId` against a registered resource in the Run's own session. Its originating Run, after following a merge, must be this Run or an earlier started Run. Registration comes from an admitted live input, including explicitly quoted resources. File names, prompt text, imported history, another session and isolated private operations grant no access. Bound the actual stream to 10 MiB. Keep platform credentials on the server and avoid persisting original bytes there.
- `POST /worker/media/send` takes raw bytes and query parameters `workerId`, `runId`, `dispatchEpoch`, `idempotencyKey`, `kind` (`file` or `image`), `fileName` and optional `targetChatId`. The server runs the same authorization, rate limiting and receipt handling as a write call to `im_send`. Success returns `{result: {messageId, chatId}}`. An upload to the platform never counts as delivery until the message is accepted.
- Invalid credentials return 401, a missing resource returns 404 and an oversized upload returns 413. The worker reports a failed download as a note and a failed post as a tool error.

## 7. Bounds

| Bound                             | Value        |
| --------------------------------- | ------------ |
| Frame                             | 1 MiB        |
| Events per batch                  | 64           |
| Event bytes per batch             | 256 KiB      |
| Unacknowledged events / bytes     | 256 / 1 MiB  |
| Tool arguments and results        | 64 KiB UTF-8 |
| Mailbox message (prompt)          | 256 KiB      |
| Heartbeat interval / lease        | 15 s / 45 s  |
| Request timeout                   | 30 s         |
| Smallest supported context window | 4096 tokens  |

## 8. Current Implementation Notes

- At claim, freeze `timeoutSeconds` for the attempt. Interactive runs default to no deadline and omit the field. Ticket attempts default to 7,200 seconds. When the first `run_started` commits, persist `deadlineAt = now + 1000 × timeoutSeconds`. Cap lease renewals at this instant. Start acknowledgements (including replay) and reconciliation include only the remaining milliseconds for timed runs. The worker subtracts transport time by measuring from request submission on a monotonic clock. Reconnection can only shorten this budget. The server rejects late work and settles expired runs with `timeout` even without a connection. Queue time before execution is excluded.
- Scheduling decisions take place before dispatch. Eligible active turns pull additional text at safe boundaries. See [delivery modes](../features/interactive-session.md#delivery-modes).
- For tickets, `run_started` identifies the ticket instead of a session. The worker reports at most 2,000 characters of the closing text as `resultSummary`.
- Reasoning parts of an assistant message stay worker-local; they are not events yet.
- The worker connects with plain `ws://`; `wss://` is expected to be terminated by a reverse proxy until TLS support lands in the worker.
