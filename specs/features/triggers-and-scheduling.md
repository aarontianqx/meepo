# Feature: Triggers and Scheduling

> **Scope**: How conversations and independent tasks run now, later or repeatedly, how the server handles busy targets and how results reach users.

Each firing inherits the task author’s [group retrieval authority](session-retrieval.md), subject to current grants. A resumed Session cannot lend its last speaker’s identity to a timer.

## 1. The Unified Execution Model

Meepo models all deferred, recurring, interactive, and asynchronous work with five orthogonal nouns:

```text
Schedule (when) ──fires──► Ticket (independent work) | Turn (in-session work) ──executed as──► Run (attempt)
```

| Entity       | Question Answered              | Responsibility                                                                                                                           |
| ------------ | ------------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------- |
| **Schedule** | _When_ is work produced?       | Durable server timer pairing `timing` (`at`, `interval` or `cron`) with `action` (`create_ticket`, `resume_session` or `resume_window`). |
| **Ticket**   | _What_ independent work?       | Self-contained objective executed in a fresh workspace on any eligible worker; retryable up to 3 attempts.                               |
| **Turn**     | _What_ in-session work?        | One continuation (`turnRef = {sessionId, sourceId}`) of an existing Session on its pinned worker.                                        |
| **Session**  | _In which_ persistent context? | Window-bound conversation container (`main` or `thread`) owning the canonical event transcript.                                          |
| **Run**      | _Who_ ran it, to _what_ end?   | Single execution attempt of a Ticket or Turn, owning lease, sequenced events, usage, and settlement.                                     |

_Rationale: Unifying reminders, cron wakeups, interactive chat turns, and async tickets under `Schedule → Ticket | Turn → Run` eliminates parallel job schedulers and ensures lease fencing, usage accounting, and event deduplication work identically across every trigger._

## 2. Timing, ownership and execution

The server evaluates active rules once per second. A due instant is the intended time. Worker availability and the duration of execution and delivery determine when an answer arrives. There is no deliberate offset or age-based expiration.

| Timing     | Meaning                                                                                                                                                                                                    |
| ---------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `at`       | Future Unix milliseconds. After downtime an overdue one-shot is processed once.                                                                                                                            |
| `interval` | At least 60 whole seconds. Count periods from creation, a timing change or resume. Advance by whole periods to avoid drift.                                                                                |
| `cron`     | Five fields (minute, hour, day of month, month, weekday) in an IANA zone. Default to the Space zone at creation. A nonexistent local time shifts forward across the gap. A repeated local time fires once. |

A rule is active, paused, done or deleted. A pause suppresses future triggers. Resume starts from the current time without replaying paused occurrences. An expired one-shot needs a new time. Editing only the instructions or policy preserves the timing cursor. Editing the task text assigns future retrieval authority to the editor, subject to current permissions. Pausing, editing or deleting leaves existing work untouched.

### Ownership and lifetime

- Keep the initiating Session, execution destination and delegating identity separate. A personal rule carries its IM principal for future work. A team rule carries no personal delegation. Scope and management authority come from the Run. A caller cannot choose a different owner by supplying a Session ID.
- `resume_window` resolves the live Session atomically at firing time. A reset preserves the rule and the next firing can open a fresh Session. Use a self-contained instruction because previous context may be unavailable. An unavailable destination pauses the rule. Restoring an archived Window leaves rules paused.
- `resume_session` queues a system Turn with the instruction and schedule ID in the existing context. Closing that Session, including a reset that closes it, cancels active and paused follow-ups. At most 50 active or paused rules may be owned by or target a given Session for a follow-up, counting each rule once.
- `create_ticket` produces a fresh independent Ticket on every accepted trigger. It preserves optional context, worker tags and result destination. Closing the originating Session leaves the rule running under its existing delegation. A receipt for a closed Session is recorded there without waking it.
- The creator is the authenticated Console user or the author of the initiating Run's first user message, falling back to `agent`. The owner, human attribution, execution context and result destination serve different purposes.

A Space manager can transfer an active or paused personal rule to the team once. Retain creator attribution and record the actor and time. Clear personal tool and retrieval authority for future firings only. For a follow-up create a fresh internal Window with the instruction and optional handover summary. Do not copy the transcript. An independent rule keeps producing Tickets, with a supplied summary replacing the previous context. An optional report Window must belong to a group or to the original delegating person. A follow-up receives the reporting instruction for explicit publication. A Ticket uses the selected Session as the receipt destination. With no selection there is no automatic report to the original conversation.

### Busy targets and atomic decisions

