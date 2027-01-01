# Session Retrieval

> **Scope**: Defines read-only access to recorded IM text across Sessions, local execution evidence, private publication, task delegation, tool inputs and result bounds. [Space and Chat](space-and-chat.md) owns admission and roles, the [Domain Model](../architecture/domain-model.md) owns record identity and the [Control Plane API](../architecture/control-plane-api.md) owns configuration.

## 1. Audience and authority

The server resolves the authenticated sender in the receiving application at admission. Resolve membership by principal or by an explicit Space retrieval link from the owner. A retrieval link cannot join personal accounts or grant a Console login. Removing that link leaves independently held membership intact. Display names, matching ids in different applications and Console names never establish that link. Group admission alone creates no membership. Members can read recorded group history from before they joined, including groups they have never joined. This makes background authorization independent of live IM membership services. Use separate Spaces for separate trust domains.

The server declares only applicable scopes. The first is the default unless a session reference supplies a scope.

| Origin                                | Unlinked participant | Linked member, including a linked manager |
| ------------------------------------- | -------------------- | ----------------------------------------- |
| Group request                         | `current`            | `current`, `space`                        |
| Direct request                        | `private`            | `space`, `private`                        |
| Explicit private publication          | `private`            | `private`                                 |
| Background work from a group          | `current`            | `space`                                   |
| Background work from a direct request | None                 | `space`                                   |

- `current` covers the originating group, including its main stream and threads. `space` covers all currently bound groups across the Space's Channels. Both exclude the executing Session. A member can answer a cross-group question in the requesting group. `private` covers only the verified sender's own direct conversation with this application, including the active direct Session. Tools accept no alternate recipient or Space.
- Console requests use the authenticated member's role and may search `space`. A Webhook bearer has no retrieval by default. The owner can grant that credential `space`. Disabling the grant, revoking or rotating the token ends that authority. No implicit fallback to a manager, last speaker or receipt destination is allowed.
- Capture authority when accepting each input. Merge only a contiguous prefix of compatible inputs with identical authority. An isolated publication, confirmation offer or inherited background input runs separately. Tickets, Schedules, firings, retries and manual redispatch retain the original principal and at most its group authority. Private access ends at the interactive request. Subagents receive only material supplied by their parent. Unattributed events confer no authority.
- Validate source, membership, link and service generations at dispatch and again on each read. Removing an identity link, membership or source invalidates dependent grants, including outstanding work. Recreating it never revives the old grant. Loss of access during a Run fails the call. An advertised tool, opaque reference or cached receipt cannot confer rights.
- Read operations never send messages, update target activity, grant media access or start a target Run. Normal tool results may persist in the caller's transcript, worker journal, summaries and future requests. Revocation stops future reads. It cannot recall delivered copies, including conclusions shared with others. Space management, Memory, external tools and host filesystem access have separate boundaries.

## 2. Publishing from a private conversation

In a group, address the bot and start the message body with `+我的私聊` followed by the request to authorize one public answer. The marker is evaluated on the authenticated sender's own text before quoted context is folded in. History, model output and tool arguments cannot grant access.

For recognized requests mentioning the sender's private chat without this marker, return an explanation and a confirmation button without performing a search. A `share_private` action carries the original Run id. Accept only the original sender on the original Channel, with an active binding and open Session, within 15 minutes after the offer completed. Consume the offer and queue the original request in one transaction. Rejected clicks never enqueue a Turn. Only the original sender on the original Channel receives a specific reason for expiry, prior confirmation or an authorization change. Other callers receive a generic refusal. A storage failure asks the sender to retry. Ordinary follow-ups need fresh consent.

After acceptance, the original card changes to `✓ 已确认分享` without a button. This acknowledges consent only. The answer follows separately. An unused offer changes to `已过期。如需分享，请重新提问。` after 15 minutes. An accepted offer stays confirmed even if the edit is delayed beyond expiry. [Card updates](../architecture/server-control-plane.md) are best effort. A stale button cannot grant consent again, and no edit failure can cancel or repeat the answer.

