ALTER TABLE spaces ADD COLUMN description TEXT;
ALTER TABLE spaces ADD COLUMN instructions TEXT;
ALTER TABLE spaces ADD COLUMN timezone TEXT NOT NULL DEFAULT 'UTC';
ALTER TABLE spaces ADD COLUMN prompt_preset TEXT NOT NULL DEFAULT 'general';
ALTER TABLE spaces ADD COLUMN repo_url TEXT NOT NULL DEFAULT '';
ALTER TABLE spaces ADD COLUMN default_branch TEXT NOT NULL DEFAULT 'main';

-- The identity block and timezone a session froze at its first prompt, as JSON.
ALTER TABLE sessions ADD COLUMN identity TEXT;
-- The latest system prompt a worker reported rendering, as JSON, for audit.
ALTER TABLE sessions ADD COLUMN prompt_snapshot TEXT;
