DROP INDEX runs_by_investigation;
DROP INDEX requests_in_run;
ALTER TABLE project_info DROP COLUMN store_id;
ALTER TABLE runs DROP COLUMN created_at_ms;
ALTER TABLE runs DROP COLUMN label;
ALTER TABLE control_requests DROP COLUMN created_revision;
ALTER TABLE control_requests DROP COLUMN intent_hash;
PRAGMA user_version = 3;
