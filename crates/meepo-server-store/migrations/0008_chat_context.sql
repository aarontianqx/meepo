-- Entries added to a transcript without a turn (imported thread history, other bots' messages,
-- the bot's own posts) reach the model in the prompt of the session's next turn. The turn that
-- carried an entry is remembered, so each entry is delivered once and a re-dispatched run
-- repeats its own prompt.
ALTER TABLE session_events ADD COLUMN history_only INTEGER NOT NULL DEFAULT 0;
ALTER TABLE session_events ADD COLUMN delivered_run_id TEXT;

CREATE INDEX session_events_undelivered
  ON session_events(session_id, seq) WHERE history_only = 1 AND delivered_run_id IS NULL;

-- Messages the bot posted on an agent's initiative (`ImSend`), recorded after the platform
-- accepted them. `delivered_session_id` is unset while the target window had no session.
CREATE TABLE bot_posts (
  idempotency_key TEXT PRIMARY KEY,
  channel_id TEXT NOT NULL,
  chat_id TEXT NOT NULL,
  sub_id TEXT NOT NULL,
  external_message_id TEXT NOT NULL,
  author TEXT NOT NULL,
  text TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  delivered_session_id TEXT
);

CREATE INDEX bot_posts_undelivered
  ON bot_posts(channel_id, chat_id, sub_id, created_at) WHERE delivered_session_id IS NULL;

-- Structured questions of agents. The status and the answer change together, and several people
-- may answer at once, so a question is a row with a conditional update, not replayed state.
-- `wake_owed` and `card_owed` record the side effects a resolution still has to carry out.
CREATE TABLE questions (
  id TEXT PRIMARY KEY,
  session_id TEXT NOT NULL REFERENCES sessions(id),
  run_id TEXT NOT NULL,
  idempotency_key TEXT NOT NULL UNIQUE,
  prompt TEXT NOT NULL,
  options TEXT NOT NULL,
  multi_select INTEGER NOT NULL,
  allow_other INTEGER NOT NULL,
  status TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  expires_at INTEGER NOT NULL,
  resolved_at INTEGER,
  answer TEXT,
  card_id TEXT NOT NULL,
  card_message_id TEXT NOT NULL,
  wake_owed INTEGER NOT NULL DEFAULT 0,
  card_owed INTEGER NOT NULL DEFAULT 0
);

-- At most one open question per session.
CREATE UNIQUE INDEX questions_one_open ON questions(session_id) WHERE status = 'open';
CREATE INDEX questions_expiry ON questions(expires_at) WHERE status = 'open';
CREATE INDEX questions_owed ON questions(status) WHERE wake_owed = 1 OR card_owed = 1;
