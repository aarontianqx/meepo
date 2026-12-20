-- Membership and IM links have separate lifetimes. Never revive a task by
-- assigning the same user name, binding or credential a second time.
ALTER TABLE space_members ADD COLUMN generation TEXT;
UPDATE space_members SET generation=lower(hex(randomblob(16)));
CREATE TRIGGER member_birth AFTER INSERT ON space_members BEGIN
  UPDATE space_members SET generation=lower(hex(randomblob(16)))
    WHERE space_id=new.space_id AND user_id=new.user_id;
END;
ALTER TABLE webhook_tokens ADD COLUMN search_grant TEXT;
CREATE TABLE im_people (
  id TEXT PRIMARY KEY,
  channel_id TEXT NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
  sender TEXT NOT NULL, display_name TEXT NOT NULL,
  member TEXT, link TEXT, UNIQUE(channel_id,sender)
);
CREATE TRIGGER unlink_member BEFORE DELETE ON space_members BEGIN
  UPDATE im_people SET member=NULL, link=NULL WHERE member=old.user_id
    AND channel_id IN (SELECT id FROM channels WHERE space_id=old.space_id);
END;
-- One source per group binding. An empty chat denotes this app's private windows.
CREATE TABLE search_sources (
  id TEXT PRIMARY KEY, channel_id TEXT NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
  chat TEXT NOT NULL, UNIQUE(channel_id,chat)
);
INSERT INTO search_sources SELECT lower(hex(randomblob(16))),id,'' FROM channels;
INSERT OR IGNORE INTO search_sources SELECT lower(hex(randomblob(16))),c.id,j.value
  FROM channels c,json_each(c.bound_chat_ids) j WHERE j.value<>'';
CREATE TRIGGER source_create AFTER INSERT ON channels BEGIN
  INSERT INTO search_sources VALUES(lower(hex(randomblob(16))),new.id,'');
  INSERT OR IGNORE INTO search_sources SELECT lower(hex(randomblob(16))),new.id,value FROM json_each(new.bound_chat_ids);
END;
CREATE TRIGGER source_change AFTER UPDATE ON channels BEGIN
  DELETE FROM im_people WHERE channel_id=old.id AND (old.app_id<>new.app_id OR old.space_id<>new.space_id);
  DELETE FROM search_sources WHERE channel_id=old.id AND
    (old.app_id<>new.app_id OR old.space_id<>new.space_id OR
      (chat<>'' AND chat NOT IN (SELECT value FROM json_each(new.bound_chat_ids))));
  INSERT OR IGNORE INTO search_sources VALUES(lower(hex(randomblob(16))),new.id,'');
  INSERT OR IGNORE INTO search_sources SELECT lower(hex(randomblob(16))),new.id,value FROM json_each(new.bound_chat_ids);
END;
CREATE TABLE search_authority (
  subject TEXT PRIMARY KEY, space TEXT NOT NULL REFERENCES spaces(id) ON DELETE CASCADE,
  source TEXT, person TEXT, link TEXT, member TEXT, generation TEXT, service TEXT,
  mode TEXT NOT NULL, request TEXT, used INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE visible_messages (
  id INTEGER PRIMARY KEY AUTOINCREMENT, source TEXT NOT NULL REFERENCES search_sources(id) ON DELETE CASCADE,
  session TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE, external TEXT NOT NULL,
  speaker TEXT, recipient TEXT, label TEXT NOT NULL, author TEXT NOT NULL,
  body TEXT NOT NULL, at INTEGER NOT NULL, recorded INTEGER NOT NULL,
  UNIQUE(source,external)
);
CREATE INDEX visible_scope ON visible_messages(source,at,id);
CREATE INDEX visible_session ON visible_messages(session,at,id);
CREATE VIRTUAL TABLE visible_fts USING fts5(body,content='visible_messages',content_rowid='id',tokenize='trigram');
CREATE TRIGGER message_add AFTER INSERT ON visible_messages BEGIN
  INSERT INTO visible_fts(rowid,body) VALUES(new.id,new.body);
END;
CREATE TRIGGER message_drop AFTER DELETE ON visible_messages BEGIN
  INSERT INTO visible_fts(visible_fts,rowid,body) VALUES('delete',old.id,old.body);
END;
CREATE TRIGGER session_hidden AFTER UPDATE OF closed_at ON sessions WHEN new.closed_at IS NOT NULL BEGIN
  DELETE FROM visible_messages WHERE session=new.id;
END;
CREATE TABLE search_refs (
  id TEXT PRIMARY KEY, run TEXT NOT NULL REFERENCES runs(id) ON DELETE CASCADE,
  kind TEXT NOT NULL, value TEXT NOT NULL, UNIQUE(run,kind,value)
);
CREATE TRIGGER refs_expire AFTER UPDATE OF status ON runs WHEN old.status='running' AND new.status<>'running' BEGIN
  DELETE FROM search_refs WHERE run=new.id;
END;
