# Full-Regression Test Catalog

> **Scope**: Owns the list of end-to-end cases that are re-run against a real deployment after large changes, the rules for admitting new cases, and how a run is executed and reported. Behavior under test is owned by the documents in `specs/architecture/` and `specs/features/`; unit and integration tests live next to the code.

## 1. Purpose and Admission Rules

Unit tests with fakes cannot show effects that only appear when the server, a worker, a real model endpoint, the filesystem and (sometimes) an IM channel work together: a prompt prefix that silently stops matching the provider's cache, a message that is never delivered, a tool call left unpaired after a crash. This catalog is the short list of such effects. It is run in full after a large change (new protocol field, runner lifecycle change, prompt assembly change, dependency or runtime upgrade), and by impact area for smaller ones (see [§5](#5-impact-map)).

A case is admitted only if **all** of these hold:

1. **Integration-only**: a unit or integration test with in-memory doubles cannot establish the outcome, because it depends on at least two of: a running server, a worker process, a real model endpoint, real files and processes, a live IM channel.
2. **Costly when broken**: a regression is user-visible, loses data or messages, or silently multiplies cost (for example by invalidating the prompt cache).
3. **Observable pass criterion**: the case states what is looked at (an HTTP response, a run status, a transcript event, a hash of a model request, a message in a chat) and what value passes. "Looks right" is not a criterion.
4. **Not already covered**: no other case checks the same outcome. Extend or merge before adding.
5. **Cheap enough**: one case needs at most a few model turns and minutes of attention. Anything needing a special provider, a large synthetic context, or a human watching is marked as such, or stays out.

Rules for changing the catalog:

- A new case states its owner spec, why a unit test cannot cover it, and its pass criterion in the same change that adds it. A bug found by hand becomes a case only if it meets the rules above; otherwise it becomes a unit test.
- When a unit or integration test comes to cover a case's outcome, the case is removed in the same change.
- Cases are never added for pure logic, a single module's behavior, cosmetic rendering, performance numbers, or anything that works the same with the model replaced by a stub.
- Case IDs are stable and never reused. Retired IDs are simply deleted.

## 2. Run Modes and Environment

Each case carries one mode:

| Mode      | How it is driven                                                                                                              | Use when                                                             |
| --------- | ----------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------- |
| **API**   | Console HTTP API on a non-IM `main` session (`POST /api/sessions`, `POST /api/sessions/:id/turns`) plus the worker processes. | Default. Needs no IM channel and touches no chat.                    |
| **FAULT** | API mode plus deliberate failure: killing a worker or server, or switching the space's bound worker.                          | The case is about recovery, migration, or interruption.              |
| **IM**    | A real message in a real chat on a registered channel, observed in the chat and through the API.                              | The outcome depends on IM semantics: routing, threads, media, cards. |

Environment for a full run:

- One server and **two workers** enrolled for the same space, so migration and failover can be exercised. Workers run as separate processes with separate data directories.
- A real model endpoint with at least one reasoning-capable entry. Mock models are not used: several cases exist because a real provider validates replayed reasoning and caches prefixes.
- For **IM** cases, exactly one consumer per IM application. A second long-connection consumer on the same application splits events and makes results meaningless.
- Observation points: the sessions, runs and events APIs; worker and server logs; the chat itself for IM cases.
- **Request capture** (needed by the context-continuity cases): a pass-through proxy in front of the model endpoint that records, per request, each message's role and a hash of its serialized form plus the system-prompt hash. It never records content or credentials. Two consecutive requests of one session have an _identical prefix of N messages_ when the first N message hashes match.
- Test sessions are closed and temporary changes (provider URL, bound worker) are reverted at the end of a run.

Run results are reported as outcomes (case ID, pass/fail, one line of evidence) in the pull request or a note under `specs/proposals/`, never in this catalog. Evidence contains no real hostnames, chat or user identifiers, credentials, or internal provider names.

## 3. Case Catalog

Each case lists its mode, steps, and pass criterion. "Turn" means one user message and the run it causes.

### 3.1 Context Continuity (owner: [Worker Data Plane](../architecture/worker-data-plane.md), [Prompt and Context](../features/prompt-and-context.md))

