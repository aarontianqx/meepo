# Feature: Management Console

> **Scope**: Specifies the information architecture, role-based capabilities, per-section behavior, live transcript observation, emergency mailbox injection, ticket manual-review resolution, and optimistic conflict handling of `meepo-console`. Endpoint wire contracts live in [Control Plane API](../architecture/control-plane-api.md).

## 1. Purpose, Audience, and Explicit Non-Goals

`meepo-console` is a single-page web application (served directly by `meepo-server`) providing **configuration management, execution observability, and operational intervention** for the people who run a Space.

**Audience.** A Space manager is a teammate responsible for an agent that mostly works inside an IM group. They do not think in terms of sessions, runs, bindings, or leases; they ask: _Is my agent healthy? What is it doing? What needs my decision? How do I give it work, knowledge, or a new connection?_ The console therefore speaks in product vocabulary — **Conversations** (sessions), **Tickets** (background tasks), **Schedules**, **Memory**, **Workers** (machines), **Settings** — and keeps engine terms (run ids, seq numbers, window ids) out of primary text.

- **Not a Web IM**: Primary human-agent collaboration happens inside IM channels (Feishu). The Console intentionally omits rich multi-turn chat features (threads, image uploads, streaming markdown cards), offering only a bounded **note** (mailbox) input on existing conversations for administrative nudges or recovery.
- **Member workspace**. Admission to a chat alone gives no access to the workspace. Ordinary members can start and participate in shared or personal conversations and read shared Memory. Show Conversations and Memory in the Space navigation. Reserve configuration, automation and operational controls for managers.

## 2. Role Capability Matrix

The following management rights apply only within the caller's audience. Members can open multiple private Windows, manage their own private conversations and view their own linked direct chats. They can also create a shared Window. Label both choices at creation and show the audience in the conversation. The private, shared and automation filters apply before pagination. A private Window limits Console readers. Shared Workers can still access local files and any write to Space Memory is shared.

| Surface / Action                                                       | Space `operator`  |   Space `owner`   | Global `admin` (non-member) |
| ---------------------------------------------------------------------- | :---------------: | :---------------: | :-------------------------: |
| Create a Space with an initial owner                                   |         —         |         —         |              ✓              |
| View/edit Space settings, instructions, model (`model-options`), chats |         ✓         |         ✓         |              —              |
| Manage shared tool accounts, Channels and model keys                   |         —         |         ✓         |              —              |
| Rename Space                                                           |         ✓         |         ✓         |              —              |
| Switch the primary Worker                                              |         —         |         ✓         |              —              |
| Manage enrollment and webhook tokens                                   |         —         |         ✓         |              —              |
| View Space usage totals, Workers, Conversations, Schedules, Memory     |         ✓         |         ✓         |              —              |
| Inject a note, stop an active Run, close a Conversation                |         ✓         |         ✓         |              —              |
| Create/cancel Ticket; Retry (`requeue`) or Abandon review              |         ✓         |         ✓         |              —              |
| Add Space members (`operator`)                                         |         —         |         ✓         |              —              |
| Remove Space member, transfer ownership, or **Delete Space**           |         —         |         ✓         |              —              |
| Pause and cancel held work within a managed Space                      |         ✓         |         ✓         |              —              |
| Inspect and drain a machine across Spaces                              | Enrollment issuer | Enrollment issuer |              ✓              |
| Manage global **Models** and **Instructions**                          |         —         |         —         |              ✓              |

Role-dependent controls are **hidden, not disabled with errors**: operators never see owner-only actions, and non-admins see no Platform registry entries (a direct URL shows an "Administrators only" state). The caller's identity and admin flag come from `GET /api/me`.

**Identity.** On start the console always asks the server who the caller is (`GET /api/me`); it sends no identity header of its own unless a development identity was chosen locally, so a server-side default user or an SSO proxy in front of the server works without any console configuration. Federated users cannot switch accounts through the development menu. Recheck the login on focus and periodically, and clear stale data on identity changes. Only a `401` shows the "choose who you are" form. In development mode (`HeaderAuthenticator`) the user menu exposes a **User** input persisted in `localStorage` (`meepo.userId`) and sent as `x-meepo-user-id`; changing the active user clears the query cache and remounts the view tree so all data refetches under the new principal immediately. The user menu also shows server health (`GET /healthz`, polled every `15s`) and holds the **Theme** preference (`System` / `Light` / `Dark`, persisted locally; `System` follows the OS).

## 3. Information Architecture