A busy conversation has queued, dispatched or running work. An independent rule is busy while one of its own Tickets is pending, claimed or running. Tickets from one rule execute serially. Other rules can proceed independently.

| `busyPolicy` | Decision                                                                                                                              |
| ------------ | ------------------------------------------------------------------------------------------------------------------------------------- |
| `wait`       | Enqueue each decision, including when busy. Default for one-shots.                                                                    |
| `if_idle`    | Skip this occurrence when busy. A skipped one-shot is consumed.                                                                       |
| `coalesce`   | Keep at most one pending wakeup or pending Ticket for this rule in addition to work already in progress. Default for recurring rules. |

Missed instants after downtime collapse into one decision with `coalescedCount` capped at 10,000. Recurring rules may specify an inclusive `endAt` and a lifetime `maxFires`. Each decision counts once, including a busy skip or merge. When both limits exist the first to bind ends the rule. Omit both for indefinite repetition.

Each decision compares the revision and fire cursor with the observed rule, checks busy state, records the intended and actual timestamps and outcome, advances the cursor and revision, and creates any work with its authority in a single transaction. A stale decision produces no work. A scheduling decision never interrupts a running Turn.

### Reporting

`notification` defaults to `always`. For `when_needed`, describe the condition in the instruction or objective. The model can call `finish_silently({summary})` alone with a nonblank summary of at most 500 characters. A successful call completes the check without another model request. A mixed batch executes no calls. A malformed call is a tool error. An ordinary answer uses normal delivery. Report problems normally.

The server records the policy on the emitted work. Conditional IM delivery waits for settlement so even a slow silent check produces no placeholder. Silent completion keeps the result in the execution record and suppresses the chat answer or Ticket wakeup. The server rejects silent completion outside an eligible check. Explicit messages sent separately by a tool are independent of automatic reporting.

## 3. Run State Machine

A session turn has a queued `Run` before dispatch. Each ticket attempt receives a new `Run` when claimed.

| From                                | Event / Transition                                                 | To           | `terminalReason` & Notes                                     |
| ----------------------------------- | ------------------------------------------------------------------ | ------------ | ------------------------------------------------------------ |
| `queued`                            | Claimed by its worker and sent as `run.dispatch`                   | `dispatched` | `leaseExpiresAt` armed (`now + 45s`)                         |
| `queued`                            | Merged at dispatch finalization or a safe model boundary           | `merged`     | `mergedIntoRunId` points to surviving `Run`                  |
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

Scheduled instructions and ticket objectives can declare [Space note dependencies](memory.md#explicit-references) using `@memory(path)`. Capture paths at fire time, then resolve current versions when the Worker prepares the task. Edits to a rule affect future fires.

## 4. Choosing an agent tool

| Execution context                                  | Now                                                          | Once later or recurring                       |
| -------------------------------------------------- | ------------------------------------------------------------ | --------------------------------------------- |
| This conversation, history and working directory   | Act directly. A subagent can help within the turn.           | `schedule_followup({instruction, timing})`    |
| Independent objective, fresh context and directory | `create_background_task({objective, timing: {kind: "now"}})` | `create_background_task({objective, timing})` |

Only Session runs have orchestration tools. Independent work accepts optional `contextSummary` and `requiredTags`. Immediate creation returns a Ticket ID and status. Future work returns a schedule ID. Only the latter is managed through scheduling tools.

Both creation tools accept `timing` of `{kind:"after",seconds}` (positive delay resolved by the server), `{kind:"at",at}` (future ISO 8601 with offset), `{kind:"interval",seconds}` or `{kind:"cron",expression,timezone?}`. For `after` and `at` the tools report the effective lifetime limit of one more trigger. An explicit `maxFires` must agree with it. Supply `busyPolicy`, `notification` and recurring limits at the top level. Model-facing `endAt` is ISO 8601 with offset. Results include local times alongside epoch fields.

Use `schedule_followup` with `scope: "session"` (default) or `"window"` to select lifetime. `schedule_list` defaults to manageable current rules. `mine` finds the authenticated IM principal's personal rules across conversations. `team` lists team rules for verified Space owners and operators. Local Session follow-ups stay manageable in their conversation. Internal automation may manage its own team rules. The Console manages all rules but must transfer a personal rule before rewriting its instruction. Use `schedule_pause`, `schedule_resume`, `schedule_delete` or `schedule_update` with `scheduleId`. An update replaces only supplied fields. `instruction` updates the prompt or objective. Set `endAt` to an empty string or `maxFires` to zero to remove that limit. An ordinary update cannot change the destination or execution type. Deleting a rule never cancels already materialized Tickets.
