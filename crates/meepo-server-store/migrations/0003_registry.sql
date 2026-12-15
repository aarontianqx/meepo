-- The model registry: providers hold the endpoint and the encrypted key, entries hold the
-- capabilities. The flat `models` table of the first schema is replaced.
DROP TABLE models;

UPDATE spaces SET model_id = NULL;

ALTER TABLE spaces ADD COLUMN thinking_level TEXT;

CREATE TABLE providers (
  id TEXT PRIMARY KEY,
  name TEXT NOT NULL UNIQUE,
  kind TEXT NOT NULL,
  base_url TEXT NOT NULL,
  -- nonce || AES-256-GCM ciphertext, authenticated against the provider id
  api_key BLOB NOT NULL,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
);

CREATE TABLE model_entries (
  id TEXT PRIMARY KEY,
  provider_id TEXT NOT NULL REFERENCES providers(id),
  model TEXT NOT NULL,
  image_input INTEGER NOT NULL,
  context_window INTEGER NOT NULL,
  max_tokens INTEGER NOT NULL,
  -- JSON array of 'low' | 'high' | 'max'
  reasoning_efforts TEXT NOT NULL,
  default_effort TEXT,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
);

CREATE TABLE settings (
  key TEXT PRIMARY KEY,
  value TEXT NOT NULL
);
