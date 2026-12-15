-- A queued turn absorbed into the earlier queued turn of its session when that one is dispatched.
ALTER TABLE runs ADD COLUMN merged_into_run_id TEXT;
