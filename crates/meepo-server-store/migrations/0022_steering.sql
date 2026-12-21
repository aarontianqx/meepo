ALTER TABLE runs ADD COLUMN input_batch TEXT;
CREATE INDEX runs_input_batch ON runs(merged_into_run_id,input_batch);
