-- The instruction-file marker lines (a JSON array) of everything a summary stands for, so a
-- worker that starts from the summary can still carry the project instructions it replaced.
ALTER TABLE session_compactions ADD COLUMN instruction_markers TEXT NOT NULL DEFAULT '[]';
