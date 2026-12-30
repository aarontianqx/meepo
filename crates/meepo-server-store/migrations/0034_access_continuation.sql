-- A continuation retains the original interactive scope but cannot arm another continuation.
ALTER TABLE access_origins ADD COLUMN resumed INTEGER NOT NULL DEFAULT 0;
CREATE TRIGGER access_origin_cleanup AFTER DELETE ON runs BEGIN
    DELETE FROM access_origins WHERE subject=old.id;
END;
