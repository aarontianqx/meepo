CREATE UNIQUE INDEX channel_platform ON channels(space_id, kind);

-- A schedule follows the Channel. Only a single execution pins its application.
CREATE TABLE run_applications(
  run TEXT NOT NULL REFERENCES runs(id) ON DELETE CASCADE,
  kind TEXT NOT NULL, channel TEXT NOT NULL, app TEXT NOT NULL,
  PRIMARY KEY(run, kind)
);
CREATE TRIGGER run_application_start AFTER UPDATE OF status ON runs
WHEN new.status='running' AND old.status<>'running' BEGIN
  INSERT OR REPLACE INTO run_applications SELECT new.id,kind,id,app_id
    FROM channels WHERE space_id=new.space_id;
END;
CREATE TRIGGER run_application_stop AFTER UPDATE OF status ON runs
WHEN old.status='running' AND new.status<>'running' BEGIN
  DELETE FROM run_applications WHERE run=new.id;
END;
