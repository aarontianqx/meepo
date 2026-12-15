-- Chat events accepted from a platform and not yet handled. A row is written before the event is
-- acknowledged and removed once it is handled, so a crash in between loses nothing; the rest are
-- replayed on the next start.
CREATE TABLE inbound_inbox (
  channel_id TEXT NOT NULL,
  message_id TEXT NOT NULL,
  event TEXT NOT NULL,
  received_at INTEGER NOT NULL,
  PRIMARY KEY (channel_id, message_id)
) WITHOUT ROWID;

CREATE INDEX inbound_inbox_age ON inbound_inbox(received_at);
