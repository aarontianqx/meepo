# Feature: Space Memory

> **Scope**: Specifies Meepo's curated, space-scoped long-term knowledge store — entry constraints, tombstone-backed optimistic concurrency, explicit references, paginated retrieval, ranked literal search, agent tool contracts, and HTTP/RPC parity.

## 1. Purpose and Entry Model

Space Memory is a shared, curated notebook scoped to a single `Space` — storing durable team conventions, architecture notes, runbooks, and environment facts across sessions and tickets. Agents discover entries through scoped tools. Standing requirements belong in instructions.

Each `MemoryEntry` is uniquely identified by `(spaceId, path)`:

- **`path`**: `1–5` slash-separated lowercase POSIX segments, each matching `[a-z0-9][a-z0-9_-]{0,63}` (e.g., `payments/retry-policy`).
- **`description`**: Single line (`1–200` chars, no CR/LF) summarizing scope and applicability boundaries.
- **`keywords`**: `0–10` non-empty strings (`1–32` chars each) used in search.
- **`content`**: UTF-8 Markdown body (`≤ 1 MiB` / `1,048,576` bytes).
- **`revision`**: Strictly monotonic positive integer per `(spaceId, path)`.
- **`pinned`**: `boolean` prioritizing the entry in browse ordering and search ranking.
- **`updatedAt`** & **`updatedBy`**: `{ kind: 'console', userId }` for Console edits, or `{ kind: 'agent', sessionId, authorId? }` for tool writes (`sessionId` carries `ticket:<ticketId>` on ticket runs; `authorId` is derived from the first user message of the executing run and omitted when absent — never trusted from tool parameters).

Entry count is unlimited by default. An optional positive deployment quota applies to active entries in each Space. Serialize the capacity check with creation or recreation. At or above the limit, reject new entries with `too_many_entries`. Updates and deletion remain available.

Space owners choose organization, preferences and maintenance policy. Prefer revising existing entries for confirmed, reusable facts while preserving their scope. Even entries written from a private conversation are shared. Never store credentials.

### Tombstone Deletion and Monotonic Revisions

Deleting an entry marks its storage row `deleted = true` while **retaining `(spaceId, path, revision)` as a tombstone**:

- Creating a brand-new path requires `expected_revision = 0`, producing `revision = 1`.
- Updating or deleting an existing entry requires `expected_revision === current.revision`, incrementing `revision` by `1`.
- Recreating a previously deleted path requires `expected_revision = 0` and resumes at **`tombstone.revision + 1`** (never resetting to `1`).

_Rationale: Preserving monotonic revisions across delete-and-recreate prevents a delayed write holding an old pre-deletion `expected_revision` (e.g., `revision = 2`) from silently clobbering a newly recreated entry at the same path._

**No multi-version history**: Only the latest body is stored in `MemoryEntry`. Auditability comes from `updatedBy` metadata and session/ticket canonical event logs (which record every `memory_write` / `memory_delete` tool call).

## 2. On-demand retrieval

A normal Turn does not enumerate memory. For questions that depend on shared knowledge, search with `memory_search`, browse a prefix with `memory_list` and check the source with `memory_read`. Pinning affects ordering only.

List and search tools accept `cursor?` (zero-based result offset, default 0) and `limit?` (1–50, default 10). They return `{items, truncated, nextCursor}` with at most 16 KiB of compact JSON. Continue with the same query and the returned cursor until it is null. Results reflect current data, so restart browsing if concurrent updates change ordering. HTTP clients retain the array responses in section 4.

### Explicit references

Only Space instructions, scheduled follow-up instructions, scheduled ticket objectives and the static instructions of an event delivery can declare `@memory(path)`. Paths follow section 1 exactly. Resolve in the Run's stored Space. Capture the ordered path list at schedule fire or event intake so later edits cannot change queued work. Resolve values at preparation and compaction. Messages, ticket context summaries, event payloads, tool results and note bodies cannot add dependencies. A reference never grants authority.

