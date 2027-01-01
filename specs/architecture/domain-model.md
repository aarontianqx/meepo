# Domain Model

> **Scope**: Defines the canonical, implementation-independent logical schemas, field constraints, uniqueness invariants, and retention lifecycles for all persistent and cross-plane domain entities in Meepo. Behavioral state machines live in `specs/features/`.

## 1. Entity Ownership Overview

```text
Global Scope (Admin-Managed)
  ├── ModelRegistry (Provider[] ──1:N──► ModelEntry[])
  └── ChannelRegistry (Channel[] ──N:1──► Space)

Space Scope (Tenant-Isolated)
  ├── Space
  ├── SpaceMember[]          unique (spaceId, userId)
  ├── WorkerEnrollmentToken[] ──M:N──► Space, 1:1 bound to WorkerNode
  ├── WebhookCredential       1:1 per Space + WebhookRequestRecord[] (30d dedup)
  ├── MemoryEntry[]          unique (spaceId, path), tombstone-backed revisions
  ├── Session[]              unique active (spaceId, channelId, chatId, threadId)
  │     ├── SessionEvent[] ordered by (sessionId, seq)
  │     └── CompactionCache[] keyed by (sessionId, coversThroughSeq)
  ├── Ticket[]               1:N attempts ──► Run[] + TicketReceipt[]
  ├── BotPost[]              keyed by idempotencyKey; undelivered ones await a session in their window
  ├── Question[]             at most one open per Session; resolved by one conditional update
  └── Schedule[]             fires ──► ScheduleFire[] ──► Ticket | Turn (Run)
```

All timestamps are Unix epoch milliseconds in UTC (`integer`). Identifiers (`id`) are opaque strings (UUIDv4 for server-created entities unless noted).

## 2. Identity, Spaces, and Registries

### Managed tool accounts

- An external identity has a unique `(issuer, subject)`, opaque human principal, proof source, verification time, disabled flag and unique generation. Source applications scope platform identifiers. Separate applications may refer to the same principal through trusted provisioning or confirmation of both identities. A delegation snapshots its identity generation independently of Space membership and grant IDs.

- Each (Space, provider) policy has four booleans, `enabled`, `allowShared`, `automationOnly` (default true) and `allowExec`. Absent policies grant nothing.
- A Connection stores an owner (human principal or shared Space), provider, verified account ID, display label, encrypted credentials and revision. The Connection ID identifies a credential instance. Multiple instances can refer to the same verified account.
- One grant per Space, owner and provider records a grant ID, nullable Connection ID and a custom execution flag. A null selection preserves revocation. Running work pins a grant ID per provider until the Run ends. See [Tool accounts](../features/tool-identity.md) for lifetime and selection.

### UserIdentity (Transient Context)

Meepo stores no user account table. Every authenticated HTTP request resolves a transient `UserIdentity`:

| Field         | Type      | Constraints & Semantics                                                  |
| ------------- | --------- | ------------------------------------------------------------------------ |
| `userId`      | `string`  | Non-empty stable principal identifier from Authenticator.                |
| `displayName` | `string`  | Human-readable label attributed on console notes.                        |
| `generation`  | `string`  | Federated login generation checked against the active external identity. |
| `expires`     | `integer` | Federated proof expiry in milliseconds.                                  |

### Space & SpaceMember

A **Space** is the sovereign unit of isolation:

| Field           | Type             | Constraints & Semantics                                                                                                                                                                                                                                          |
| --------------- | ---------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `id`            | `string`         | Primary key.                                                                                                                                                                                                                                                     |
| `name`          | `string`         | Required, non-empty trimmed display name.                                                                                                                                                                                                                        |
| `description`   | `string?`        | Optional summary injected into space identity prompts.                                                                                                                                                                                                           |
| `instructions`  | `string?`        | Trimmed Space instructions. A blank value clears them. Changes reach the next Run.                                                                                                                                                                               |
| `timezone`      | `string`         | Valid IANA timezone (defaults to `'UTC'`); default for cron schedules in this space, and the timezone in which new sessions show times to the agent. Each session copies it at creation; later changes do not affect existing sessions.                          |
| `boundWorkerId` | `string?`        | Enrolled worker hosting this space's `main` sessions. Auto-set when the first enrolled worker registers.                                                                                                                                                         |
| `requiredTags`  | `string[]`       | Worker capability tags required for placement in this space (defaults to `[]`).                                                                                                                                                                                  |
| `model`         | `SpaceModelRef?` | `{ modelId?: string, thinkingLevel?: 'low' \| 'high' \| 'max' }`, with at least one field set. A missing `modelId` follows the registry default model; `thinkingLevel` applies to whichever model is in effect. Falls back to the server default model if unset. |
| `boundChatIds`  | `string[]`       | Read-only projection aggregating `boundChatIds` across the space's Channels.                                                                                                                                                                                     |
| `createdAt`     | `integer`        | Creation timestamp.                                                                                                                                                                                                                                              |
| `updatedAt`     | `integer`        | Last metadata mutation timestamp.                                                                                                                                                                                                                                |

**SpaceMember** (`unique (spaceId, userId)`):

- Fields: `spaceId`, `userId`, `role` (`'owner' | 'operator' | 'member'`), `createdAt`.
- Every space has at least one `owner` (designated at creation, defaulting to the administrator who created it). Removing the sole owner is forbidden; ownership changes via atomic ownership transfer to an operator. A membership has an internal lifetime identifier that changes on recreation or role change. A separate suspension keyed by Space and principal blocks admission even without a membership row. Restoring access deletes only that suspension.

### Retrieval records

- **IM identity**: stable id, Channel, provider sender id, latest display name, optional member id and link generation. A sender is unique within a Channel application. A member may have multiple identities. Replacing the application or moving it to another Space removes its identities. Removing a member clears all related links.
- **Source**: unique generation per Channel and bound group, or one private source per application. A **visible message** has a monotonic id, source, Session, unique external key within source (inbound message id or reply Run id), optional human speaker and private recipient, chat label, author label, body, timestamp and recording-time flag. The recipient identifies the sole direct-chat audience.
- **Authority**: subject id (Run, Ticket or Schedule), Space, origin kind, applicable source, person, link, membership and credential grant generations, optional publication request and per-Run usage. The record captures an upper bound even if the related grant is later deleted. Service grants rotate independently of membership.
- **Share offer card**: A settled RunCard can retain a confirmation control, the card entity id, latest reserved sequence and optional retry state `{attempts, nextAt}`. No retry state means the first edit is pending when consent is consumed or expires. A null next time means attempts are exhausted. The authority record remains the source of consent.
- **Retrieval reference**: opaque id, running Run id, kind (session, hit or cursor) and bound value. References expire when the Run leaves running state. [Session Retrieval](../features/session-retrieval.md) defines visibility, cleanup and paging.

### Channel (ChannelRegistry)

Each **Channel** represents one IM bot application in a single Space. The pair `(spaceId, type)` is unique. Updating credentials preserves the Channel ID. A different app ID changes the upstream identity and invalidates sender links and history sources. A secret rotation for the same app preserves them.

| Field            | Type       | Constraints & Semantics                                                              |
| ---------------- | ---------- | ------------------------------------------------------------------------------------ |
| `id`             | `string`   | Primary key.                                                                         |
| `type`           | `'feishu'` | Discriminator reserved for future IM adapters (`slack`, `telegram`, `discord`).      |
| `name`           | `string`   | Required human-readable label for admin management.                                  |
| `appId`          | `string`   | Globally unique bot application ID (`unique (appId)`).                               |
| `appSecret`      | `string`   | Encrypted at rest (AES-256-GCM); omitted from all API read/list projections.         |
| `spaceId`        | `string`   | Foreign reference to an existing `Space`.                                            |
| `allowedOpenIds` | `string[]` | Private-chat sender allowlist; empty (`[]`) admits any user able to message the bot. |
| `boundChatIds`   | `string[]` | Authoritative set of group `chat_id`s routed to `spaceId` through this channel.      |
| `updatedAt`      | `integer`  | Last update timestamp.                                                               |

### ModelRegistry, Provider & ModelEntry

