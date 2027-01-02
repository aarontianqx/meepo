-- Source identity is immutable. Pausing stops delivery but keeps the incoming stream durable.
CREATE TABLE event_sources (
    id text PRIMARY KEY,
    space_id text NOT NULL REFERENCES spaces(id) ON DELETE CASCADE,
    namespace text NOT NULL,
    mode text NOT NULL DEFAULT 'active' CHECK (mode IN ('active','paused','disabled')),
    audience text NOT NULL DEFAULT 'members' CHECK (audience IN ('members','references','all')),
    revision bigint NOT NULL DEFAULT 1,
    UNIQUE (space_id, id)
);
CREATE TABLE event_routes (
    source_id text NOT NULL REFERENCES event_sources(id) ON DELETE CASCADE,
    route text NOT NULL,
    window_id text NOT NULL UNIQUE REFERENCES windows(id) ON DELETE CASCADE,
    PRIMARY KEY (source_id, route)
);
CREATE TABLE event_deliveries (
    memory_paths text[] NOT NULL DEFAULT '{}',
    source_id text NOT NULL REFERENCES event_sources(id) ON DELETE CASCADE,
    delivery text NOT NULL,
    route text NOT NULL,
    busy text NOT NULL CHECK (busy IN ('wait','steer','if_idle')),
    merge_key text,
    prompt text NOT NULL,
    run_id text REFERENCES runs(id) ON DELETE CASCADE,
    check_completion boolean NOT NULL,
    outcome text,
    created_at bigint NOT NULL,
    ordinal bigint GENERATED ALWAYS AS IDENTITY,
    PRIMARY KEY (source_id,delivery)
);
CREATE INDEX event_pending ON event_deliveries (source_id,ordinal) WHERE outcome IS NULL;
CREATE INDEX event_by_run ON event_deliveries (run_id);
CREATE TABLE event_corrections (
    run_id text PRIMARY KEY REFERENCES runs(id) ON DELETE CASCADE,
    batch_id text NOT NULL,
    prompt text NOT NULL
);
CREATE TABLE event_calls (
    run_id text NOT NULL REFERENCES runs(id) ON DELETE CASCADE,
    call_id text NOT NULL,
    binding text NOT NULL,
    result jsonb NOT NULL,
    PRIMARY KEY(run_id,call_id)
);