The console is **space-centric**: nearly everything a user does happens inside one Space, so the Space is the top-level context and its sections are the primary navigation.

```
Sidebar
├── Space switcher (current space; list of spaces; "New space")
├── Space sections:  Overview · Conversations · Tickets · Schedules · Memory · Workers · Models · Instructions · Settings
└── Platform:        All spaces · All workers* · Global models* · Global instructions*      (* global admins only)
```

- **Routing**: Hash routes keep deep links working behind any reverse-proxy prefix and need no server fallback rules — `#/s/:spaceId/<section>[/<item>][?query]`, `#/spaces`, `#/workers`, `#/models`, `#/instructions`. The last visited space is remembered locally and opened on the bare root.
- **Item selection** lives in the URL (`conversations/<sessionId>`, `tickets/<ticketId>`, `memory/<path>`, `settings/<tab>`), so every view is linkable and survives reload.
- **Query hints**: `?new=1` opens the creation dialog of a section (tickets, schedules, spaces); `?filter=<active|review|completed|failed>` preselects a Tickets filter. Overview and the space switcher use these to deep-link into actions.
- **Navigation scope**. Models and Instructions are separate Space pages. The platform links and headings explicitly identify Global models and Global instructions. Platform pages retain the last authorized Space’s navigation in the same tab for the signed-in user. The previous section link returns to its selected item or settings tab without repeating creation actions. Global configuration applies across Spaces regardless of this shortcut.
- **Sidebar signals**: a Tickets badge shows the number of tickets needing review (warning tone) or, when none, in progress; Workers shows a dot when no worker accepts dispatch.
- **Master-detail**: Conversations, Tickets, and Memory show a list beside a detail pane. Below `900px` the sidebar becomes a drawer and the split views collapse to one pane at a time with a back control.
- **Live data**. Share requests and invalidate affected queries on mutation. Load modules independently. Display a local retry on first failure. Keep the last successful snapshot with a stale warning and timestamp on transient failure. Retry automatically and on demand. Evict revoked or deleted data, discard superseded responses and clear caches on identity change. Mutations always require server authorization.

## 4. Sections

### 4.1 Spaces

- **All spaces**: Cards for every space the user belongs to (name, description, active/needs-review ticket counts, online workers) plus a creation dialog (`name` and optional `description`, `timezone`, `requiredTags`).
- **Space switcher**: Popover over the same data (with search once the list is long); selecting a space preserves the current section when possible.

### 4.2 Overview

The landing page of a Space answers "is everything fine, and what should I do next?":

- **Get started**. Check effective model configuration, usable workers and a completed interaction or successful Ticket. A main session needs its bound worker. An independent Ticket needs a matching worker. No particular channel or task type is mandatory. Hide onboarding permanently after success. Continue showing model, primary worker, routing and delivery problems, responsible roles and permitted actions.
- **Needs attention**: Actionable alerts only — tickets awaiting manual review, tickets failed in the last 24 h, all workers offline or paused, tickets waiting over 10 minutes for a worker (likely a tag mismatch). Absent when healthy.
- **At a glance**: Counts of conversations, tickets in progress, workers online (with slot use), and usage totals (`runCount`, input/output tokens; cost shown only when at least one run reported it — unreported cost is never shown as `$0.00`).
- **Recent conversations / tickets** and **upcoming schedules**.
- Primary action: **New ticket**.

### 4.3 Conversations (sessions)

