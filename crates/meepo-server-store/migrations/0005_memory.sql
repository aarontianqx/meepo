-- Space memory. A deleted entry stays as a tombstone (`deleted = 1`, empty content) so its
-- revision never restarts; the trigram index makes substring search work for CJK text too.
CREATE TABLE memory_entries (
  space_id TEXT NOT NULL REFERENCES spaces(id),
  path TEXT NOT NULL,
  description TEXT NOT NULL,
  keywords TEXT NOT NULL,
  content TEXT NOT NULL,
  revision INTEGER NOT NULL,
  pinned INTEGER NOT NULL,
  updated_at INTEGER NOT NULL,
  updated_by TEXT NOT NULL,
  deleted INTEGER NOT NULL DEFAULT 0,
  UNIQUE (space_id, path)
);

CREATE VIRTUAL TABLE memory_fts USING fts5(
  path, description, keywords, content,
  content = 'memory_entries', content_rowid = 'rowid', tokenize = 'trigram'
);

CREATE TRIGGER memory_insert AFTER INSERT ON memory_entries BEGIN
  INSERT INTO memory_fts (rowid, path, description, keywords, content)
  VALUES (new.rowid, new.path, new.description, new.keywords, new.content);
END;

CREATE TRIGGER memory_update AFTER UPDATE ON memory_entries BEGIN
  INSERT INTO memory_fts (memory_fts, rowid, path, description, keywords, content)
  VALUES ('delete', old.rowid, old.path, old.description, old.keywords, old.content);
  INSERT INTO memory_fts (rowid, path, description, keywords, content)
  VALUES (new.rowid, new.path, new.description, new.keywords, new.content);
END;

CREATE TRIGGER memory_delete AFTER DELETE ON memory_entries BEGIN
  INSERT INTO memory_fts (memory_fts, rowid, path, description, keywords, content)
  VALUES ('delete', old.rowid, old.path, old.description, old.keywords, old.content);
END;
