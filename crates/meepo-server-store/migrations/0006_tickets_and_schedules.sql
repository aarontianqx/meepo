-- Tickets, schedules and webhooks. A run now belongs to a session (a turn) or to a ticket (an
-- attempt), so `runs.session_id` becomes nullable; SQLite cannot relax a column in place, so the
-- table is rebuilt. This migration runs with foreign keys off (see `Db::migrate`).

CREATE TABLE tickets (
  id TEXT PRIMARY KEY,
  space_id TEXT NOT NULL REFERENCES spaces(id),
  title TEXT NOT NULL,
  objective TEXT NOT NULL,
  context_summary TEXT,
  required_tags TEXT NOT NULL,
  origin_session_id TEXT REFERENCES sessions(id),
  idempotent INTEGER NOT NULL DEFAULT 0,
  status TEXT NOT NULL,
  attempt INTEGER NOT NULL DEFAULT 0,
  terminal_reason TEXT,
  assigned_worker_id TEXT,
  result_summary TEXT,
  -- start of the latest pending interval; the 24 hour unclaimed clock runs from it
  pending_since INTEGER NOT NULL,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL,
  completed_at INTEGER
);

CREATE INDEX tickets_space ON tickets(space_id, created_at DESC);
CREATE INDEX tickets_status ON tickets(status, pending_since);

CREATE TABLE runs_new (
  id TEXT PRIMARY KEY,
  space_id TEXT NOT NULL REFERENCES spaces(id),
  session_id TEXT REFERENCES sessions(id),
  ticket_id TEXT REFERENCES tickets(id),
  attempt INTEGER NOT NULL DEFAULT 1,
  prompt TEXT NOT NULL,
  status TEXT NOT NULL,
  worker_id TEXT,
  dispatch_epoch INTEGER NOT NULL DEFAULT 0,
  lease_expires_at INTEGER NOT NULL DEFAULT 0,
  acked_seq INTEGER NOT NULL DEFAULT 0,
  error_code TEXT,
  input_tokens INTEGER,
  output_tokens INTEGER,
  created_at INTEGER NOT NULL,
  started_at INTEGER,
  completed_at INTEGER,
  updated_at INTEGER NOT NULL,
  -- the prompt a ticket attempt rendered; a session keeps its latest on the session instead
  prompt_snapshot TEXT,
  CHECK ((session_id IS NULL) <> (ticket_id IS NULL))
);

INSERT INTO runs_new (id, space_id, session_id, prompt, status, worker_id, dispatch_epoch,
                      lease_expires_at, acked_seq, error_code, input_tokens, output_tokens,
                      created_at, started_at, completed_at, updated_at)
SELECT id, space_id, session_id, prompt, status, worker_id, dispatch_epoch, lease_expires_at,
       acked_seq, error_code, input_tokens, output_tokens, created_at, started_at, completed_at,
       updated_at
FROM runs;

DROP TABLE runs;
ALTER TABLE runs_new RENAME TO runs;

CREATE INDEX runs_status ON runs(status);
CREATE INDEX runs_session ON runs(session_id, status);
CREATE INDEX runs_ticket ON runs(ticket_id, attempt);

-- One note per terminal outcome of a ticket attempt, so a retried transaction cannot tell the
-- origin session twice.
CREATE TABLE ticket_receipts (
  ticket_id TEXT NOT NULL REFERENCES tickets(id),
  attempt INTEGER NOT NULL,
  status TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  PRIMARY KEY (ticket_id, attempt, status)
) WITHOUT ROWID;

CREATE TABLE schedules (
  id TEXT PRIMARY KEY,
  space_id TEXT NOT NULL REFERENCES spaces(id),
  timing TEXT NOT NULL,
  action TEXT NOT NULL,
  status TEXT NOT NULL,
  created_by_user_id TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  last_fired_at INTEGER,
  -- the target of a `resume_session` action, for the per-session cap and the close cascade
  session_id TEXT REFERENCES sessions(id)
);

CREATE INDEX schedules_space ON schedules(space_id);
CREATE INDEX schedules_session ON schedules(session_id, status);

CREATE TABLE schedule_fires (
  schedule_id TEXT NOT NULL REFERENCES schedules(id),
  fired_at INTEGER NOT NULL,
  coalesced_count INTEGER NOT NULL,
  stale INTEGER NOT NULL,
  PRIMARY KEY (schedule_id, fired_at)
) WITHOUT ROWID;

-- At most one webhook token per space, kept as a hash.
CREATE TABLE webhook_tokens (
  space_id TEXT PRIMARY KEY REFERENCES spaces(id),
  token_hash TEXT NOT NULL,
  created_at INTEGER NOT NULL
);

-- The idempotency ledger of webhook ticket requests, swept after 30 days.
CREATE TABLE webhook_requests (
  space_id TEXT NOT NULL REFERENCES spaces(id),
  key TEXT NOT NULL,
  fingerprint TEXT NOT NULL,
  ticket_id TEXT NOT NULL REFERENCES tickets(id),
  created_at INTEGER NOT NULL,
  PRIMARY KEY (space_id, key)
) WITHOUT ROWID;

CREATE INDEX webhook_requests_age ON webhook_requests(created_at);