- **Windows**. Create a new internal conversation without a chat account. Manage names, descriptions and directed links by stable Window ID. Open, archive or restore internal Windows separately from closing a Session. Reset the repeated-mail guard without replaying skipped requests.
- **List**. Open with 50 recent active or idle conversations. Load older pages on scroll and fetch closed conversations only on demand. Search the whole authorized scope by opening title, source label or author. Apply stream updates by ID and revision, preserve selection and reconcile on reconnect or a one-minute refresh. Fetch selected details independently, including closed sessions outside the loaded range.
- **Pins**. The default open list places up to eight pinned conversations first, newest pin first. Adding a ninth replaces the oldest. Store only Session IDs for the signed-in viewer and Space in this browser. Resolve titles with current permissions even outside the loaded pages. Closing a conversation hides its pin. Search and source filters retain their ordinary ordering.
- **Live transcript**: Opening a conversation requests a one-time stream grant (`POST /api/sessions/:id/stream-token`) and connects to `/ws/console/:token?afterSeq=<seq>`, appending `SessionEvent`s in real time. On disconnect the viewer tracks its highest received `seq`, acquires a fresh grant, and resumes from `afterSeq = seq` without duplicating or missing events. A live indicator shows connected / reconnecting / closed.
- **Run details**: Run details in a conversation or ticket attempt show the last input against its window separately from cumulative use. Sum cache reads and writes across the parent and all child executions, including summary requests, once per measured request. Keep last input and compaction counts scoped to the parent, with separate child details. The selected Run exposes estimates, compression cost and reduction, partial history warnings, retries and terminal reason. Load these records only on expansion and refresh active runs. Child executions group queue time, elapsed time, instruction sequence, execution state, explicit task outcome when known, tools and usage under the parent Run.
- **Rendering**: Imported history retains its user or assistant attribution without starting a turn. Events become a readable timeline: user and assistant messages (safe Markdown, no raw HTML; a message that replied to another shows the quoted parent as a "Replying to" block instead of raw markup), attributed console notes, collapsible tool calls paired with their results (name, one-line argument summary, duration, error state), question and answer notes, and run outcomes. The view sticks to the bottom while following and shows a **Latest** button otherwise.
- **Intervention**. Show execution and delivery independently. Abort only the indicated Run (`POST /api/sessions/:id/runs/:runId/abort`). Distinguish waiting for a worker, queued, dispatched and running. Confirm close or main transfer with affected work and the location of retained files.
- **Console input**. A note records the authenticated author and queues work in the selected Session. The default is Console only. In a bound conversation the composer names the original destination and offers a per-message checkbox to publish the final answer there. Reset it after sending and when switching conversations. A local exchange stays in the shared conversation context. The delivery choice affects automatic replies only.

### 4.4 Tickets & Manual Review Resolution

- **List**: Filters _All_ / _Active_ / _Review_ / _Done_ / _Failed_ (failed includes cancelled) with counts, plus text search; **New ticket** (`title`, `objective`, optional context, `requiredTags` — omitting `idempotent` so manually created tickets default to conservative trace-verified retry).
- **Detail**: Outcome first (result or failure reason), then facts (status, created, time taken/so far, tags, origin), then **attempts**: `GET /api/tickets/:id/runs` renders each attempt's status, worker, token usage, terminal reason, and expandable event trace (`tool_call`, `tool_result`, `assistant_text`, `system_note`).
- **Lifecycle controls**:
  - **Cancel ticket** (`POST /api/tickets/:id/cancel`): Shown while `pending`, `claimed`, `running`, or `manual_review`; hidden once terminal.
  - **Manual review**: When a ticket parks in `manual_review` after an uncertain lease loss, a prominent panel explains that the interrupted attempt's outcome is unknown and offers **Retry** (`POST /api/tickets/:id/requeue`, enabled when `attempt < 3`) and **Abandon** (`POST /api/tickets/:id/abandon`).

### 4.5 Schedules

Show personal or team execution separately from creator attribution. An authorized manager can transfer their own personal rule with a handover summary and an optional report destination. Explain the loss of personal authority and fresh context before confirmation.

Show active schedules in next-fire order, paused rules and completed rules separately. Each row shows a short name, cadence and next trigger in the Space timezone. Show differing calendar timezones beside the cadence. Prefer a named internal Window for dedicated tasks and fall back to a short instruction heading. Expand a row to review the full instructions, timing, management scope, destination, busy and reporting policies, limits, fire count, last outcome and available actions. The last trigger distinguishes due time from processing time. Create a follow-up or independent Ticket on a future date, fixed interval or five-field calendar schedule in the selected timezone. Edit timing, instructions or policy, pause, resume or cancel future triggers. Concurrent changes require a refresh. Work already created remains independent.

### 4.6 Memory & Conflict Recovery

- A folder tree of entries (pinned first) with prefix filtering, literal substring search (`GET /api/memory/search`), entry viewing, creation (`expected_revision = 0`), updates (`expected_revision = entry.revision`), and deletion. Path, size, keyword, and entry-count limits are validated client-side with the same rules as the server; the pane shows who last wrote an entry (a console user, or the agent with a link to the originating ticket or conversation).
- **Optimistic conflict UX**: If an agent or another operator updates the same `path` concurrently, saving returns `409 revision_conflict` with `currentRevision`. The editor **retains the user's unsaved draft in place**, displays a conflict banner, and offers explicit choices — **Review latest** (loads the current version for inspection), then **Overwrite with my draft** (saves immediately against the latest revision) or **Use latest** (drops the draft); **Discard changes** is always available — never silently overwriting concurrent writes or discarding local edits. If the note was **deleted** meanwhile (the server reports revision `0`), the banner says so and offers **Save my draft as a new note**. Opening **Edit** alone does not count as an unsaved change; only a real difference from the stored note marks a draft.

