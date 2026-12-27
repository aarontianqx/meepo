# Feature: Asynchronous Ticket Pipeline

> **Scope**: Defines **Tickets** — independent, self-contained background tasks — including their state machine, attempt isolation, conservative retry eligibility, idempotency propagation, cancellation fencing, creation entry points, and origin-session receipts.

A Ticket retains the creator’s [group retrieval authority](session-retrieval.md) across attempts. A receipt destination grants no access. Private access is never delegated.

## 1. Purpose and Isolation Model

Interactive sessions optimize for stateful human dialogue pinned to one machine. Long-running, deferred, scheduled, or webhook-triggered jobs (audits, multi-step investigations, CI/alert triage, batch refactorings) are modeled as **Tickets**:

```text
Agent tool / Console / HTTP / Webhook / Schedule
        │
        ▼
  pending Ticket ──claimed──► Attempt N (Run in fresh <dataDir>/tickets/<id>/attempt-N) ──► Outcome + Origin Receipt
```

- **No session affinity**: Any online, enrolled worker matching `space.requiredTags ∪ ticket.requiredTags` with a free slot may claim a pending ticket; pending tickets are claimed oldest first, so the first eligible worker that asks for work gets it.
- **Independent delegation**. A Session calls `create_background_task` with a self-contained `objective`, optional `contextSummary` and `requiredTags`, and explicit `timing`. `{kind:"now"}` returns a Ticket ID and status. Future timing creates a [schedule](triggers-and-scheduling.md). A receipt is a separate input to the originating Session. A successful silent check records the result without waking the origin.
- **Clean context**: The attempt receives the [ticket prompt](prompt-and-context.md#ticket-single-turn-prompt) without raw chat history. It has a fresh workspace and access to shared Space memory and eligible tools. Session-only orchestration and question tools are withheld, so a ticket cannot create further tickets or schedules. See [tool availability](../architecture/worker-data-plane.md#server-backed-tools).
- **Fresh workspace per attempt**: Every dispatch increments `attempt` (`1..3`) and creates a brand-new `<dataDir>/tickets/<ticketId>/attempt-<attempt>` directory; each attempt retains its own workspace and journal after success, failure, cancellation or retry.

## 2. Ticket State Machine

| Current State                                       | Trigger / Condition                                       | Next State      | `terminalReason` / Side Effects                                      |
| --------------------------------------------------- | --------------------------------------------------------- | --------------- | -------------------------------------------------------------------- |
| `pending`                                           | Claimed by an eligible worker (`TxClaimTicket`)           | `claimed`       | `attempt += 1`, `assignedWorkerId` set, `dispatched` `Run` created   |
| `pending`                                           | Unclaimed for `24h` (`now - pendingSince >= 86,400,000`)  | `failed`        | `unclaimed`; enqueues origin receipt                                 |
| `claimed`                                           | Worker emits `run_started` (`TxAppend`)                   | `running`       | `Run` transitions to `running`                                       |
| `claimed`                                           | Lease expires before `run_started`, `attempt < 3`         | `pending`       | `Run` marked `failed(worker_lost)`; `pendingSince` reset; no receipt |
| `running`                                           | Agent finishes normally (`run_completed`)                 | `completed`     | `result.summary` stored; enqueues origin receipt                     |
| `running`                                           | Agent/model errors (`run_failed`)                         | `failed`        | `error` (summary stores error message); enqueues origin receipt      |
| `running`                                           | Recovery expires, retry-eligible, `attempt < 3`           | `pending`       | `Run` marked `failed(lease_lost)`; `pendingSince` reset; no receipt  |
| `running`                                           | Recovery expires, **not** retry-eligible, `attempt < 3`   | `manual_review` | `Run` marked `failed(lease_lost)`; enqueues origin receipt           |
| `claimed` / `running`                               | Dispatch or recovery expires with `attempt >= 3`          | `failed`        | `max_attempts`; enqueues origin receipt                              |
| `manual_review`                                     | Operator retries (`POST /api/tickets/:id/requeue`, `< 3`) | `pending`       | `assignedWorkerId` cleared, `pendingSince` reset to `now`            |
| `manual_review`                                     | Operator abandons (`POST /api/tickets/:id/abandon`)       | `failed`        | `abandoned`; enqueues origin receipt                                 |
| `pending` / `claimed` / `running` / `manual_review` | Operator cancels (`POST /api/tickets/:id/cancel`)         | `cancelled`     | `cancelled`; fences runs, sends `run.abort`, enqueues origin receipt |

`completed`, `failed`, and `cancelled` are terminal (`completed` means the agent finished execution and produced `result.summary`, not human sign-off).

## 3. Conservative Retry Policy and Idempotency

### Attempt Retry Eligibility (`maxAttempts = 3`)

Each attempt has a separate execution deadline, normally two hours from start. Expiry atomically fails the run and reports the ticket outcome to the origin. Never auto-retry a timeout. An unresolved potentially mutating tool requires manual review while attempts remain, otherwise fail with an unknown-outcome warning.

An expired execution lease reserves the attempt during [recovery](../architecture/worker-protocol.md). Apply these rules only on definitive loss, including a missing attempt at reconciliation or loss of enrollment. A manual maintenance cancellation follows normal Ticket cancellation and never triggers retry.

1. **Never started (`run.startedAt === undefined`)**: Safe to auto-retry (`pending`).
2. **Explicitly idempotent (`ticket.idempotent === true`)**: Safe to auto-retry (`pending`).
3. **Proven read-only tool trace**: Safe to auto-retry if every persisted `tool_call` event in that run's `RunEvent` journal is either a local read (`read`, `grep`, `find`, `ls`) or a [session retrieval](session-retrieval.md) call (`session_list`, `session_search`, `session_read`). The same classification determines whether an unresolved call requires review on timeout. All other calls, including unknown names such as `glob`, require review. External reads may incur costs. A filename pattern is an argument to `find`.
4. **Otherwise**: If `attempt < 3`, the ticket parks in **`manual_review`** so a human operator can inspect the recorded attempt trace in the Console and choose either **Retry** (`requeue`) or **Abandon**. If `attempt >= 3`, the ticket terminates as `failed(max_attempts)`.

### `pendingSince` Expiration Clock

Each ticket tracks `pendingSince`, initialized at creation and reset **only** when transitioning back into `pending` (via automatic retry or manual `requeue`). Unrelated metadata updates do not extend the 24-hour `unclaimed` deadline, and time spent executing a prior attempt does not eat into a retried ticket's pending window.

### Downstream Idempotency Key Propagation

During attempt `N`, the worker injects `<ticketId>-<N>` into:

- The user prompt (`Tool environment: MEEPO_IDEMPOTENCY_KEY=<ticketId>-<N>...`).
- `bash` subprocess environment variables (`MEEPO_IDEMPOTENCY_KEY`).
- MCP `callTool` request metadata (`_meta.meepoIdempotencyKey`).

_Rationale: Distinguishes per-attempt execution keys (`<ticketId>-<attempt>`) from webhook ingestion keys (`Idempotency-Key`), allowing cooperating external scripts and MCP servers to deduplicate retries safely._

## 4. Cancellation, Observability, and Origin Receipts

- **Cancellation (`POST /api/tickets/:id/cancel`)**: Commits ticket `cancelled`, fences active runs as `failed(cancelled)`, and enqueues the origin receipt in one transaction before sending `run.abort` to assigned workers. Repeating cancel on an already-`cancelled` ticket is idempotent (returning the unchanged ticket and re-sending `run.abort`); cancelling a `completed` or `failed` ticket returns `409`. Session card `Stop` buttons in IM do **not** cancel independent tickets. Cancellation stops active subprocesses and prevents retries, but does not roll back external effects already performed.
- **Per-attempt execution trace**: Non-delta events (`run_started`, `tool_call`, `tool_result`, `assistant_text`, `context_note`, terminal events) are persisted in `RunEvent` per `runId` and inspectable per attempt via `GET /api/tickets/:id/runs`.
- **Origin session receipts**: With `originSessionId`, transitions to `completed`, `failed`, `cancelled` or `manual_review` record a [receipt](../architecture/domain-model.md) and normally write the summary to the origin in the same transaction. A successful silent check records the receipt without writing to the origin. When an attempt fails with a Worker error, the receipt contains a generic failure notice. Detailed diagnostics remain in the management record because the origin may be a shared chat. Automatic retries to `pending` stay silent so transient failures do not generate chat noise.
  - If the origin session is **open** (`active` or `idle`): dispatches a `system_note` turn through the session queue (waking the session agent to report or act on the outcome; queued behind active work if busy).
  - If the origin session is **`closed`**: records a transcript-only note without waking a runner or posting to IM.

## 5. Creation Entry Points and Controls

| Entry Point                                     | Authentication                 | `originSessionId`        | `idempotent` Flag                                             |
| ----------------------------------------------- | ------------------------------ | ------------------------ | ------------------------------------------------------------- |
| Direct API (`POST /api/tickets`)                | Space manager                  | Optional (same space)    | Supported (`boolean`, defaults to `false`)                    |
| Webhook (`POST /api/webhooks/:spaceId/tickets`) | Space Bearer secret or manager | Forbidden (always unset) | Supported (`boolean`); separate from `Idempotency-Key` header |
| Console ticket form                             | Space manager                  | Unset                    | Omitted by design (uses conservative trace-based retry)       |
| Agent `create_background_task` tool             | Active session `running` lease | Bound to calling session | Omitted by design (never inferred from natural language)      |
| `Schedule` (`action.kind = 'create_ticket'`)    | Current task author            | Preserved from schedule  | Omitted by design (`false`)                                   |

Webhook `Idempotency-Key` headers deduplicate **HTTP ticket creation requests** for 30 days (`409` on payload hash mismatch); they do not mark the created `Ticket` itself as `idempotent: true`.

## 6. Current Implementation Notes

- **Models**: A ticket whose space has no model (or whose provider credential cannot be read) stays `pending` instead of failing, so configuring the model later lets it run; the 24-hour `unclaimed` clock still applies.
