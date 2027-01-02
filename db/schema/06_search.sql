-- Filter candidates by consecutive Unicode pairs. Always verify the literal in the
-- original field: an array does not encode order, multiplicity or field boundaries.
CREATE FUNCTION search_pairs(input text) RETURNS text[]
LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE AS $$
    SELECT COALESCE(array_agg(ch || following) FILTER (WHERE following IS NOT NULL), '{}')
    FROM (
        SELECT ch, lead(ch) OVER (ORDER BY n) AS following
        FROM unnest(string_to_array(lower(input), NULL)) WITH ORDINALITY AS chars(ch, n)
    ) AS adjacent
$$;

-- Reconstructing all pairs for every row is expensive even on small tables of long notes.
CREATE FUNCTION memory_terms(path text, description text, keywords jsonb, content text)
RETURNS text[] LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE COST 5000
    RETURN search_pairs(concat_ws(' ', path, description,
        (SELECT string_agg(value, ' ') FROM jsonb_array_elements_text(keywords)), content));

CREATE INDEX visible_pairs ON visible_messages USING gin (search_pairs(body));
CREATE INDEX memory_pairs ON memory_entries USING gin
    (memory_terms(path, description, keywords, content)) WHERE NOT deleted;
CREATE INDEX session_queue ON runs(session_id, manual_compact DESC, ordinal) WHERE status = 'queued';
CREATE UNIQUE INDEX active_session_run ON runs(session_id) WHERE status IN ('running', 'dispatched');
CREATE UNIQUE INDEX ticket_attempt ON runs(ticket_id, attempt) WHERE ticket_id IS NOT NULL;
CREATE INDEX session_turns ON runs(session_id, ordinal);
CREATE INDEX visible_by_session ON visible_messages(session_id, id);
CREATE INDEX pending_share_cards ON run_cards(channel_id, updated_at)
    WHERE settled AND state @> '{"offerShare":true}';

COMMENT ON COLUMN runs.ordinal IS 'Stable queue tie-breaker within a session, independent of wall time.';
COMMENT ON COLUMN sessions.workspace_epoch IS 'Worker-local directory incarnation retained across restarts.';
COMMENT ON TABLE visible_messages IS 'Searchable projection. Losing a source revokes access to its messages.';
COMMENT ON TABLE access_pins IS 'Grant identifiers frozen at execution start, never live credentials.';
COMMENT ON COLUMN search_authority.subject_id IS 'Run, ticket or schedule whose original authority bounds later access.';
COMMENT ON COLUMN session_events.seq IS 'Per-session replay position. Millisecond timestamps are not unique.';