### 4.7 Workers

Worker rows report prolonged workspace waits since process start and sanitized extension failures separately from overall connectivity.

- **Space workers**: Connected workers (hostname or the name of the join token that enrolled it, status, heartbeat age, version, spaces served, tags, slot usage); the **Primary** worker is the one `main` sessions follow, and **Make primary** (`POST /api/spaces/:id/binding`) asks for confirmation noting that active main conversations will be interrupted and migrated while thread conversations stay where they are.
- **Add worker**: When the user already runs workers that do not serve this space yet (live tokens they issued, `GET /api/enrollments` without `spaceId`), the dialog first offers **A worker I already run**: pick one and **Add to this space** (`POST /api/enrollments/:id/spaces`); it serves the space at once, with a note that spaces sharing a worker share its machine. Otherwise, or via **A new machine**, a two-step dialog — name the join token (validity defaults to _Never expires_; optionally cover more spaces) then show the ready-to-run start command with the plaintext token **once** and a one-time warning, polling until the worker connects. The command sets `MEEPO_WORKER_TOKEN` and `MEEPO_SERVER_URL` to the issued token and WebSocket origin respectively, using `wss` for HTTPS and `ws` for HTTP. The worker appends `/ws/worker` once.
- **Join tokens**: Table with state _Waiting for a worker_ / _In use_ / _Expired_ / _Revoked_, creator, created and last-used times, and **Revoke**. A token binds permanently to the first worker that uses it, and an expired token also blocks reconnect — the dialog states both.
- **All workers** shows the machines the caller can inspect. Show build mismatch separately from connectivity with both identifiers and the required installation step. A token binding alone cannot prove that the worker connected.
- **Maintenance** shows pause sources, affected Spaces, held tasks, their phase and elapsed time. Global controls appear under All workers and Space controls on that Space’s Workers page. Show draining until an idle heartbeat confirms a machine-wide pause. Waiting has no time limit. Allow lifting the caller’s pause or confirming cancellation of one or all held tasks in its scope. Explain the impact on Tickets and possible external effects. Installation and restart remain local operations.
- **Background processes**. Show live and recently finished commands in Maintenance with Space, owner reference, elapsed time, remaining deadline or exit status. The Worker row shows the live count separately from Slot usage. Process descriptions and Session IDs require Space management rights. Offline status is last reported. Confirm a targeted stop independently of a pause. Cancelling held tasks leaves background processes from earlier successful turns alone.

### 4.8 Space Models and Instructions

- **Models** (`#/s/:spaceId/models`). Managers choose a model from credential-free `GET /api/model-options`, grouped by provider. Offer only thinking strengths supported by the selected model and label its default effort. Explain when thinking is unsupported and clear any unsupported choice on save. _Platform default_ keeps its own effort choice, which applies to whichever model is the registry default. Only owners can manage this Space’s API keys after reviewing provider endpoints.
- **Instructions** (`#/s/:spaceId/instructions`). Managers edit the selected Space’s rules, applied after global instructions. Changes reach existing conversations on the next turn. Keep drafts and saves scoped to the selected Space, separate from the platform editor.

### 4.9 Settings

Section links addressed by `settings/<tab>` (real links, so they can be opened in a new tab):

| Tab            | Content                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| -------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **General**    | Name, description, timezone, required tags; read-only Space id; owner-only **Delete space** danger zone requiring the space name to be typed.                                                                                                                                                                                                                                                                                                     |
| **Extensions** | Space managers inspect server tool aliases, source, installation, export, version, Ticket access, reload state and call statistics. Only owners can select an implementation, change a write-only credential or disable a binding. An unavailable selection remains visible so an owner can remove it.                                                                                                                                            |
| **Chats**      | Per channel assigned to the Space, the allowed group chat ids (`PUT /api/spaces/:id/channels/:channelId/chats`); an empty list means no group is bound. Show the [group activation](space-and-chat.md) alternative and warn that linking an owner or operator enables this action.                                                                                                                                                                |
| **Members**    | Managers list members and verified senders. Owners add members, change roles, remove members, suspend or restore access, transfer ownership to an operator and manage [retrieval](session-retrieval.md). Show the Channel and sender id to disambiguate names. Default to creating an ordinary member, allow linking an existing one, warn about all bound groups and retained copies, and expose a separate grant for the current Webhook token. |
| **Webhook**    | Copy-ready `curl` example; generate/rotate/revoke the bearer token (plaintext shown once).                                                                                                                                                                                                                                                                                                                                                        |

