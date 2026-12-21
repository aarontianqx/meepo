-- Only explicitly received resources are registered. History has no grants.
CREATE TABLE session_attachments (
  session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
  reference TEXT NOT NULL,
  run_id TEXT NOT NULL REFERENCES runs(id) ON DELETE CASCADE,
  attachment TEXT NOT NULL,
  PRIMARY KEY(session_id,reference,run_id)
);
