ALTER TABLE schedules ADD COLUMN owner_session_id TEXT REFERENCES sessions(id);
ALTER TABLE schedules ADD COLUMN revision INTEGER NOT NULL DEFAULT 0;
ALTER TABLE schedules ADD COLUMN policy TEXT NOT NULL DEFAULT '{}';
ALTER TABLE schedules ADD COLUMN cursor INTEGER NOT NULL DEFAULT 0;
ALTER TABLE schedules ADD COLUMN fire_count INTEGER NOT NULL DEFAULT 0;
ALTER TABLE schedules ADD COLUMN last_scheduled_at INTEGER;
ALTER TABLE schedules ADD COLUMN last_outcome TEXT;
UPDATE schedules SET cursor=coalesce(last_fired_at,created_at),
  owner_session_id=CASE WHEN EXISTS (SELECT 1 FROM search_authority a
    WHERE a.subject=schedules.id AND a.mode='background')
    THEN coalesce(session_id,json_extract(action,'$.originSessionId')) END,
  fire_count=(SELECT count(*) FROM schedule_fires WHERE schedule_id=schedules.id);
CREATE INDEX schedules_owner ON schedules(owner_session_id,status);
ALTER TABLE schedule_fires DROP COLUMN stale;
ALTER TABLE schedule_fires ADD COLUMN scheduled_at INTEGER;
ALTER TABLE schedule_fires ADD COLUMN work_id TEXT;
ALTER TABLE schedule_fires ADD COLUMN outcome TEXT;
ALTER TABLE schedule_fires ADD COLUMN conditional INTEGER NOT NULL DEFAULT 0;
CREATE UNIQUE INDEX schedule_work ON schedule_fires(work_id);
ALTER TABLE runs ADD COLUMN silent INTEGER NOT NULL DEFAULT 0;

-- Keep the session identity and clock. Rules now refresh at compaction.
UPDATE sessions SET identity=json_set(identity, '$.base',
  substr(json_extract(identity,'$.base'),1,instr(json_extract(identity,'$.base'),char(10)||'Use the narrowest source')-1))
WHERE instr(json_extract(identity,'$.base'),char(10)||'Use the narrowest source')>0;