- **Settings → Chats**. Space owners create, edit and disconnect their own Channel. Channels cannot be reassigned to another Space. Chat settings offer connection only for an unoccupied platform. Keep the existing secret when editing the same app with the secret blank. On an app ID change, request the corresponding secret and explain the impact on future Runs, chat access and personal grants. An empty `allowedOpenIds` admits all private senders.

### 4.10 Platform Registries (`Global models` & `Global instructions`, global admins)

- **Models**: One card per provider, each listing the models it hosts. A **provider** (`name`, `baseUrl`, `kind`) is added, edited, or deleted (`409` while it still has models). Owners save, replace and remove API keys on the Space’s **Models** page. Endpoint and protocol edits are blocked while any key remains attached. `kind` is the wire protocol the provider speaks (`openai` Chat Completions, the default and the family most gateways copy; `openai_resp` Responses; `anthropic`; `gemini`). The Console offers exactly these as a choice with a one-line description each, never as free text, because the server rejects any other value and a protocol changes how requests are built; it is separate from the display `name`. A **model** (`id`, upstream `model` name) is added under its provider. Each model also carries its capabilities: context window, max output, the supported thinking efforts, the default effort, and whether it accepts image input (_Supported_ / _Not supported_). Creating a model offers _Suggest from name_ (the server fills all of them from the model name) or _Set manually_; editing always shows the stored values, and a manual set must keep max output below the context window and the context window at least 4096 tokens. Each model row summarizes them (for example `1.05M context · 128k output · Thinking low / high / max`). **Make default**, and delete (`409` while it is the default and other models exist, or while any Space selects the model). A page without providers offers _Add the first provider_; a provider without models offers _Add model_ in its card.
- **Instructions**. One plain-text field supplies global rules before Space instructions. Changes reach existing sessions on the next turn.

### Tool accounts

**Settings → Extensions** lists installed [event sources](event-sources.md), delivery backlog, incomplete receipts and recent delivery links to the handling conversations. Owners can change source mode and query audience. Closing a source conversation warns that later events can reopen work in a new conversation.

**Settings → Tool accounts** shows installed providers, shared connections, Worker adapter reports and recent access decisions. For Channel-backed providers, explain that enabling the service grants bot access to admitted participants and background work and delivers short-lived credentials to trusted Workers. The owner can opt the Space into an installation, enable one shared identity for eligible requests, restrict it to unattended work, and permit custom execution within the deployment ceiling. Shared and personal execution both need an explicit grant. The screen never displays credential material or another person's connections.

The separate `/personal` page uses a verified IM login. Accounts & permissions groups authorized services ahead of available services and shows the current Space, the sender's accounts and waiting requests. It summarizes command coverage by Worker count with distinct hostnames in details. Recent decisions describe credential access only. Expanding a service exposes account management and optional custom execution. Account verification precedes the separate grant confirmation. Default to a new connection, distinguish duplicate labels with a connection ID suffix, and warn that replacing a selected connection updates all Spaces using it. Switching a grant affects this Space. Deleting a Connection affects every Space using it. See [Tool accounts](tool-identity.md).

## 5. Visual and Interaction Principles

- **Quiet by default**: neutral surfaces with a single accent; color is reserved for state (ok / warning / danger). Status is always a label plus a dot, never color alone.
- **Plain language first**: raw ids appear only in secondary, copyable form.
- **Every list has a designed empty, loading (skeleton), and error state**; empty states say what the section is for and offer the next action.
- **Light and dark themes** via design tokens, honoring `prefers-color-scheme` unless overridden.
- **Accessible**: keyboard-operable lists, dialogs with focus trap and `Escape`, labelled icon buttons, visible focus rings, `prefers-reduced-motion` respected.
- **No new runtime dependencies**: React only; icons, Markdown, popovers, toasts, and the query cache are in-repo.

## 6. Current Implementation Notes

- Console logic that is pure (transcript timeline building, cron descriptions, memory tree and path validation) has unit tests colocated with the sources. The REST responses the console reads are captured from a real server in an end-to-end test and checked against the console's own types at compile time, so a response that drifts breaks the console's typecheck; there is no component/UI test suite in CI yet.
- Session `title`/`chatLabel`/`author` and schedule `nextFireAt` are computed per list request (one first-event lookup per session); lists are expected to stay small per Space.
