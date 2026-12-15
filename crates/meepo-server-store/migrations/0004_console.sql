-- Console surface: membership, a session-level transcript, multi-space enrollments, channels.

ALTER TABLE spaces ADD COLUMN required_tags TEXT NOT NULL DEFAULT '[]';
ALTER TABLE spaces ADD COLUMN bound_worker_id TEXT;
ALTER TABLE spaces ADD COLUMN updated_at INTEGER NOT NULL DEFAULT 0;
UPDATE spaces SET updated_at = created_at;

CREATE TABLE space_members (
  space_id TEXT NOT NULL REFERENCES spaces(id),
  user_id TEXT NOT NULL,
  role TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  PRIMARY KEY (space_id, user_id)
) WITHOUT ROWID;

CREATE INDEX space_members_user ON space_members(user_id);

ALTER TABLE sessions ADD COLUMN kind TEXT NOT NULL DEFAULT 'main';
ALTER TABLE sessions ADD COLUMN channel_id TEXT;
ALTER TABLE sessions ADD COLUMN chat_id TEXT NOT NULL DEFAULT '';
ALTER TABLE sessions ADD COLUMN thread_id TEXT NOT NULL DEFAULT '';
ALTER TABLE sessions ADD COLUMN closed_at INTEGER;
ALTER TABLE sessions ADD COLUMN last_active_at INTEGER NOT NULL DEFAULT 0;
UPDATE sessions SET last_active_at = created_at;

-- What users and operators see of a session: user messages and notes, and the content events of
-- its runs. `seq` is dense per session.
CREATE TABLE session_events (
  session_id TEXT NOT NULL REFERENCES sessions(id),
  seq INTEGER NOT NULL,
  type TEXT NOT NULL,
  payload TEXT NOT NULL,
  run_id TEXT,
  created_at INTEGER NOT NULL,
  PRIMARY KEY (session_id, seq)
) WITHOUT ROWID;

INSERT INTO session_events (session_id, seq, type, payload, run_id, created_at)
SELECT session_id,
       ROW_NUMBER() OVER (PARTITION BY session_id ORDER BY seq),
       CASE role WHEN 'user' THEN 'user_message' ELSE 'assistant_text' END,
       CASE role
         WHEN 'user' THEN json_object('role', 'user', 'content', content)
         ELSE json_object('content', content)
       END,
       run_id,
       created_at
FROM mailbox;

DROP TABLE mailbox;

ALTER TABLE runs ADD COLUMN input_tokens INTEGER;
ALTER TABLE runs ADD COLUMN output_tokens INTEGER;
ALTER TABLE runs ADD COLUMN started_at INTEGER;
ALTER TABLE runs ADD COLUMN completed_at INTEGER;

-- An enrollment covers several spaces; the single `space_id` column becomes a link table.
CREATE TABLE enrollments_new (
  id TEXT PRIMARY KEY,
  token_hash TEXT NOT NULL UNIQUE,
  issued_by_user_id TEXT NOT NULL,
  label TEXT,
  worker_id TEXT UNIQUE,
  expires_at INTEGER,
  revoked_at INTEGER,
  created_at INTEGER NOT NULL,
  last_used_at INTEGER
);

INSERT INTO enrollments_new (id, token_hash, issued_by_user_id, worker_id, revoked_at, created_at)
SELECT id, token_hash, 'admin', worker_id, revoked_at, created_at FROM enrollments;

CREATE TABLE enrollment_spaces (
  enrollment_id TEXT NOT NULL REFERENCES enrollments_new(id),
  space_id TEXT NOT NULL REFERENCES spaces(id),
  PRIMARY KEY (enrollment_id, space_id)
);

INSERT INTO enrollment_spaces (enrollment_id, space_id) SELECT id, space_id FROM enrollments;

DROP TABLE enrollments;
ALTER TABLE enrollments_new RENAME TO enrollments;

CREATE INDEX enrollment_spaces_space ON enrollment_spaces(space_id);

CREATE TABLE channels (
  id TEXT PRIMARY KEY,
  kind TEXT NOT NULL,
  name TEXT NOT NULL,
  app_id TEXT NOT NULL UNIQUE,
  -- nonce || AES-256-GCM ciphertext, authenticated against the channel id
  app_secret BLOB NOT NULL,
  space_id TEXT NOT NULL REFERENCES spaces(id),
  allowed_open_ids TEXT NOT NULL,
  bound_chat_ids TEXT NOT NULL,
  updated_at INTEGER NOT NULL
);
