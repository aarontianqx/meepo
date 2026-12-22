# Feature: Triggers and Scheduling

> **Scope**: Defines Meepo's unified execution domain (`Schedule → Ticket | Turn → Run`), `at` and `cron` timing rules, jitter/coalescing/staleness bounds, atomic fire commitment, `Run` state transitions, and the context-continuity boundary governing agent scheduling tools.

Each firing inherits the Schedule creator’s [group retrieval authority](session-retrieval.md), subject to current grants. A resumed Session cannot lend its last speaker’s identity to a timer.

## 1. The Unified Execution Model

Meepo models all deferred, recurring, interactive, and asynchronous work with five orthogonal nouns:

```text
Schedule (when) ──fires──► Ticket (independent work) | Turn (in-session work) ──executed as──► Run (attempt)
```

| Entity       | Question Answered              | Responsibility                                                                                              |
| ------------ | ------------------------------ | ----------------------------------------------------------------------------------------------------------- |
| **Schedule** | _When_ is work produced?       | Durable server timer pairing `timing` (`at` or `cron`) with `action` (`create_ticket` or `resume_session`). |
| **Ticket**   | _What_ independent work?       | Self-contained objective executed in a fresh workspace on any eligible worker; retryable up to 3 attempts.  |
| **Turn**     | _What_ in-session work?        | One continuation (`turnRef = {sessionId, sourceId}`) of an existing Session on its pinned worker.           |
| **Session**  | _In which_ persistent context? | Window-bound conversation container (`main` or `thread`) owning the canonical event transcript.             |
| **Run**      | _Who_ ran it, to _what_ end?   | Single execution attempt of a Ticket or Turn, owning lease, sequenced events, usage, and settlement.        |

_Rationale: Unifying reminders, cron wakeups, interactive chat turns, and async tickets under `Schedule → Ticket | Turn → Run` eliminates parallel job schedulers and ensures lease fencing, usage accounting, and event deduplication work identically across every trigger._

## 2. Schedule Semantics and Timing Rules

### Timing Variants

- **One-shot (`{ kind: 'at', at: <epoch-ms> }`)**: Fires once as soon as `now >= at`, transitions `status` from `'active'` to `'done'`, and sets `lastFiredAt = now`. If the server was offline at `at`, it catches up **once** on the next scheduler tick (`coalescedCount = 1`). Jitter does not apply to `at`.
- **Recurring (`{ kind: 'cron', expression: '<5-field>', timezone?: '<IANA>' }`)**: Strictly 5-field cron expression (`minute hour day-of-month month day-of-week`) evaluated in `timing.timezone` (defaulting to `space.timezone`, then `'UTC'`), with daylight-saving transitions handled according to IANA rules. Stored timestamps remain UTC.

### Action Variants and Staleness Cutoff

- **`create_ticket`**: Materializes a fresh `pending` `Ticket` (`title` derived from the first 80 chars of `objective`, inheriting `requiredTags ?? space.requiredTags` and optional `originSessionId`). Runs indefinitely until cancelled (`deleted`).
- **`resume_session`**: Enqueues a `wait` `Turn` (`<schedule-fire ...>`) into `sessionId`.
  - **7-day staleness guard**: When a recurring `resume_session` schedule fires more than **7 days** after `createdAt` (`now - createdAt > 7 × 86,400,000`), that delivery fires one final time with `stale="true"` and atomically transitions the schedule to `'done'`. If continued automation is still desired, the woken agent must explicitly call `schedule_create` to register a new 7-day schedule.
  - **Session lifecycle coupling**: Closing a session or running `/new` cascade-deletes (`status = 'deleted'`) all `resume_session` schedules targeting that session (and any fire encountering an already-closed session deletes the schedule without dispatching). `create_ticket` schedules are unaffected by `/new`, even when carrying `originSessionId`.
  - **Per-session cap**: At most **50** active `resume_session` schedules may exist per session, bounding recursive `schedule_create` calls from machine turns.

### Jitter, Coalescing, and Atomic Fires

- **Deterministic jitter**: Every `cron` schedule adds a deterministic offset derived from `hash(scheduleId) % floor(min(0.1 × periodMs, 15 minutes))` to its ideal fire instants, spreading synchronized schedules (such as `0 9 * * *`) across workers without losing predictability.
- **Missed-fire coalescing**: All jittered fire instants falling in `(lastFiredAt ?? createdAt, now]` collapse into a **single** fire carrying `coalescedCount` (bounded at `10,000` iterations).
- **Atomic commitment (`TxFire`)**: Advancing `Schedule.lastFiredAt`/`status`, recording `ScheduleFire`, and inserting the resulting `Ticket` or queued `Turn` commit in one database transaction. When the target session is busy or its bound worker is offline, the `Turn` queues durably (`wait`) rather than dropping or interrupting mid-turn.
- **Agent one-shot times are ISO 8601 with an offset**: In `schedule_create` and scheduled `ticket_create`, `timing.at` accepts an ISO 8601 string that carries an explicit offset (`2026-11-17T09:00:00+08:00` or `...Z`), resolved to epoch ms before it reaches the server; epoch ms is still accepted. A time without an offset is rejected with an example, never interpreted in a guessed zone. `schedule_create`, `schedule_list` and scheduled `ticket_create` results add `nextFireAtLocal`, `createdAtLocal` and `lastFiredAtLocal` (ISO 8601 in the session timezone) next to the epoch fields.
  _Rationale: models compute epoch milliseconds badly and cannot read them back; ISO with offset lets the model reuse the exact clock it is shown and lets it verify what it scheduled._
