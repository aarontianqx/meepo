# Session Subagents

> **Scope**: Defines delegation within an interactive session, including role boundaries, instruction ordering, execution limits and recovery. [Ticket Pipeline](ticket-pipeline.md) owns independent jobs. [Worker Data Plane](../architecture/worker-data-plane.md) owns shared context budgeting and file handling.

## 1. Ownership and lifetime

A parent delegates substantial independent work when it can verify the results before replying. Prefer direct tools for small lookups unless the user asks for delegation. Each child pays its own model and tool costs. Only the parent owns a server Run, lease, Slot, conversation and final chat delivery. A child runs on the same Worker, sees the same directory and inherits the dispatched model, endpoint, reasoning policy and applicable instructions. It starts a separate conversation containing the assignment and explicitly provided materials. Parent history, reasoning and sibling journals stay separate. Each child discovers project instructions independently.

A collaborator is identified by a Worker-generated UUID within the session's current local generation. Its lifecycle is `queued → running → idle`. New instructions can reactivate it. A failed, interrupted, cancelled or timed-out execution records an outcome and releases the collaborator for later instructions when the journal is usable. Explicit close is final. No collaborator runs while idle. A [Ticket](ticket-pipeline.md) is appropriate when execution must continue independently, start later or run elsewhere.

## 2. Collaboration tools

| Tool           | Input                                                                                                                                                                        | Result                                                                                                                                                                  |
| -------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `spawn_agent`  | `task`, public `activity` category and optional `profile` (default `general`), `web` (default `off`)                                                                         | An immediate receipt with `agentId`, `profile`, `web`, `state` and `targetSeq: 1`. Include necessary materials in the task.                                             |
| `send_message` | `agentId`, `message`                                                                                                                                                         | A receipt with the new sequence. A running agent receives the message after a complete tool group. An idle one resumes under the current Run.                           |
| `list_agents`  | Optional positive `page` starting at 1                                                                                                                                       | Ten active or idle records per page, ordered by id, with an assignment excerpt, latest target, state, result if available and `hasMore`.                                |
| `wait_agent`   | `targets` of 1–32 distinct `{agentId,targetSeq}` pairs with optional `offset` per pair, optional `mode` (`all` by default or `any`) and `timeoutSeconds` (0–600, default 60) | `{items,waitTimedOut}`. Zero polls. Expiry preserves ongoing work. Each item identifies the target and available progress, including failures.                          |
| `close_agent`  | `agentId`                                                                                                                                                                    | Cancel, drain, release active state and retain reports and the local journal and return `closed`. Repeated close returns the same state. Existing shared files survive. |

Each nonblank instruction is at most 32 KiB. Instructions are numbered from 1 in acceptance order. An answer covers only the messages consumed before that model request. A message received during an answer remains due. On failure the outstanding range gets an explicit outcome. A later successful request cannot overwrite that outcome. One wait can cover different sequences of the same collaborator. Duplicate pairs are invalid. Waiting repeatedly for the same target returns its original covering result. Multiple different agents may be operated on in parallel. Calls touching the same agent in a single parallel step are rejected together to avoid ambiguous ordering.

### Reading a report

An item identifies `agentId`, `targetSeq`, current `state`, `profile`, effective `web` and `completedThrough`. An available `result` contains:

- `through` is the last instruction consumed by that answer. Always select the earliest result covering the requested sequence.
- `status` is the execution result (`completed`, `failed`, `interrupted`, `timeout` or `cancelled`). A normal return can still report missing prerequisites. The child's explicit first line `OUTCOME done`, `OUTCOME partial` or `OUTCOME blocked` becomes `outcome` and is removed from the report body. Missing or invalid declarations and execution errors yield `unknown`. The parent verifies the evidence independently.
- `summary` is a UTF-8 slice of the final report or failure notice. `offset` defaults to zero. `totalBytes` measures the complete body. Only a truncated result has `truncated: true` and `nextOffset`, the first unread byte. Pass that byte with the same target to continue. An invalid byte boundary, offset beyond the end or missing report produces a per-item `error`. Unknown, unavailable and closed targets never wait for a future answer.

