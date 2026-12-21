ALTER TABLE sessions ADD COLUMN title TEXT;
ALTER TABLE sessions ADD COLUMN chat_label TEXT;
ALTER TABLE sessions ADD COLUMN author TEXT;
ALTER TABLE sessions ADD COLUMN preview_kind TEXT;
ALTER TABLE sessions ADD COLUMN revision INTEGER NOT NULL DEFAULT 0;
CREATE INDEX session_recent ON sessions(space_id,last_active_at DESC,id);
CREATE INDEX session_revisions ON sessions(revision);
CREATE INDEX space_revisions ON sessions(space_id,revision);
CREATE INDEX session_preview ON session_events(session_id,type,seq);
CREATE INDEX session_work ON runs(session_id,status);
CREATE INDEX schedule_target ON schedules(session_id,status);
CREATE TRIGGER session_created AFTER INSERT ON sessions BEGIN
 UPDATE sessions SET revision=(SELECT max(revision)+1 FROM sessions) WHERE id=NEW.id;
END;
CREATE TRIGGER session_changed AFTER UPDATE OF last_active_at,closed_at,bound_worker_id ON sessions BEGIN
 UPDATE sessions SET revision=(SELECT max(revision)+1 FROM sessions) WHERE id=NEW.id;
END;
CREATE TRIGGER session_status AFTER UPDATE OF status ON runs WHEN NEW.session_id IS NOT NULL AND OLD.status<>NEW.status BEGIN
 UPDATE sessions SET revision=(SELECT max(revision)+1 FROM sessions) WHERE id=NEW.session_id;
END;
ALTER TABLE channels ADD COLUMN connected INTEGER NOT NULL DEFAULT 0;
ALTER TABLE spaces ADD COLUMN first_success INTEGER NOT NULL DEFAULT 0;
UPDATE spaces SET first_success=1 WHERE id IN (SELECT space_id FROM runs WHERE status='completed' AND session_id IS NOT NULL
 UNION SELECT space_id FROM tickets WHERE status='completed');
CREATE TRIGGER first_interaction AFTER UPDATE OF status ON runs WHEN NEW.session_id IS NOT NULL AND NEW.status='completed' BEGIN
 UPDATE spaces SET first_success=1 WHERE id=NEW.space_id AND first_success=0;
END;
CREATE TRIGGER first_ticket AFTER UPDATE OF status ON tickets WHEN NEW.status='completed' BEGIN
 UPDATE spaces SET first_success=1 WHERE id=NEW.space_id AND first_success=0;
END;
