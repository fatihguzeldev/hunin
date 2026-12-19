ALTER TABLE project_info ADD COLUMN store_id TEXT;
ALTER TABLE runs ADD COLUMN created_at_ms INTEGER;
ALTER TABLE runs ADD COLUMN label TEXT;
ALTER TABLE control_requests ADD COLUMN created_revision INTEGER NOT NULL DEFAULT 0;
ALTER TABLE control_requests ADD COLUMN intent_hash BLOB;
CREATE INDEX runs_by_investigation ON runs (investigation);
CREATE INDEX requests_in_run ON control_requests (run_id);
