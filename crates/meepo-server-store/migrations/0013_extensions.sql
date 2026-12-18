CREATE TABLE extension_bindings (
 space_id TEXT NOT NULL REFERENCES spaces(id) ON DELETE CASCADE,
 alias TEXT NOT NULL, revision INTEGER NOT NULL, installation TEXT, export TEXT, credential BLOB,
 PRIMARY KEY(space_id,alias)
) WITHOUT ROWID;
CREATE TABLE extension_changes (
 space_id TEXT NOT NULL REFERENCES spaces(id) ON DELETE CASCADE, alias TEXT NOT NULL,
 revision INTEGER NOT NULL, actor TEXT NOT NULL, changed_at INTEGER NOT NULL, installation TEXT, export TEXT,
 PRIMARY KEY(space_id,alias,revision)
) WITHOUT ROWID;
CREATE TABLE extension_calls (
 run_id TEXT NOT NULL REFERENCES runs(id) ON DELETE CASCADE, call_id TEXT NOT NULL,
 binding TEXT NOT NULL, alias TEXT NOT NULL, result TEXT, error TEXT, elapsed_ms INTEGER, started_at INTEGER NOT NULL,
 PRIMARY KEY(run_id,call_id)
) WITHOUT ROWID;
CREATE INDEX extension_calls_alias ON extension_calls(alias,started_at);
