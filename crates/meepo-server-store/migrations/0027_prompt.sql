ALTER TABLE spaces DROP COLUMN prompt_preset;
ALTER TABLE spaces DROP COLUMN repo_url;
ALTER TABLE spaces DROP COLUMN default_branch;
ALTER TABLE sessions DROP COLUMN prompt_snapshot;
ALTER TABLE runs DROP COLUMN prompt_snapshot;
-- Retain the original clock but discard rendered instructions and repository hints.
UPDATE sessions SET identity = json_remove(identity, '$.base') WHERE identity IS NOT NULL;
ALTER TABLE session_compactions DROP COLUMN instruction_markers;
