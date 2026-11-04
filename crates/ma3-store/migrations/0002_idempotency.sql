SET LOCAL search_path = ma3v2, public;

-- Idempotency keys are scoped per user (architecture §5 step 3). Rows are
-- purged by the daily `purge` job after seven days.
CREATE TABLE write_idempotency (
  user_id      text NOT NULL,
  key          text NOT NULL,
  record_id    text NOT NULL,
  content_hash text NOT NULL,
  created_at   timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (user_id, key)
);
CREATE INDEX ON write_idempotency (created_at);
