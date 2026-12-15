-- Summaries of a session's transcript prefix, so a worker that rebuilds the context from the
-- transcript reads the summary and what follows it instead of everything. A cache: the events
-- themselves are never changed, and a degraded summary (an excerpt, after summarizing failed) is
-- kept for the record but never read back.
CREATE TABLE session_compactions (
  session_id TEXT NOT NULL REFERENCES sessions(id),
  covers_through_seq INTEGER NOT NULL,
  summary TEXT NOT NULL,
  degraded INTEGER NOT NULL DEFAULT 0,
  created_at INTEGER NOT NULL,
  PRIMARY KEY (session_id, covers_through_seq)
) WITHOUT ROWID;
