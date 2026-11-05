SET LOCAL search_path = ma3v2, public;

-- The team value dashboard needs the daily distinct record count and the
-- attestation split that the original rollup table did not model.
ALTER TABLE org_usage_daily ADD COLUMN distinct_records int NOT NULL DEFAULT 0;
ALTER TABLE org_usage_daily ADD COLUMN confirmations int NOT NULL DEFAULT 0;
ALTER TABLE org_usage_daily ADD COLUMN refutations int NOT NULL DEFAULT 0;

CREATE INDEX ON search_logs (user_id, created_at);
