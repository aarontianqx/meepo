-- A limited shared grant must never become an unrestricted one on upgrade.
ALTER TABLE access_policy ADD COLUMN allow_shared INTEGER NOT NULL DEFAULT 0;
UPDATE access_policy SET allow_shared=shared_read AND shared_write;
ALTER TABLE access_policy DROP COLUMN shared_read;
ALTER TABLE access_policy DROP COLUMN shared_write;
