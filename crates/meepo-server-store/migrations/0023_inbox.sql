-- One durable order per channel. Terminal rows contain diagnostics only.
ALTER TABLE inbound_inbox RENAME TO legacy_inbox;
CREATE TABLE inbound_inbox (
  seq INTEGER PRIMARY KEY,
  channel_id TEXT NOT NULL, message_id TEXT NOT NULL,
  window TEXT NOT NULL, urgent INTEGER NOT NULL,
  event TEXT, received_at INTEGER NOT NULL, sent_at INTEGER NOT NULL, expires_at INTEGER NOT NULL,
  attempts INTEGER NOT NULL DEFAULT 0, next_at INTEGER NOT NULL DEFAULT 0,
  outcome TEXT NOT NULL DEFAULT 'pending', reason TEXT,
  UNIQUE(channel_id,message_id)
);
INSERT INTO inbound_inbox(channel_id,message_id,window,urgent,event,received_at,sent_at,expires_at)
 SELECT channel_id,message_id,json_array(json_extract(event,'$.message.chat_id'),
 CASE WHEN json_extract(event,'$.message.chat_type')='p2p' THEN json_extract(event,'$.sender.sender_id.open_id')
 ELSE coalesce(json_extract(event,'$.message.thread_id'),'_group') END),
 0,event,received_at,coalesce(CAST(json_extract(event,'$.message.create_time') AS INTEGER),received_at),received_at+86400000
 FROM legacy_inbox ORDER BY received_at,message_id;
DROP TABLE legacy_inbox;
CREATE INDEX inbox_order ON inbound_inbox(channel_id,window,urgent,seq) WHERE event IS NOT NULL;
CREATE INDEX inbox_due ON inbound_inbox(channel_id,urgent,next_at) WHERE event IS NOT NULL;
CREATE TABLE window_fences (
 channel_id TEXT NOT NULL, window TEXT NOT NULL, sent_at INTEGER NOT NULL, seq INTEGER NOT NULL,
 PRIMARY KEY(channel_id,window)
);
