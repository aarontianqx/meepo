ALTER TABLE extension_calls ADD COLUMN queued_ms INTEGER;
ALTER TABLE extension_calls ADD COLUMN truncated INTEGER NOT NULL DEFAULT 0;