- **Agent-created one-shots must lie in the future**: `schedule_create` and scheduled `ticket_create` reject an `at` that is not after the server clock, and the error states the current server time (ISO and epoch ms) so the model can retry. Console/HTTP creation keeps the catch-up semantics above.
  _Rationale: models cannot see the clock and compute epoch milliseconds badly; a silently accepted past time fires at once and looks like success._
- **Attribution**: Schedules created via Console HTTP record the caller's `userId` as `createdByUserId`; schedules created by agent tools use the author of the executing run’s first user message, falling back to `'agent'` when absent.

## 3. Run State Machine

A session turn has a queued `Run` before dispatch. Each ticket attempt receives a new `Run` when claimed.

| From                                | Event / Transition                                                 | To           | `terminalReason` & Notes                                     |
| ----------------------------------- | ------------------------------------------------------------------ | ------------ | ------------------------------------------------------------ |
| `queued`                            | Claimed by its worker and sent as `run.dispatch`                   | `dispatched` | `leaseExpiresAt` armed (`now + 45s`)                         |
| `queued`                            | Merged at dispatch finalization or a safe model boundary           | `merged`     | `mergedIntoRunId` points to surviving `Run`                  |
| `queued`                            | `if_idle` turn arrives while session is busy                       | `dropped`    | Reserved delivery mode                                       |
| `dispatched`                        | Worker emits `run_started` (`TxAppend`)                            | `running`    | `startedAt` set                                              |
| `dispatched`                        | Lease expires or reconciliation misses an unstarted session turn   | `queued`     | Same run, next claim raises the epoch                        |
| `dispatched`                        | Lease expires or reconciliation misses an unstarted ticket attempt | `failed`     | `worker_lost`, attempt consumed, ticket retry rules apply    |
| `running`                           | Reconciliation finds that the worker lost the started run          | `failed`     | `worker_lost`                                                |
| `running`                           | Worker emits `run_completed`                                       | `completed`  | `usage` and `resultSummary` persisted                        |
| `running`                           | Worker emits `run_failed` (model/tool error, timeout)              | `failed`     | `error`, `timeout`, `aborted`, or `interrupted`              |
| `running`                           | Execution deadline reached                                         | `failed`     | `timeout`, no automatic retry                                |
| `running`                           | Execution lease expires                                            | `running`    | Suspend new operations, reserve owner pending reconciliation |
| `running`                           | Recovery expires before deadline or enrollment is lost             | `failed`     | `lease_lost`                                                 |
| `queued` / `dispatched` / `running` | Session reset or close                                             | `failed`     | `interrupted`                                                |
| `dispatched` / `running`            | Rebind of a main session away from the holding worker              | `failed`     | `interrupted`. Still-queued inputs move with the session     |
| `queued` / `dispatched` / `running` | Session run aborted via Console or authorized card Stop            | `failed`     | `aborted`                                                    |
| `queued` / `dispatched` / `running` | Ticket cancelled (`POST /api/tickets/:id/cancel`)                  | `failed`     | `cancelled`                                                  |

`completed`, `failed`, `merged`, and `dropped` are terminal; late events on terminal runs are rejected.

## 4. Agent Orchestration Tools and Selection Criterion

Interactive sessions expose four server-backed orchestration tools (withheld from tickets):

- **`schedule_create` / `schedule_list` / `schedule_delete`**: Manage `resume_session` schedules for the **current session** ("wake _this_ conversation later with full transcript and local session directory intact").
- **`ticket_create`**: Creates an independent `Ticket` immediately (when `timing` is omitted) or registers a `create_ticket` `Schedule` (when `timing` is provided), linking `originSessionId` back to the calling session for completion receipts.

**Decision boundary — Context Continuity, Not Timing**:
Whether work runs now or on a schedule does _not_ choose the tool; **context dependency** does. If an agent that has never seen the current conversation can execute the task from a self-contained `objective` + `contextSummary` (such as daily health checks, standalone PR tasks, or batch audits), `ticket_create` is appropriate. If the followup relies on ongoing dialogue history, conversational pronouns, or uncommitted files inside `<dataDir>/sessions/<sessionId>`, `schedule_create` (`resume_session`) is required.