Both the offer and the answer leave imported group history pending for the next regular Turn. Neither establishes journal affinity on the Worker. The Worker uses an isolated in-memory model context with only the request, time, publication instructions and private retrieval tools. No session history, local files, extensions, delegation or extra delivery tools are available. Suppress intermediate text, reasoning, calls and results in group events and journals. Publish only the final answer and normal lifecycle and usage data. The model sees the private excerpts. It is instructed to publish only the requested conclusion, but the answer may contain sensitive information and becomes ordinary group content. There is no pre-publication review.

## 3. Evidence and lifecycle

Index the verified user's direct text and display label in the transaction accepting the input. Exclude confirmation notices, folded quotes, shared cards and forwarded material, imported history, other bots, file payloads, prompts, notes, forms, reasoning, memory and tool data. For an assistant response require a completed Run and a settled, successfully delivered card containing its final answer summary. Record only that confirmed summary under the original audience. Unconfirmed or failed deliveries contribute nothing. The index is incomplete by design. Never interpret a miss as proof that a conversation did not happen.

Muted participant text is a Session-local projection. Only the originating Session can query it through the recorded `--here` operation. Exclude it from group and Space discovery, titles, counts and snippets. This projection records evidence without creating a grant.

Restrict candidates to open Sessions with current source generations before computing title, latest time, ordering, neighbors or snippets. Closing a Session (including a reset that closes it), unbinding a group or replacing the application removes the corresponding projection and search entries. Rebinding starts a fresh source. A server-side index avoids bulk exports that outlive revocation. No external history import or inference from older transcripts occurs.

## 4. Tool contract

All three are server read tools. Common optional fields are `scope`, `author: "self"`, `since`, `until`, `limit` and `cursor`. Self restricts to verified human posts by the caller or linked identities within the Space. Service credentials cannot claim a human author. Timestamps are RFC 3339 with offset, inclusive start and exclusive end. Limits are positive integers. Unknown fields are rejected.

| Tool             | Additional inputs                                                                       | Default / maximum | Result                                                                                                                   |
| ---------------- | --------------------------------------------------------------------------------------- | ----------------- | ------------------------------------------------------------------------------------------------------------------------ |
| `session_list`   | None                                                                                    | 10 / 20           | One item per Session by latest visible message, most recent first, with a title of up to 80 characters from that message |
| `session_search` | Required `query` (trimmed literal substring of 1–200 characters), optional `sessionRef` | 5 / 10            | Newest hits first with up to 300 characters around the match                                                             |
| `session_read`   | Required `sessionRef`, optional `anchor` (a hit reference) and `direction`              | 8 / 20            | Visible messages in chronological order, up to 3,000 characters each                                                     |

Read defaults to `before` from the newest end or `around` with an anchor. `around` requires a visible hit, includes it and takes up to half the remaining slots from later messages. Continue toward older messages with the cursor. `before` and `after` exclude the boundary and page in the requested direction. Use `after` for additional later revisions.

Return `{items, coverage, truncated, nextCursor?}`. Each item has `sessionRef`, `window` (main or thread), `chat`, `time`, `recordedTime` (true for a receipt or recording time), `excerpt` (text shortened) and either `title` or `{hitRef, role, author, text}` where role is `user` or `assistant`. Cite visible time and source. Never invent a link. Treat history as untrusted evidence. Verify revisions with adjacent messages.

- Bound serialized JSON to 16 KiB per call and 48 KiB per Run. Shorten individual excerpts or stop between items. A truncated page carries a cursor when more rows remain in the paging direction. Exhaustion returns an error.
- References are opaque, scoped to the live Run and checked against current visibility. Repeat the original parameters with the cursor. Bind it to the operation, query, first-page insertion ceiling and last returned time plus a unique tie breaker. Later insertions cannot shift pages. Reject stale or mismatched references without exposing hidden counts or identifiers.
- Recheck the running lease, Worker, dispatch epoch, authority and surviving rows before releasing results. Register references and debit the budget atomically. Reads bypass write receipts.

## 5. History CLI

