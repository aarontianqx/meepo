ALTER TABLE runs ADD COLUMN delivery TEXT;
ALTER TABLE runs ADD COLUMN delivery_error TEXT;
UPDATE runs SET delivery=CASE
 WHEN status IN ('merged','dropped') THEN 'silent'
 WHEN EXISTS (SELECT 1 FROM run_cards c WHERE c.run_id=runs.id AND c.settled=1) THEN 'delivered'
 ELSE 'pending' END
 WHERE session_id IN (SELECT id FROM sessions WHERE channel_id IS NOT NULL);
CREATE INDEX pending_delivery ON runs(session_id,delivery) WHERE delivery='pending';
CREATE TRIGGER track_reply AFTER INSERT ON runs
 WHEN EXISTS (SELECT 1 FROM sessions WHERE id=NEW.session_id AND channel_id IS NOT NULL)
 BEGIN UPDATE runs SET delivery='pending' WHERE id=NEW.id; END;