`list_agents` returns at most 512 bytes of each answer. `wait_agent` returns up to 24 KiB per target and 48 KiB per serialized collection, including JSON escaping. Shorten the largest excerpts at character boundaries, preserve every status and recompute each cursor. These limits allow multiple reports to fit in a single model step while bounding large fan-outs. Reads are repeatable after close under the original session generation and compatible permissions. A complete report survives independently of the model's reasoning and tool history. Parent models receive the results of list and wait locally. The canonical tool result carries a placeholder. No report reader exposes private journals.

## 3. Roles and shared files

| Profile   | Local capabilities and assignment                                                                               |
| --------- | --------------------------------------------------------------------------------------------------------------- |
| `general` | Read, edit, write and execute commands. Inherit only extra extensions explicitly delegated by the Worker owner. |
| `explore` | Investigate code and evidence using file readers and Bash, including read-only Git inspection.                  |
| `plan`    | Inspect the same sources and propose an actionable plan.                                                        |

Every role can read assigned absolute paths outside the starting directory, load skills and continue truncated instructions. All participate in the same project instruction discovery. Explore and Plan exclude native edit and write tools. Their instructions limit shell use to read-only inspection and prohibit tests, builds, installs, changing revisions and other side effects. Shell commands run as the Worker account. Use an isolated account or container when enforcement is required.

The child keeps the same web policy through follow-ups. `off` omits `web_search` and `fetch_url`. Use `inherit` only when public research is necessary. It exposes only the corresponding tools available to the parent. This is a tool grant. Network enforcement belongs to the Worker environment. Use only the granted web tools for public research. Never substitute shell commands or extensions. Include the actual URLs read in the handoff. If the requested source is unavailable, mark substitute evidence as partial and explain the gap. Report missing local inputs to the parent. Do not publish private identifiers or search for inaccessible resources online.

No child can delegate, send IM messages, modify memory, schedule work or create tickets through native tools.

_Rationale:_ A shared directory preserves uncommitted edits, dependencies and build caches. Assign separate write scopes. Native edits and writes share per-path locks. Each participant keeps its own content baseline within an execution. Read existing files before changing them. Creation races, stale overwrites and deletion after a read require a fresh check. Shell commands and external processes bypass this coordination. The parent owns integration tests. Cancellation cannot undo writes.

## 4. Admission, accounting and recovery

- The Worker shares 10 child execution permits across sessions by default. Zero disables delegation. The waiting queue holds 256 executions with at most 64 outstanding messages per active collaborator. Queue saturation returns a busy error. Each permit covers execution and cleanup. A two-hour wall-clock limit starts on admission. Parent cancellation and earlier deadlines take precedence.
- Model streams, including summaries, share a separate pool defaulting to the Worker's Slot count. The model queue holds 2,048 requests. Both pools rotate among waiting parent Runs, FIFO within a Run. Waiting for a child, executing tools and backing off release model capacity. This allows a single-Slot, single-stream Worker to make progress.
- Child actions use the [parent event barrier](../architecture/worker-protocol.md). Child measurements contribute once to Run usage. Only bounded collaboration results flow into parent context. The Console groups child status by execution. Feishu uses [public progress](interactive-session.md#generic-streaming-semantics) and the parent answer.
- Parent completion, stop or failure cancels queued and running work and waits for cleanup before releasing the Slot. The Worker saves role, assignment, sequence progress, results and a private local journal per collaborator. A restart marks unresolved instructions interrupted. It never automatically repeats side effects. Recheck files and earlier effects before resuming. Changed model identity or effective declarations block incompatible recovery. Missing or invalid journals require a fresh collaborator.
- Session close, reset or migration invalidates the old local generation. Only the server's canonical parent history can move between Workers. A short disconnect uses normal Run reconciliation and acknowledged event replay.
