SET LOCAL search_path = ma3v2, public;

-- Search-lab evaluation cases (phase 2). A case is the shared evaluation input:
-- a Commons query plus the filters that were actually used. Labels belong to a
-- case, so the same query text cannot silently inherit labels judged under
-- different filters.
CREATE TABLE search_lab_cases (
  id             text PRIMARY KEY,
  query          text NOT NULL CHECK (char_length(query) BETWEEN 1 AND 2000),
  intent         text NOT NULL DEFAULT 'unknown'
                   CHECK (intent IN ('unknown','find_record','answer_question','troubleshoot','other')),
  category       text NOT NULL DEFAULT 'unknown'
                   CHECK (category IN ('unknown','scope','knowledge_gap','missed_recall',
                                       'false_recall','ranking','service','other')),
  -- unreviewed: no explicit expectation yet; match: a positive result is expected;
  -- no_match: any returned record is a failure.
  expectation    text NOT NULL DEFAULT 'unreviewed'
                   CHECK (expectation IN ('unreviewed','match','no_match')),
  critical       boolean NOT NULL DEFAULT false,
  tags           text[] NOT NULL DEFAULT '{}',
  target_product text NOT NULL DEFAULT '',
  result_limit   int NOT NULL DEFAULT 20 CHECK (result_limit BETWEEN 1 AND 20),
  needs_review   boolean NOT NULL DEFAULT false,
  review_reason  text NOT NULL DEFAULT ''
                   CHECK (char_length(review_reason) <= 200),
  created_by     text NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  created_at     timestamptz NOT NULL DEFAULT now(),
  updated_at     timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT search_lab_cases_input_key
    UNIQUE (query, tags, target_product, result_limit)
);
CREATE INDEX ON search_lab_cases (created_at DESC);
CREATE INDEX ON search_lab_cases (needs_review, updated_at DESC);

-- Conservative backfill: every previously judged query gets one case with the
-- default filters used by the phase-1 web page. Its expectation stays
-- 'unreviewed'; an absence of positive labels is *not* a confirmed no-match.
INSERT INTO search_lab_cases (id, query, created_by, created_at, updated_at)
SELECT 'case_' || substr(md5(query), 1, 24),
       query,
       (array_agg(created_by ORDER BY created_at, id))[1],
       min(created_at),
       max(updated_at)
FROM search_judgments
GROUP BY query;

ALTER TABLE search_judgments
  ADD COLUMN case_id text REFERENCES search_lab_cases(id) ON DELETE CASCADE;
ALTER TABLE search_judgments
  ADD COLUMN reason text NOT NULL DEFAULT '' CHECK (char_length(reason) <= 2000);
ALTER TABLE search_judgments
  ADD COLUMN stale boolean NOT NULL DEFAULT false;

UPDATE search_judgments sj
SET case_id = c.id
FROM search_lab_cases c
WHERE c.query = sj.query;

ALTER TABLE search_judgments ALTER COLUMN case_id SET NOT NULL;

-- One label per case/record pair. The old (query, record) key would prevent the
-- same record from being labelled under a different filter set.
ALTER TABLE search_judgments DROP CONSTRAINT search_judgments_query_record_id_key;
ALTER TABLE search_judgments
  ADD CONSTRAINT search_judgments_case_record_key UNIQUE (case_id, record_id);

CREATE INDEX ON search_judgments (case_id);
CREATE INDEX ON search_judgments (stale) WHERE stale;
