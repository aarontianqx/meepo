ALTER TABLE sessions ADD COLUMN muted INTEGER NOT NULL DEFAULT 0;
ALTER TABLE runs ADD COLUMN manual_compact INTEGER NOT NULL DEFAULT 0;
ALTER TABLE runs ADD COLUMN card_model TEXT;
ALTER TABLE visible_messages ADD COLUMN local_only INTEGER NOT NULL DEFAULT 0;
CREATE UNIQUE INDEX queued_compaction ON runs(session_id) WHERE status='queued' AND manual_compact=1;
