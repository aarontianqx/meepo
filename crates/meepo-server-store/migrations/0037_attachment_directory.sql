-- Downloads and listings must see the same merged turns and never see queued inputs.
CREATE VIEW readable_attachments AS
 SELECT r.id AS run,s.channel_id,a.reference,a.attachment,a.rowid AS position,owner.rowid AS turn
 FROM runs r JOIN sessions s ON s.id=r.session_id
 JOIN session_attachments a ON a.session_id=s.id JOIN runs origin ON origin.id=a.run_id
 JOIN runs owner ON owner.id=COALESCE(origin.merged_into_run_id,origin.id)
 WHERE s.channel_id IS NOT NULL
 AND (owner.id=r.id OR (owner.started_at IS NOT NULL AND owner.rowid<r.rowid));