Global catalog of upstream model services and the models they host. Providers and model entries are stored as rows; each Space provider key is encrypted separately and authenticated against both IDs, so a ciphertext copied into another row does not open.

- `ModelRegistry`: `{ providers: Provider[], entries: ModelEntry[], defaultModelId?: string }`. Three deletions are rejected with conflict: the active `defaultModelId` entry while other models exist (until another default is selected; the last remaining model may be deleted and leaves no default), any model a Space explicitly selects through `Space.model.modelId`, and any provider that still has models. Deleting an unknown model is not found. A Space without an explicit model follows `defaultModelId`. The first model ever registered becomes the default (and so does the next one after the last was deleted); afterwards only `isDefault: true` on a write moves it.
- `Provider`:
  - `id` (`string`, primary key), `name` (`string`, unique, display only), `baseUrl` (`http:` or `https:` URL).
  - `kind` (`'openai' | 'openai_resp' | 'anthropic' | 'gemini'`): The wire-protocol family of the endpoint (OpenAI Chat Completions, OpenAI Responses, Anthropic Messages, Gemini), sent to workers with every dispatch. It is not a label: it selects the request and streaming format and how reasoning state is replayed, so changing it changes request behavior.
- **Space provider key** (`spaceId`, `providerId`, `apiKey`). Encrypted at rest with AES-256-GCM. Only the Space owner can read the presence flag or replace or remove the key. The plaintext only travels in dispatch to a trusted Worker. A default model requires the same Space-local key as an explicit selection.
- `ModelEntry`:
  - `id` (`string`, primary key): The stable reference used by `Space.model.modelId`.
  - `providerId` (`string`): The owning `Provider`; `model` (`string`, upstream model identifier).
  - Capabilities, all required and authoritative once stored: `contextWindow` (integer tokens, at least `4096`: the worker compacts in chunks of a quarter of the window and a chunk needs 1,024 bytes), `maxTokens` (positive integer, below `contextWindow`), `reasoningEfforts` (unique subset of `'low' | 'high' | 'max'`; empty means a non-reasoning model), `defaultEffort` (required exactly when `reasoningEfforts` is non-empty, and one of them), and `imageInput` (`boolean`: whether the model accepts image content).
  - A new entry that omits capabilities is filled from a name-based suggestion (`kimi-k*`: `1,048,576` / `128,000` / low, high, max / default `max` / images; `gpt-5.6*`: `1,050,000` / `128,000` / low, high, max / default `high` / images; anything else: `128,000` / `16,384` / non-reasoning / no images). The suggestion applies only when an entry is written; it is never consulted at run time, and an edit that omits a field keeps the stored value.

Resolving a model id yields the `ModelConfig` sent to workers: the provider's `kind` and `baseUrl`, the Space's `apiKey` for this provider, plus the entry's `model`, `imageInput` and capabilities. The Space's `thinkingLevel` is carried only when the entry's `reasoningEfforts` contains it.

_Rationale: Credentials change with the upstream service and models change with its catalog, so keys live once per Space and provider (rotation touches one record and models never carry secrets) while `ModelEntry.id` stays the Space-facing key. `kind` is stored apart from the display `name` because renaming a provider must never alter request behavior. Capabilities are stored data rather than a worker-side lookup by model name so that a new or private model is correct the moment it is registered, with no worker release and no silent guess about an unknown name._

## 3. Workers, Enrollment, and Webhooks

### WorkerNode

