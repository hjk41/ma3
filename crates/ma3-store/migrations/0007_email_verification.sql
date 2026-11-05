SET LOCAL search_path = ma3v2, public;

-- Notification email verification (M2-A). A pending address never replaces the
-- current one until the single-use link is visited by the same signed-in user.
CREATE TABLE email_verifications (
  id          text PRIMARY KEY,
  user_id     text NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  email       text NOT NULL,
  token_hash  text NOT NULL UNIQUE,
  expires_at  timestamptz NOT NULL,
  used_at     timestamptz,
  created_at  timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX ON email_verifications (user_id, created_at DESC);
CREATE INDEX ON email_verifications (expires_at) WHERE used_at IS NULL;

-- Web search uses the same ranking engine as MCP; the source column tells the
-- two apart without changing the query-log retention rules.
ALTER TABLE search_logs ADD COLUMN source text NOT NULL DEFAULT 'mcp';
CREATE INDEX ON search_logs (source, created_at);