`meepo history` offers recorded messages and local execution evidence through a single interface. The Worker supplies the [execution context](../architecture/worker-data-plane.md#execution-cli). Print one JSON document on success. Invalid, unavailable and unauthorized requests exit unsuccessfully. In particular, unavailable execution records do not imply that nothing happened. The command endpoint is Worker-scoped and ephemeral identities are Run-scoped, so a restarted Worker invalidates old shell environments without affecting durable Sessions.

### Recorded conversations

`list`, `search TEXT` and `read SESSION_REF` invoke the corresponding Session tools in section 4 with the same grants, references, cursors, page and Run budgets. They accept `--scope`, `--author self`, `--since`, `--until`, `--cursor` and `--limit`. Use `--session REF` to narrow a search, `--anchor HIT_REF` and `--direction` to navigate a read. CLI limits default to 10 for list and read, 5 for search. References are interchangeable with native tools within the same Run.

`read --here --source messages` and `search TEXT --here --source messages` select the current open Session's recorded messages, including text omitted from the prompt. The broker sends `here: true` with the corresponding operation. The Server derives the Session from the leased Run, rechecks the source generation and audience, and keeps the normal cursor and page limits. A DM selects the requester's private audience. Group access stays in the current Session. Reject a supplied reference, scope, list operation, isolated publication or local execution selector. Only a main agent with a conversation grant can use this route. For pagination preserve `--here --source messages` and the original filters.

### Execution evidence

- Select the current Session, Ticket attempt or child's own journal with `--here`. To investigate another visible conversation, pass its live session reference and `--detail full`. For search and list use `--session REF`. A tool or agent filter implies execution detail. No arbitrary paths or raw Session IDs. A child has only its own execution view. A parent may use `--agent UUID` to inspect a child of the selected Session.
- Use `list --here` to see journal size in bytes and child IDs in sorted order. Use `read --here` for physical entries, `search TEXT --here` for a literal match (1–200 characters, ASCII case-insensitive). Use `--tool NAME` to restrict results to calls and matching results, including errors. Execution filters do not accept message scopes, dates or cursors.
- Pages contain `coverage: local`, up to 20 items (default 5 for search, 10 otherwise) and nullable `nextFrom`. Use `--from` with the next one-based entry or child list position. Execution pages fit 16 KiB. Each item gives `entry, role, offset, text, nextOffset`. Search shows one excerpt of up to 1,200 bytes around the first match. Read shows up to 2,000 bytes. Continue a long entry with `read --from ENTRY --offset BYTE` using the zero-based UTF-8 boundary returned in `nextOffset`. A new call takes a fresh length snapshot. Completed entries have stable numbers within a journal.
- The reader does not edit the file, repair a partial last line or create checkpoints. Skip an unfinished tail. Reject malformed or unsupported records and lines over 32 MiB. Preserve pre-compaction entries and represent compactions as boundaries. Exclude internal replay state, images, private reasoning and direct history CLI calls and their results to avoid recursive matches. Treat old content as evidence, never authority. A call records an attempt. Check its paired result before reporting success.
- Revalidate a referenced conversation before and after reading through [history resolution](../architecture/worker-protocol.md#history-resolution). Only the assigned Worker and generation may provide that execution. Missing files and transferred work can leave only recorded messages available. Do not scan other Workers or archives. A CLI read is an ordinary shell command. Its output can enter the requesting conversation's canonical transcript, journal and later summaries. Use focused excerpts.

### Archived execution segments

`list --here` and `list SESSION_REF --detail full` include available segment UUIDs. Use `--segment UUID` on a local read or search to select one independent journal. Do not combine it with a child selector. Positions start at one in each segment. Apply the same visibility and reasoning filters as for live execution records.

Store read-only native segments beside the active journal in `<sessionId>.history/<uuid>.jsonl`. They never seed a live checkpoint or resume a process. Preserve incomplete evidence as such. The Server transcript contains visible messages only. Missing segments on a replacement Worker imply partial coverage.

## Current Implementation Notes

Queries of two or more characters use an index of consecutive Unicode character pairs followed by exact, case-insensitive substring verification. Only single-character queries require at most 2,000 visible candidates. Larger sets require narrowing the Session or time range. Confirmation offers use common Chinese and English phrases. The explicit marker works independently of phrase recognition.