| Field                                  | Type                              | Constraints & Semantics                                                                                                                                                                                                                                                                                                                                                                         |
| -------------------------------------- | --------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `id`                                   | `string`                          | Worker-generated UUID persisted locally on first boot.                                                                                                                                                                                                                                                                                                                                          |
| `spaceIds`                             | `string[]`                        | Visible subset of spaces covered by the active enrollment.                                                                                                                                                                                                                                                                                                                                      |
| `hostname`                             | `string`                          | Host label reported at registration.                                                                                                                                                                                                                                                                                                                                                            |
| `tags`                                 | `string[]`                        | Capability/environment labels (e.g. `['linux', 'gpu']`) matched against `requiredTags`.                                                                                                                                                                                                                                                                                                         |
| `maxSlots`                             | `integer`                         | Maximum concurrent runs (`1–128`).                                                                                                                                                                                                                                                                                                                                                              |
| `activeSlots`                          | `integer`                         | Runs the worker holds (`0..maxSlots`), reported by its heartbeats.                                                                                                                                                                                                                                                                                                                              |
| `status`                               | `'online' \| 'busy' \| 'offline'` | `'busy'` when online with `activeSlots >= maxSlots`; `'offline'` on build mismatch, missing ready connection or heartbeat silence beyond three intervals.                                                                                                                                                                                                                                       |
| `lastHeartbeatAt`                      | `integer`                         | Server timestamp of most recent registration or heartbeat.                                                                                                                                                                                                                                                                                                                                      |
| `version`                              | `string`                          | Worker build identifier.                                                                                                                                                                                                                                                                                                                                                                        |
| `serverVersion`                        | `string`                          | Current server build identifier.                                                                                                                                                                                                                                                                                                                                                                |
| `maintenance`                          | object                            | `owner` and `admin` denote caller permissions. `ownerPaused`, `adminPaused` and `pausedSpaces[]` report persistent pauses. `idleConfirmed` requires a global pause, live connection, no held Runs or live managed processes and a fresh idle heartbeat. `tasks[]` lists visible held work as `{runId, spaceId, ticket: boolean, since: timestamp, phase: dispatched or running or recovering}`. |
| `cleanupWarnings`, `extensionFailures` | integer, map                      | Prolonged directory waits and sanitized extension health.                                                                                                                                                                                                                                                                                                                                       |

### Managed processes

