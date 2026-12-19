DROP INDEX records_run;
ALTER TABLE investigations DROP COLUMN created_revision;
ALTER TABLE runs DROP COLUMN created_revision;
ALTER TABLE targets DROP COLUMN created_revision;
ALTER TABLE sources DROP COLUMN created_revision;
PRAGMA user_version = 1;
