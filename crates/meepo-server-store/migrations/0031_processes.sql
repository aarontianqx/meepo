ALTER TABLE workers ADD COLUMN processes TEXT NOT NULL DEFAULT '[]';

CREATE TABLE process_receipts (
    worker_id TEXT NOT NULL,
    process_id TEXT NOT NULL,
    wake_id TEXT NOT NULL REFERENCES runs(id) ON DELETE CASCADE,
    PRIMARY KEY(worker_id, process_id)
);
CREATE INDEX process_wakes ON process_receipts(wake_id);