`maintenance.processes[]` is a last-reported operational view. Each record has `processId, runId, spaceId, sessionId, description, startedAt, deadline, endedAt, status, exitCode`. Times are Unix milliseconds. End time is null while running or stopping. Exit code is nullable. Session ID is null for Ticket attempts. Only managers of the corresponding Space see the description and Session ID. The Worker wire record also includes `workspaceEpoch` and supplies the description as a string of up to 120 characters. Process IDs are opaque, prefixed with `proc_` and limited to 64 ASCII letters, digits, hyphens and underscores. See [managed commands](worker-data-plane.md#managed-commands) for outcomes and retention. A snapshot is observational and cannot restart work.

### WorkerEnrollmentToken

- Fields: `id`, `spaceIds` (non-empty `string[]`), `issuedByUserId`, `label?`, `token` (stored only as `'sha256:<hex>'`; plaintext returned once upon creation), `workerId?`, `expiresAt?`, `revokedAt?`, `createdAt`, `lastUsedAt?`.
- **1:1 Identity Binding**: On first registration, an unrevoked, unexpired token binds permanently to `workerId`. Presenting that token with a different `workerId`, or presenting a different token for an already-bound `workerId`, is rejected.
- **Growing `spaceIds`**: The issuer may append a space they operate to an unrevoked, unexpired token while they still operate every space it covers; the bound worker serves the new space at once. Spaces are never removed from a token this way.

### Webhook Credentials & Deduplication

- **WebhookToken**: At most one active SHA-256 bearer token hash per `spaceId`. Rotating replaces the hash immediately; revoking deletes it.
- **WebhookRequestRecord**: Keyed by `(spaceId, key)` with `{ fingerprint: sha256(normalizedTicketPayload), ticketId, createdAt }`. Retained for **30 days** (swept hourly) to make `Idempotency-Key` retries idempotent without unbounded storage growth.

## 4. Sessions, Transcripts, and Memory

### Window

A Window gives callers a stable address when the current Session may end. Store an opaque `win_` ID, Space, creation time, title (160 characters), description (512 characters), revision, archive state and last mail reset time. Names are optional, single-line and need not be unique. Internal Windows have no channel address. An IM Window is unique by Space, Channel, application ID, chat and sub-address. Recheck the application and current group binding or private admission before delivery. Replacing the bot cannot silently redirect an old address.

Internal Windows have a nullable private owner and an automation flag, mutually exclusive. Both absent means shared. Group streams and threads are shared. A direct chat requires a current binding to the original application and an active external identity for the peer. Unresolved private addresses remain private. Membership and Window audience must both authorize a Console read.

Each Window has at most one open Session. Opening it concurrently yields the same Session. Closing retires the execution context and leaves the address intact. Archiving an internal Window closes its Session and pauses Window schedules in the same transaction. Restoring permits a new Session without resuming timers. Directed links connect distinct Windows within one Space. Store each pair once, at most 256 outgoing per Window. Links confer no authority and copy no history.

### Session

| Field             | Type                             | Constraints & Semantics                                                                                       |
| ----------------- | -------------------------------- | ------------------------------------------------------------------------------------------------------------- |
| `id`              | `string`                         | Primary key.                                                                                                  |
| `spaceId`         | `string`                         | Owning space.                                                                                                 |
| `channelId`       | `string?`                        | Owning IM channel (`''` or absent for console/API-created sessions).                                          |
| `windowId`        | `string`                         | Stable Window ID.                                                                                             |
| `kind`            | `'main' \| 'thread'`             | `main` follows space rebinds and supports `/new`; `thread` stays pinned to its initial worker.                |
| `chatId`          | `string`                         | IM `chat_id` or empty for internal Sessions.                                                                  |
| `threadId`        | `string`                         | Thread identifier (`senderOpenId` for p2p, `'_group'` for group main stream, `thread_id` for thread).         |
| `anchorMessageId` | `string?`                        | Root IM message ID used as the reply target for outbound cards and notifications.                             |
| `prewarmCardId`   | `string?`                        | Card entity that spawned the thread; claimed once (atomically cleared) by the first run that streams into it. |
| `boundWorkerId`   | `string?`                        | Pinned worker ID.                                                                                             |
| `status`          | `'active' \| 'idle' \| 'closed'` | Partial uniqueness invariant: at most one non-`closed` session per `(spaceId, channelId, chatId, threadId)`.  |
| `createdAt`       | `integer`                        | Creation timestamp.                                                                                           |
| `lastActiveAt`    | `integer`                        | Last turn or binding activity timestamp.                                                                      |

The Server stores `muted` (boolean, default false) for each group thread. It governs [participation](../features/interactive-session.md#thread-participation-and-compaction) independently of Run status. Muted discussion has a Session-local visibility marker on recorded messages.

### SessionEvent & CompactionCache

- **SessionEvent** (`primary key (sessionId, seq)`):
  - `seq`: Strictly monotonic `1..N` integer per session. The transcript records what users and operators see; it deliberately omits the model's reasoning blocks and exact per-turn message framing, which the owning worker keeps in its conversation journal.
  - `type`: `user_message`, `message`, `assistant_text`, `tool_call`, `tool_result`, `system_note`, `question`, `question_resolved`, `run_started`, `run_merged`, `run_dropped`, `run_completed` or `run_failed`. A `user_message` starts a turn. A `message` records imported history or a bot post without starting a turn. Its payload carries `role` (`user` or `assistant`), `content`, `author`, optional `authorOpenId`, `externalMessageId` and `sentAt`. Streaming deltas (`text_delta`, `thinking_delta`, `tool_execution_update`) are never stored here.
  - `payload`: Structured JSON bounded to `64 KiB` for tool arguments/results. IM inputs store `attachments: { kind: "image" | "file", messageId, fileKey, fileName? }[]`. The optional filename is a display name. Bytes stay outside the transcript.
  - `timestamp`: Event commit time (`integer`).
  - `runId?`: Identifies the associated run. The transcript sequence counts all entries in the session. Worker event deduplication uses the separate sequence within each run.
- **CompactionCache** (`primary key (sessionId, coversThroughSeq)`):
  - `{ sessionId, coversThroughSeq, summary (≤ 32 KiB), degraded: boolean, createdAt }`.
  - Disposable prefix summary cache accelerating cold recovery from the transcript (a worker that resumes from its own journal does not read it); raw `SessionEvent` rows are never mutated or deleted, and `degraded = true` caches are excluded from snapshot reuse so future cold starts retry from raw events.

### Event sources and receipts

A source records immutable ID, Space, schema namespace, mode, audience and revision. A route maps (source, business key) to one current Session. A delivery records (source, delivery ID), route, ordinal, creation time, prompt, busy policy, optional merge key, completion check flag, optional Run and outcome (pending until skipped, complete or incomplete). One correction per Run stores the batch ID and prompt. Each (Run, call ID) receipt binds the tool handle and JSON result. Plugin-specific records remain in a separate schema keyed by source. See [Event sources](../features/event-sources.md).

### MemoryEntry

Keyed uniquely by `(spaceId, path)`:

| Field         | Type          | Constraints & Semantics                                                                                     |
| ------------- | ------------- | ----------------------------------------------------------------------------------------------------------- |
| `spaceId`     | `string`      | Owning space (max **500** non-deleted entries per space).                                                   |
| `path`        | `string`      | `1–5` slash-separated segments, each matching `[a-z0-9][a-z0-9_-]{0,63}`.                                   |
| `description` | `string`      | Required single-line summary (`1–200` chars, no CR/LF).                                                     |
| `keywords`    | `string[]`    | `0–10` non-empty strings, each `1–32` chars.                                                                |
| `content`     | `string`      | UTF-8 Markdown body (`≤ 1 MiB`).                                                                            |
| `revision`    | `integer`     | Monotonic per `(spaceId, path)` starting at `1`. Preserved across deletion via tombstone (`deleted` flag).  |
| `pinned`      | `boolean`     | Prioritized in browse ordering and search ranking.                                                          |
| `updatedAt`   | `integer`     | Last write timestamp.                                                                                       |
| `updatedBy`   | `MemoryActor` | `{ kind: 'console', userId }` or `{ kind: 'agent', sessionId, authorId? }` (`ticket:<id>` for ticket runs). |

## 5. Execution Entities and Transactional Queues

### Ticket & TicketReceipt

- **Ticket**:
  - `id`, `spaceId`, `title` (`1–200` chars), `objective` (`1–32,000` chars), `contextSummary?` (`≤ 32,000` chars), `requiredTags` (`string[]`, defaults to `space.requiredTags`), `originSessionId?` (must belong to `spaceId`), `idempotent` (`boolean`, defaults to `false`).
  - `attempt` (`integer`, `0` before first claim, `1..3` across dispatches), `assignedWorkerId?`.
  - `status`: `'pending' | 'claimed' | 'running' | 'completed' | 'failed' | 'cancelled' | 'manual_review'`.
  - `terminalReason?`: `'unclaimed' | 'error' | 'max_attempts' | 'abandoned' | 'cancelled'`.
  - `result?`: `{ summary: string }`.
  - `pendingSince` (start of current `pending` interval; governs 24h unclaimed timeout), `createdAt`, `updatedAt`, `completedAt?`.
- **TicketReceipt**: Durable deduplication record `{ ticketId, attempt, status, createdAt }`, unique on `(ticketId, attempt, status)`. The ticket transition, receipt and [origin note](../features/ticket-pipeline.md#4-cancellation-observability-and-origin-receipts) commit together. The key also covers a ticket that ends before its first run.

### BotPost

A message the bot posted on its own initiative through `im_send`, recorded after the platform accepted it. Primary key `idempotencyKey` (the caller's retry key).

| Field                | Type      | Constraints & Semantics                                                                                         |
| -------------------- | --------- | --------------------------------------------------------------------------------------------------------------- |
| `idempotencyKey`     | `string`  | Primary key; a repeated key returns this record instead of posting again.                                       |
| `channelId`          | `string`  | Channel whose bot posted.                                                                                       |
| `chatId`, `subId`    | `string`  | Target window address; `subId` follows `Session.threadId` (`'_group'` for a group main stream).                 |
| `externalMessageId`  | `string`  | The platform's id of the posted message; also the transcript entry's `externalMessageId`.                       |
| `author`             | `string`  | Speaker name shown to the agent: `<channel name> (bot)`.                                                        |
| `text`               | `string`  | Posted text.                                                                                                    |
| `createdAt`          | `integer` | Post time.                                                                                                      |
| `deliveredSessionId` | `string?` | Session whose transcript received the entry; unset while the window had no session. Set once, never reassigned. |

Recording a post and appending its entry to the target session's transcript is one transaction. Records are not pruned.

### Question

A structured question an agent asked through `ask_user_question`. Its status and answer change together and several people may answer at once, so it is an entity of its own rather than state replayed from events.

| Field                                              | Type      | Constraints & Semantics                                                                                        |
| -------------------------------------------------- | --------- | -------------------------------------------------------------------------------------------------------------- |
| `id`, `sessionId`, `runId`                         | `string`  | The asking session and the run that asked.                                                                     |
| `idempotencyKey`                                   | `string`  | Unique; a repeated key returns this question instead of posting a second card.                                 |
| `prompt`, `options[]`, `multiSelect`, `allowOther` | mixed     | The definition; never changes. `options` are `{ label, description? }`.                                        |
| `status`                                           | enum      | `open` → exactly one of `answered`, `expired`, `superseded`, `cancelled`.                                      |
| `createdAt`, `expiresAt`, `resolvedAt?`            | `integer` | `expiresAt` is indexed for the expiry sweep.                                                                   |
| `answer?`                                          | `object`  | `{ selected: string[] (labels), other?, answeredByOpenId, answeredBy, answeredAt }`; set only with `answered`. |
| `cardId`, `cardMessageId`                          | `string`  | The card entity and the message that carries it.                                                               |

At most one question per session is `open`: opening a question supersedes the previous one in the same transaction. Leaving `open` is a conditional update (`WHERE status = 'open'`) committed together with a `question_resolved` transcript event, so of several simultaneous resolutions exactly one wins. Answering and expiring also owe a wake-up of the session, and every resolution owes a rewrite of the card; both are recorded as pending on the row and cleared once done, so a crash after the resolution never loses either. Expired and closed-session questions are found by a periodic sweep over the stored `expiresAt` and the owning session's status.

### Schedule & ScheduleFire

- **Schedule** stores `id`, `spaceId`, `createdByUserId`, `createdAt`, `ownerSessionId?`, `team`, `transferredBy?`, `transferredAt?`, `reportTo?`, `revision` and `status` (`active`, `paused`, `done` or `deleted`).
  - `timing` is `{kind: "at", at}`, `{kind: "interval", seconds}` or `{kind: "cron", expression, timezone?}`.
  - `action` is `{kind: "create_ticket", objective, contextSummary?, requiredTags?, originSessionId?}` or a follow-up with `{kind: "resume_session", sessionId, prompt}` or `{kind: "resume_window", windowId, prompt}`.
  - `policy` contains `busyPolicy?` (`wait`, `coalesce` or `if_idle`), `notification` (`always` or `when_needed`), `endAt?` and `maxFires?`. Time fields use Unix milliseconds.
  - `cursor` anchors the next search. `fireCount`, `lastFiredAt?`, `lastScheduledAt?` and `lastOutcome?` record decisions separately from execution results.
- **ScheduleFire** records `scheduleId`, `scheduledAt`, `firedAt`, `coalescedCount`, `conditional`, `outcome` (`queued`, `created`, `coalesced` or `skipped_busy`) and `workId?` for the emitted Run or Ticket. See [scheduling rules](../features/triggers-and-scheduling.md).

### Run & RunEvent

A Session Run can carry a manual compaction flag and a focus in its prompt. At most one such Run per Session may be queued. The Server records the selected model name at claim for [reply details](../features/interactive-session.md#execution-details). A durable card projection includes its page entity IDs, last folded sequence, current public plan, aggregate activities, token measurements and fallback mode. Keep plan history in successful tool results. No independent task lifecycle is attached to a plan.

- **Run**:
  - `id`, `work` (`{ kind: 'ticket', ticketId }` | `{ kind: 'turn', turnRef: { sessionId, sourceId } }`), `attempt` (`1` for turns, `1..3` for tickets), `workerId?`.
  - `status`: `'queued' | 'dispatched' | 'running' | 'completed' | 'failed' | 'merged' | 'dropped'`.
  - `dispatchEpoch` (`0` while queued; raised by one every time the run is handed to a worker, so a stale holder is fenced), `leaseExpiresAt?`, `terminalReason?` (`'worker_lost' | 'lease_lost' | 'dispatch_rejected' | 'no_model_configured' | 'interrupted' | 'aborted' | 'cancelled' | 'error' | 'timeout' | ...`), `ackedSeq` (monotonic ACK watermark of durable events, starts at `0`).
  - Persist the lease duration, absolute recovery cutoff and optional execution deadline on the server. A recovering Run remains `running` with an expired execution lease. Its owner and dispatch epoch stay fixed.
  - `mergedIntoRunId?` identifies the survivor of a merged input. A consumed input batch is scoped to its survivor. Tool attribution uses the first user message on the executing Run. Stop is authorized at the window.
  - IM Runs expose `delivery` (pending, delivered, silent or failed) and optional `deliveryError` independently of execution. A terminal execution with a pending reply keeps its original completion timestamp.
  - `usage?`: `{ inputTokens: integer, outputTokens: integer, costUsd?: number }` (present only when reported by the model provider).
  - `createdAt`, `startedAt?`, `completedAt?`.
- **ToolReceipt** (`primary key (runId, idempotencyKey)`): The first result of a write-effect server tool call; a repeated key returns it instead of running the tool again. Kept with the run.
- **RunEvent** (`primary key (runId, seq)`): Non-delta worker events (`run_started`, `tool_call`, `tool_result`, `assistant_text`, `context_note`, terminal events) persisted for ticket execution replay and lease-expiry tool inspection. Request accounting is retained by run, outside conversation history. A claim may carry a duration in seconds, converted to an absolute millisecond deadline on start.

### Extension selection and calls

- A Space has at most one selection per `(spaceId, alias)`. Its monotonic revision survives disabling. An enabled row has an installation id and original export. A disabled row has neither. An optional encrypted authorization value is bound to the Space and alias. Saving atomically checks ownership and revision, updates the row and appends a change record with actor, timestamp, revision and selected identity. Switching installations clears the former credential.
- Each external server call has a unique `(runId, callId)`, opaque binding id, alias and start time. Its acknowledged Run event supplies the exact argument object. Completion stores elapsed milliseconds, queue time, truncation status and either JSON output or a bounded error code. A reservation left unfinished across a restart becomes `outcome_unknown`. A repeated request must never start the external operation again.
- Selections and changes follow Space deletion. Call records follow Run deletion. Credentials and authorization headers are excluded from change records, model declarations and IM status.

### Reliability Inboxes, Queues, and Retention Summary

| Store / Artifact                               | Purpose                                                                                                                     | Retention Policy                                                                                                                          |
| ---------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------- |
| `SessionEvent` / `Run` / `Ticket` / `Question` | Authoritative audit and execution history                                                                                   | Permanent (no automatic server expiry)                                                                                                    |
| `Run` in `queued`                              | The queue of session turns awaiting a worker (no secrets)                                                                   | Leaves `queued` when claimed, merged or fenced                                                                                            |
| `InboundInbox`                                 | Channel, message, window, receipt sequence, urgency, sent/received/expiry times, attempts, next retry, category and outcome | Keep raw events only while pending. Clear on completion, cancellation or terminal error. Sweep terminal metadata seven days after expiry. |
| Window fence                                   | Channel and window, platform timestamp and receipt sequence                                                                 | Preserve the stop/reset boundary across restarts.                                                                                         |
| Session attachments                            | Session, reference, originating Run and platform resource                                                                   | Explicit inputs only. Retain with session.                                                                                                |
| `ProcessedMessages`                            | `(channelId, messageId)` durable IM deduplication ledger                                                                    | Swept after **7 days**                                                                                                                    |
| `WebhookRequests`                              | `(spaceId, key)` idempotency ledger                                                                                         | Swept after **30 days**                                                                                                                   |
| `RunCard`                                      | Crash-resilient outbound IM card projection of one run                                                                      | Streaming ends at settlement. A share control may still be updated in place                                                               |
| Worker task directories                        | `<dataDir>/sessions/<id>`, `<dataDir>/tickets/<id>/attempt-N`                                                               | Retained indefinitely. See [workspace lifetime](worker-data-plane.md).                                                                    |
| Worker media cache                             | `<sessionDir>/attachments/` downloaded files and images                                                                     | Shares workspace lifetime                                                                                                                 |