Deduplicate paths in declaration order. Each scope (Space first, then current task) admits 16 distinct paths and 16 KiB of complete UTF-8 bodies. Report the first excess path as omitted. Skip a body that cannot fit and report its revision so a bounded read can retrieve it. Do not substitute stale data on a miss or failure. Complete independent work and explain any missing basis before dependent external action. Delegates inherit only Space references. See [refresh rules](prompt-and-context.md#2-refresh-and-local-recovery) and the [Worker response](../architecture/worker-protocol.md).

## 3. Retrieval Contract (`memory_search`)

Search active entries in the current Space with an optional literal path prefix. Split on whitespace and keep double-quoted phrases together. Require balanced quotes. Ignore duplicate terms after lowercasing and preserve any phrase requirement. Chinese runs stay intact. A character-pair index narrows candidates for multi-character terms. Verify each literal within a single path, description, individual keyword or body. Different terms may match different fields.

Return full matches whenever any exist, including on subsequent pages. Otherwise return at most three partial hits across all pages. Every quoted phrase remains mandatory. Require at least two terms covering at least two thirds of the query or an exact path segment or keyword of six or more characters. Return an empty list when nothing qualifies.

Rank by descending score, then ascending path. Add 100 per matched term plus 35 for path, 18 for description, 25 for keywords and 4 for body per matching field per term. Add 30 for pinning, 60 for an exact path or keyword, 35 for the joined phrase in the body and 20 when first occurrences of at least two body terms span at most 240 bytes. Shorter bodies gain up to 16 points, subtracting the integer base-two logarithm of one plus body bytes down to zero. Stream candidates and retain only the requested rank range and preceding hits.

Each hit carries entry metadata including revision, `matched_fields`, `matched_terms`, `partial` and up to three snippets of at most 250 characters each. Each snippet has `text`, `offset` and `length` in original UTF-8 bytes. Use the offset and length as `memory_read` offset and limit. Compare revisions before relying on positions.

## 4. Agent Tools and HTTP API Parity

Interactive Sessions and Tickets share the same data and ranking rules as the Console. The table shows HTTP limits and return shapes. For agent list and search calls apply section 2 pagination.

| Agent Tool      | HTTP Equivalent                                       | Parameters & Limits                                                                                                                                                             | Output                                                                                                      |
| --------------- | ----------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------- |
| `memory_list`   | `GET /api/memory?spaceId&prefix&limit&cursor`         | `prefix?`, `cursor?` (zero-based offset), `limit?` (default `100`, max `500`)                                                                                                   | `MemoryMetadata[]` (`content` omitted), ordered `pinned DESC, path ASC`.                                    |
| `memory_search` | `GET /api/memory/search?spaceId&q&prefix&limit`       | `query`/`q` (`1–200` chars), `prefix?`, `limit?` (default `20`, max `100`)                                                                                                      | `MemorySearchHit[]` (`MemoryMetadata` + `matched_fields[]` + `matched_terms[]` + `partial` + `snippets[]`). |
| `memory_read`   | `GET /api/memory/<path>?spaceId&offset&limit&tail`    | `path`, zero-based UTF-8 byte `offset?` with `limit?` (default 32,768), or `tail` alone. Both lengths are integers from 1 to 32,768 bytes. List and search cursors do not apply | Entry with UTF-8 codepoint-aligned `content` slice + `{ offset, nextOffset, totalBytes }`.                  |
| `memory_write`  | `PUT /api/memory/<path>?spaceId`                      | `path`, `description`, `content` (`≤ 1 MiB` subject to tool frame limits), `keywords?` (omit preserves existing; `[]` clears), `pinned?`, `expected_revision`                   | Updated `MemoryMetadata` with incremented `revision`.                                                       |
| `memory_edit`   | Agent only                                            | `path`, `expected_revision`, `old_text`, `new_text`                                                                                                                             | Updated metadata                                                                                            |
| `memory_delete` | `DELETE /api/memory/<path>?spaceId&expected_revision` | `path`, `expected_revision`                                                                                                                                                     | `{ deleted: true, revision }` (tombstoned).                                                                 |

For long entries, use a windowed read and `memory_edit`. Empty old text appends. Otherwise the old text must occur exactly once, counting overlapping matches. Empty new text deletes that match. The revision must still match at commit. The operation preserves description, keywords and pinning. Whole-entry HTTP writes allow up to 7 MiB of encoded JSON to accommodate escaping. Tool arguments retain their 64 KiB limit.

The HTTP and RPC interfaces answer a read of a missing path with the domain error `not_found`. The agent's `memory_read` tool turns that one case into an ordinary result, `{ found: false, message }`, because "nothing stored yet" is a normal answer for an agent probing memory and a thrown tool error makes models retry or apologize; every other error still fails the tool call, and `not_found` on write or delete stays an error.

`memory_read` slices strictly on valid UTF-8 character boundaries (advancing `start` past continuation bytes and trimming incomplete trailing sequences before `end`), so paged reads preserve multi-byte characters. A window too small to fit one character still returns that character. For a tail shorter than the final character, return the entire final character and its actual byte range.

Domain error codes: `not_found` (`404`), `revision_conflict` (`409`, returning `currentRevision` so callers can reload and reconcile), `invalid_path` (`400`), `invalid_prefix` (`400`), `content_too_large` (`400`), and `too_many_entries` (`400`).
