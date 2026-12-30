-- External accounts are independent of membership and message visibility.
CREATE TABLE access_origins(subject TEXT PRIMARY KEY,principal TEXT NOT NULL,channel TEXT,sender TEXT);
CREATE TABLE access_policy(space TEXT NOT NULL REFERENCES spaces(id) ON DELETE CASCADE, provider TEXT NOT NULL,
 enabled INTEGER NOT NULL,shared_read INTEGER NOT NULL,shared_write INTEGER NOT NULL,allow_exec INTEGER NOT NULL,
 PRIMARY KEY(space,provider));
CREATE TABLE access_connections(id TEXT PRIMARY KEY,owner TEXT NOT NULL,provider TEXT NOT NULL,account TEXT NOT NULL,
 label TEXT NOT NULL,sealed BLOB NOT NULL,revision INTEGER NOT NULL,UNIQUE(owner,provider,account));
CREATE TABLE access_grants(id TEXT PRIMARY KEY,space TEXT NOT NULL REFERENCES spaces(id) ON DELETE CASCADE,
 owner TEXT NOT NULL,provider TEXT NOT NULL,connection TEXT REFERENCES access_connections(id),allow_exec INTEGER NOT NULL,
 UNIQUE(space,owner,provider));
CREATE TABLE access_audit(id INTEGER PRIMARY KEY,space TEXT NOT NULL,owner TEXT NOT NULL,provider TEXT NOT NULL,
 worker TEXT NOT NULL,command TEXT NOT NULL,operation TEXT NOT NULL,outcome TEXT NOT NULL,at INTEGER NOT NULL);
CREATE INDEX access_recent ON access_audit(space,at);
CREATE TABLE access_pending(run TEXT PRIMARY KEY REFERENCES runs(id) ON DELETE CASCADE,provider TEXT NOT NULL,
 principal TEXT NOT NULL,armed INTEGER NOT NULL DEFAULT 0,requires_exec INTEGER NOT NULL DEFAULT 0,expires INTEGER NOT NULL,notified INTEGER NOT NULL DEFAULT 0);
CREATE TABLE access_adapters(worker TEXT PRIMARY KEY REFERENCES workers(id) ON DELETE CASCADE,inventory TEXT NOT NULL);
CREATE TABLE access_pins(run TEXT NOT NULL REFERENCES runs(id) ON DELETE CASCADE,provider TEXT NOT NULL,
 grant_id TEXT NOT NULL,PRIMARY KEY(run,provider));
CREATE TRIGGER access_cleanup AFTER UPDATE OF status ON runs WHEN new.status NOT IN ('queued','dispatched','running') BEGIN
 DELETE FROM access_pins WHERE run=new.id;
END;
CREATE TRIGGER access_superseded AFTER INSERT ON runs WHEN new.session_id IS NOT NULL BEGIN
 DELETE FROM access_pending WHERE run IN (SELECT id FROM runs WHERE session_id=new.session_id);
END;
CREATE TRIGGER access_space_removed BEFORE DELETE ON spaces BEGIN
 DELETE FROM access_grants WHERE space=old.id;
 DELETE FROM access_connections WHERE owner='space:'||old.id;
END;
CREATE TRIGGER access_started AFTER UPDATE OF status ON runs WHEN new.status='running' AND old.status<>'running' BEGIN
 INSERT OR IGNORE INTO access_pins
 SELECT new.id,g.provider,g.id FROM access_grants g WHERE g.space=new.space_id
 AND (g.owner=(SELECT principal FROM access_origins WHERE subject=new.id)
 OR (g.owner='space:'||new.space_id AND NOT EXISTS
 (SELECT 1 FROM access_grants m JOIN access_origins o ON m.owner=o.principal
 WHERE o.subject=new.id AND m.space=g.space AND m.provider=g.provider)));
END;
CREATE INDEX access_pending_expiry ON access_pending(expires);