| ID   | Mode  | Steps                                                                                                                                                                                                                                                                                                     | Pass criterion                                                                                                                                                                                                                                                               |
| ---- | ----- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| CX-1 | FAULT | Two turns that each call a tool, restart the session's worker, then a third turn. Request capture on.                                                                                                                                                                                                     | The first request after the restart repeats every message of the previous request unchanged, including assistant reasoning, tool results, user-message framing and the system prompt (identical prefix covers all earlier messages).                                         |
| CX-2 | FAULT | Turn on worker A; switch the space's bound worker to B; turn on B; switch back to A; turn on A.                                                                                                                                                                                                           | Each turn completes and the model recalls facts from every earlier turn. On A's second stint the request carries no reasoning from before the move (context rebuilt from the transcript), and every earlier turn's content is present.                                       |
| CX-3 | FAULT | Start a turn whose tool call runs long, kill the worker process with `SIGKILL` mid-tool, restart it, send another turn.                                                                                                                                                                                   | The interrupted run ends `failed` (lease or worker loss). The next turn succeeds with no provider error about unpaired tool calls, and the model reports the earlier operation's outcome as unknown instead of repeating or inventing it.                                    |
| CX-4 | API   | Turn on one model entry; change the space's model to another entry (a reasoning-capable one with a different provider or model name); restart the worker; turn again.                                                                                                                                     | The turn succeeds with no provider validation error about replayed reasoning, and recalls earlier turns.                                                                                                                                                                     |
| CX-5 | API   | Open a new session on a worker that has never run it, with a transcript containing earlier turns (for example via CX-2's worker B).                                                                                                                                                                       | The model recalls the earlier turns from the transcript alone; no error.                                                                                                                                                                                                     |
| CX-6 | API   | _Requires a registry entry with a small context window_ (about `25000` tokens, with `maxTokens` of at least `4000` so the summary has room). State a codeword in the first turn only, grow the session past the compaction threshold with long answers, then restart the worker and ask for the codeword. | Compaction happened before the restart with a real summary (no truncation note in the transcript, no compaction warning in the worker log, a `compaction` entry in the journal), and after the restart the model still gives the codeword, which only the summary can carry. |

### 3.2 Turn Pipeline and Recovery (owner: [Interactive Session](../features/interactive-session.md), [Worker Protocol](../architecture/worker-protocol.md))

| ID   | Mode  | Steps                                                                      | Pass criterion                                                                                                                                               |
| ---- | ----- | -------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| TP-1 | API   | One turn that requires a shell command and a file write, then read-back.   | Run `completed`; transcript has `user_message`, `tool_call`/`tool_result` pairs and `assistant_text` in order; the file exists in the session directory.     |
| TP-2 | API   | While one turn is running, send three more `wait` turns quickly.           | The queued turns run as one merged turn: exactly one surviving run answers all three, the others end `merged` pointing at it; the reply addresses all three. |
| TP-3 | API   | Start a long-running shell command, abort the run through the API.         | Run ends `failed(interrupted)`; the subprocess is gone on the worker host within seconds; the session accepts the next turn.                                 |
| TP-4 | FAULT | Stop the bound worker, send two turns, start the worker again.             | Both turns stay `queued`; after reconnect they are delivered as one merged turn and complete; nothing is lost or answered twice.                             |
| TP-5 | FAULT | Restart the server while a worker is connected and idle, then send a turn. | The worker reconnects and reconciles without manual action; the turn completes.                                                                              |
| TP-6 | FAULT | Restart the server while a run is executing.                               | After reconnect the run is either completed with all its events present, or failed with an explicit reason. No run stays `running` indefinitely.             |

### 3.3 Session Lifecycle and Migration (owner: [Interactive Session](../features/interactive-session.md), [Space and Chat](../features/space-and-chat.md))

| ID   | Mode  | Steps                                                                                                                                                   | Pass criterion                                                                                                                                                     |
| ---- | ----- | ------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| SL-1 | FAULT | Rebind the space while a `main` session's run is executing.                                                                                             | The run ends `failed(interrupted)`; a migration `system_note` is appended; the next turn runs on the new worker and the old worker's session directory is removed. |
| SL-2 | IM    | With a `thread` session in a bound group, rebind the space, then send in the thread.                                                                    | The thread session stays on its original worker and keeps its local files.                                                                                         |
| SL-3 | IM    | Send `@bot /new` in a `main` window after a conversation with a created file (do not ask the agent to remember anything: space memory outlives `/new`). | A fresh session answers without the earlier context; the old transcript remains readable in the Console.                                                           |

### 3.4 Tools, Memory, Isolation (owner: [Worker Data Plane](../architecture/worker-data-plane.md), [Space Memory](../features/memory.md))

| ID   | Mode | Steps                                                                                                                                                        | Pass criterion                                                                                                                                                                                                                                                                            |
| ---- | ---- | ------------------------------------------------------------------------------------------------------------------------------------------------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| TL-1 | API  | Ask the agent to run a command that prints more than 64 KiB.                                                                                                 | The model sees a head/tail preview with a local artifact path; the artifact (mode `0600`) holds the tool's full serialized result, which can be smaller than the raw stdout because the shell tool already truncates its own output; the transcript event stays within its payload bound. |
| TL-2 | API  | Ask the agent to print its environment filtered for `MEEPO_`.                                                                                                | Nothing is printed: shell and MCP subprocesses do not inherit worker configuration or secrets.                                                                                                                                                                                            |
| TL-3 | API  | In a directory that is a project root (contains `.git` and an `AGENTS.md` with a unique marker), make the agent read two files under it with separate calls. | The instructions block is appended to the first tool result only; the second touch does not repeat it; the model follows the marker.                                                                                                                                                      |
| TL-4 | API  | Write a memory entry in one session; open a second session in the same space, ask about it; restart the worker; open a third.                                | The second session finds the entry by search; the third session's Memory Map and its version are identical to the second's and list the entry's directory; the two system prompts differ only in per-session lines (creation time, working directory).                                    |

### 3.5 Scheduling and Tickets (owner: [Triggers and Scheduling](../features/triggers-and-scheduling.md), [Ticket Pipeline](../features/ticket-pipeline.md))

| ID   | Mode | Steps                                                                        | Pass criterion                                                                                                                          |
| ---- | ---- | ---------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------- |
| SC-1 | API  | Ask the agent to schedule a one-shot wakeup a minute ahead; wait.            | At the due time a turn starts in the same session, with the schedule as its source, and the agent acts on it; the schedule is consumed. |
| SC-2 | API  | Ask the agent to create a ticket with a small objective.                     | The ticket is claimed by a worker, runs in a fresh directory, completes, and a receipt appears in the originating session.              |
| SC-3 | API  | Create a ticket with a long-running objective and cancel it through the API. | Ticket ends `cancelled`, its run is fenced, and the worker process stops executing.                                                     |

### 3.6 IM Channel (owner: [Interactive Session](../features/interactive-session.md); IM mode only)

Run these only when a change touches the IM adapter, routing, media, or card rendering, or before a release.

| ID    | Steps                                                                                                                                                                                             | Pass criterion                                                                                                                                                                             |
| ----- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| IM-1  | In a bound group, `@bot` a question in the main stream.                                                                                                                                           | A thread opens with a streaming card that settles into a final answer; a Meepo session exists for the thread.                                                                              |
| IM-2  | In that thread, send a follow-up without `@bot`.                                                                                                                                                  | The bot answers in the thread; the prompt carries no quoted root message.                                                                                                                  |
| IM-3  | In the main stream, send a message without `@bot`, then one that `@`s someone else.                                                                                                               | No run is created for either.                                                                                                                                                              |
| IM-4  | Send a rich-text (`post`) message containing an `@bot` mention and markdown.                                                                                                                      | It is answered; the content reaches the model intact.                                                                                                                                      |
| IM-5  | Send an image and ask what it shows (vision-capable entry), then the same on a text-only entry.                                                                                                   | First: the answer describes the image. Second: the user gets the documented unsupported-image note, no error.                                                                              |
| IM-6  | Ask for a very long answer.                                                                                                                                                                       | The answer is split over several cards with continuous numbering and unbroken code fences.                                                                                                 |
| IM-7  | During a run, trigger the stop action (button or abort API).                                                                                                                                      | The card shows the stopped state, not a failure; the run ends interrupted.                                                                                                                 |
| IM-8  | Restart the server with a thread active, then post in the thread.                                                                                                                                 | The thread is re-adopted and answered without a new `@bot`.                                                                                                                                |
| IM-9  | Reply with `@bot` in the group main stream a second time after other people chatted in between.                                                                                                   | The new turn's context includes the main-stream messages posted since the previous turn, attributed to their speakers.                                                                     |
| IM-10 | Have session A call `ImSend` with `targetChatId` set to another bound group whose main-stream session B is engaged, posting a codeword; then ask B "what did the bot post earlier" without tools. | The notification appears in chat; B's transcript records the bot message before the question; B has no new run before the question; B answers the codeword.                                |
| IM-11 | Send an `ImSend` message to a bound group that has no session in its main stream, then `@bot` there to open a fresh session and ask for the codeword.                                             | The fresh session's context contains the notification, attributed to the bot; it answers the codeword.                                                                                     |
| IM-12 | Call `ImSend` targeting an unbound group, or have a ticket call `ImSend` targeting a chat other than its origin session.                                                                          | The call fails with a validation error; nothing is posted to chat and no transcript entry is recorded.                                                                                     |
| IM-13 | In an engaged thread, have another app's bot post a plain-text message containing a codeword, then ask the agent about it without tools.                                                          | The agent answers the codeword; the message is attributed to a bot and no run started when it was posted.                                                                                  |
| IM-14 | Have another app's bot post a card (any streaming reply) in an engaged thread, then ask the agent what the bot posted.                                                                            | The agent knows a bot posted a card but does not invent its content.                                                                                                                       |
| IM-15 | In an engaged thread, ask the agent to ask you which of two environments to use (single choice), then click one option.                                                                           | A card with one button per option appears and the agent's turn ends; after the click the card is read-only and names you, and the agent continues with the chosen option as the next turn. |
| IM-16 | Ask for a question that allows several options and free text; select two options, add text, and submit.                                                                                           | The form is accepted and the next turn contains both options and the text; the card settles.                                                                                               |
| IM-17 | While a question is open, type an answer in the thread instead of clicking; then click an option on the old card.                                                                                 | The typed message starts the turn; the card turns read-only as no longer valid; the click gets the "no longer valid" toast and starts no further turn.                                     |
| IM-18 | Ask a question with a short `timeoutMinutes` and leave it unanswered; click afterwards.                                                                                                           | The card turns to timed-out; the agent is woken with a timeout note and says how it proceeds; the click gets the timed-out toast and starts no turn.                                       |
| IM-19 | Have two people click different options on one card at nearly the same time.                                                                                                                      | Exactly one turn starts, with the first valid answer; the other person gets the "already answered" toast.                                                                                  |
| IM-20 | Restart the server with a question open, then click; separately, restart with a short-lived question and let it pass.                                                                             | The click is accepted after the restart; an expired question is still settled and its agent woken.                                                                                         |

## 4. Executing a Run

1. Deploy the change under test to the environment in [§2](#2-run-modes-and-environment) and start both workers fresh.
2. Select cases by [§5](#5-impact-map) (all cases for a large change).
3. For each case, open a new session, follow the steps, check the criterion at the stated observation point, and close the session.
4. A failing case is not retried until its cause is understood; flaky results are reported as such. A failure is either fixed in the change under test or recorded as an accepted limitation in the owning spec's `Current Implementation Notes`.
5. Revert temporary configuration, then report outcomes as described in [§2](#2-run-modes-and-environment).

## 5. Impact Map

| Change touches                                                            | Run                          |
| ------------------------------------------------------------------------- | ---------------------------- |
| Runner lifecycle, journal, history rehydration, compaction, model factory | 3.1, TP-1, TP-2              |
| System prompt assembly, memory map, turn framing                          | 3.1 (CX-1, CX-5), TL-3, TL-4 |
| `/ws/worker` protocol, leases, reconciliation, dispatch queue             | 3.2, CX-3                    |
| Rebind, session close, `/new`, worker binding                             | 3.3, CX-2                    |
| Local tools, output bounding, subprocess environment, MCP                 | 3.4, TP-3                    |
| Scheduler, tickets, receipts                                              | 3.5                          |
| IM adapter, routing, media, cards                                         | 3.6 plus SL-3                |
| Structured questions (`AskUserQuestion`, `question.ask`, card callbacks)  | IM-15 to IM-20               |
| Runtime, dependency, or database migration changes                        | Everything                   |

## 6. Current Implementation Notes

- Runs are executed by hand or by a coding agent against a development deployment; there is no automated harness yet. The request-capture proxy is a throwaway script, not part of the repository.
- CX-6 needs a registry entry with a small context window; until one is routinely available, it is run only for changes to compaction.
