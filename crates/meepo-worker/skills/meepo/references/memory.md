# Space memory

For a lasting convention or verified fact, look for the existing entry first. For who said something or what ran, use the history chapter. Memory is shared even when the request came from a private chat. Keep credentials and private material out.

- Search with `memory_search` or browse a known prefix with `memory_list`. Inspect partial matches and follow the returned cursor with the same filters. Read the source with `memory_read`. For long entries, use the snippet's byte offset and length, or continue with `nextOffset`. Check the revision across pages.
- Follow this Space's naming and approval rules. Prefer one authoritative entry per fact. Use a short description and keywords for other ways people might search. Pinning affects ranking only.
- Use `memory_edit` with the current `expected_revision` and a unique `old_text` for a local change. An empty old text appends. Use `memory_write` for a complete entry, with revision zero only for creation. On conflict, reread and reconcile. Never overwrite an entry with one page of its content.

A scheduled instruction or scheduled Ticket objective can declare a required note as `@memory(path)`. Space instructions and static event instructions also support this. The task captures paths at trigger time and resolves current bodies at preparation. Ordinary chat, note bodies and tool output cannot introduce further references. Each scope has a budget of 16 paths and 16 KiB of complete bodies. Keep large logs on demand. Verify missing evidence before any dependent action.
