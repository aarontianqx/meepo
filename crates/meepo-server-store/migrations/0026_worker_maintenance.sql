-- Execution authority ends at lease_expires_at. Recovery only reserves ownership.
ALTER TABLE runs ADD COLUMN recover_until INTEGER;
ALTER TABLE runs ADD COLUMN lease_span_ms INTEGER NOT NULL DEFAULT 45000;

CREATE TABLE worker_pauses (
    worker_id TEXT NOT NULL REFERENCES workers(id) ON DELETE CASCADE,
    scope TEXT NOT NULL CHECK (scope IN ('owner','admin','space')),
    space_id TEXT NOT NULL DEFAULT '',
    CHECK ((scope = 'space') = (space_id <> '')),
    PRIMARY KEY (worker_id, scope, space_id)
);

CREATE VIEW dispatch_spaces AS
SELECT e.worker_id, es.space_id, e.expires_at
FROM enrollments e JOIN enrollment_spaces es ON e.id = es.enrollment_id
WHERE e.revoked_at IS NULL AND NOT EXISTS (
    SELECT 1 FROM worker_pauses p WHERE p.worker_id = e.worker_id
      AND (p.space_id = '' OR p.space_id = es.space_id)
);

-- Only a heartbeat after the global pause can confirm local cleanup.
ALTER TABLE workers ADD COLUMN idle_confirmed INTEGER NOT NULL DEFAULT 0;
