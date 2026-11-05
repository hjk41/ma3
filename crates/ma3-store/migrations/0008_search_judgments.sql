SET LOCAL search_path = ma3v2, public;

-- Search-lab evaluation set (M2-C). A judgment is one query/record pair with a
-- graded relevance 0..3. Query text and record id are kept even when the record
-- is deleted so historical nDCG runs remain reproducible.
CREATE TABLE search_judgments (
  id         text PRIMARY KEY,
  query      text NOT NULL,
  record_id  text NOT NULL,
  relevance  int  NOT NULL CHECK (relevance BETWEEN 0 AND 3),
  created_by text NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  created_at timestamptz NOT NULL DEFAULT now(),
  updated_at timestamptz NOT NULL DEFAULT now(),
  UNIQUE (query, record_id)
);
CREATE INDEX ON search_judgments (query);
CREATE INDEX ON search_judgments (record_id);

-- Output of the daily `abuse_scan` job (architecture §8.4). Signals are
-- advisory only: they never ban an account automatically. The unique key makes
-- a rerun on the same day idempotent.
CREATE TABLE abuse_signals (
  id         text PRIMARY KEY,
  user_id    text NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  day        date NOT NULL,
  kind       text NOT NULL CHECK (kind IN ('record_reads','enumeration','shared_ip')),
  metric     bigint NOT NULL DEFAULT 0,
  detail     jsonb NOT NULL DEFAULT '{}',
  created_at timestamptz NOT NULL DEFAULT now(),
  updated_at timestamptz NOT NULL DEFAULT now(),
  UNIQUE (user_id, day, kind)
);
CREATE INDEX ON abuse_signals (day DESC);
CREATE INDEX ON abuse_signals (user_id, day DESC);
