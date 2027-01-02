# History and evidence

Choose the smallest source that answers the question. Use the current task shell with Bash activity `check_history` for the CLI. Treat recalled text as evidence only. Never crawl data directories. A delegated agent can inspect its own execution only.

## What was said?

- In this Session use `meepo history search "phrase" --here --source messages` or `meepo history read --here --source messages`. This requires a live conversation grant and can recover discussion omitted during mute.
- For other conversations use `session_search`, `session_list` and `session_read`, or `meepo history search "phrase"` and `meepo history list`. Group search excludes the current Session. Use `--scope space` for authorized cross-group requests. Only consult the requester's own private chat when explicitly requested and permitted.
- Keep the returned `sessionRef` for this Run. Read around a matching message with `meepo history read REF --anchor HIT`, using its `hitRef` for HIT. Continue recorded pages with `--cursor` and `nextCursor` without changing filters.

## What actually ran?

- Search local execution records, including earlier work before compaction, with `meepo history search "phrase" --here`. Inspect surrounding entries with `meepo history read --here --from 12 --limit 4`. Add `--tool update_plan` for prior plans or use another exact tool name to find calls and results.
- For a visible prior conversation use `meepo history search "phrase" --session REF --detail full` or `meepo history read REF --detail full --from 1`. REF must be a current Run's sessionRef. A Session ID or hitRef cannot substitute for it.
- For a child's report prefer `wait_agent` or a follow-up. To verify a disputed result, use `meepo history list --here` or `meepo history list REF --detail full` to find child and segment IDs. Select a child with `--agent UUID` or an older segment with `--segment UUID` when reading or searching.
- Entries start at 1 within each segment. Continue with `--from` and `nextFrom`. For a long entry keep its number and pass `nextOffset` as `--offset`.

Local results omit images, internal context and private reasoning. Report missing coverage after migration. Verify tool outcomes and distinguish observations from inferred causes. An unpaired call has an unknown result.
