-- IM windows: where a session's replies attach, which chat messages became work, and the cards
-- that show runs.

ALTER TABLE sessions ADD COLUMN anchor_message_id TEXT;
ALTER TABLE sessions ADD COLUMN prewarm_card_id TEXT;

-- At most one open session per window. Console sessions have a thread id of their own.
CREATE UNIQUE INDEX sessions_window
  ON sessions(space_id, channel_id, chat_id, thread_id) WHERE closed_at IS NULL;

-- A message already turned into work or answered; swept after 7 days. Committed in the same
-- transaction as the work, so a redelivered event cannot repeat it.
CREATE TABLE processed_messages (
  channel_id TEXT NOT NULL,
  message_id TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  PRIMARY KEY (channel_id, message_id)
) WITHOUT ROWID;

CREATE INDEX processed_messages_age ON processed_messages(created_at);

-- Entries added to a transcript without a turn carry the platform's id, so an import repeated by
-- a retry adds nothing.
ALTER TABLE session_events ADD COLUMN external_id TEXT;
CREATE UNIQUE INDEX session_events_external
  ON session_events(session_id, external_id) WHERE external_id IS NOT NULL;

-- What a chat adapter remembers about the card of a run, so a restart continues the same card.
CREATE TABLE run_cards (
  run_id TEXT PRIMARY KEY REFERENCES runs(id),
  channel_id TEXT NOT NULL,
  settled INTEGER NOT NULL DEFAULT 0,
  state TEXT NOT NULL,
  updated_at INTEGER NOT NULL
);

CREATE INDEX run_cards_channel ON run_cards(channel_id, settled);
