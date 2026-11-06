SET LOCAL search_path = ma3v2, public;

-- Immutable Commons evaluation reports (phase 3). The report JSON is generated
-- server-side; it stores ids and metrics, never full record bodies. Fingerprints
-- identify input differences but cannot restore historical corpora.
CREATE TABLE search_lab_reports (
  id                  text PRIMARY KEY,
  format_version      int NOT NULL CHECK (format_version >= 1),
  created_at          timestamptz NOT NULL,
  created_by          text NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  code_version        text NOT NULL CHECK (char_length(code_version) <= 200),
  embedder_model      text,
  embedder_dimensions int CHECK (embedder_dimensions IS NULL OR embedder_dimensions > 0),
  retrieval_config    jsonb NOT NULL,
  dataset_fingerprint text NOT NULL CHECK (char_length(dataset_fingerprint) <= 128),
  corpus_fingerprint  text NOT NULL CHECK (char_length(corpus_fingerprint) <= 128),
  input_fingerprints  jsonb NOT NULL,
  stable              boolean NOT NULL,
  complete            boolean NOT NULL,
  degraded            boolean NOT NULL,
  metrics             jsonb NOT NULL,
  report              jsonb NOT NULL,
  baseline_report_id  text REFERENCES search_lab_reports(id),
  role                text NOT NULL DEFAULT 'run' CHECK (role IN ('baseline','candidate','run'))
);
CREATE INDEX ON search_lab_reports (created_at DESC);
CREATE INDEX ON search_lab_reports (baseline_report_id);

-- Reports are append-only. A trigger is stronger than convention and protects
-- historical evidence from accidental service or operator updates.
CREATE FUNCTION search_lab_reports_immutable() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  RAISE EXCEPTION 'search_lab_reports is append-only';
END;
$$;
CREATE TRIGGER search_lab_reports_no_update
  BEFORE UPDATE OR DELETE ON search_lab_reports
  FOR EACH ROW EXECUTE FUNCTION search_lab_reports_immutable();

-- Diagnostic issue queue (phase 3). Feedback linkage stores only an id; query
-- and message text are never copied automatically into the shared queue.
CREATE TABLE search_lab_issues (
  id                    text PRIMARY KEY,
  category              text NOT NULL CHECK (category IN
                          ('scope','knowledge_gap','missed_recall','false_recall','ranking','service')),
  status                text NOT NULL DEFAULT 'open' CHECK (status IN
                          ('open','diagnosing','in_progress','resolved','declined')),
  title                 text NOT NULL CHECK (char_length(title) BETWEEN 1 AND 300),
  diagnosis             text NOT NULL DEFAULT '' CHECK (char_length(diagnosis) <= 4000),
  change_reference      text NOT NULL DEFAULT '' CHECK (char_length(change_reference) <= 2000),
  verification_report_id text REFERENCES search_lab_reports(id),
  replacement_record_id text CHECK (replacement_record_id IS NULL OR char_length(replacement_record_id) <= 64),
  verification_evidence text NOT NULL DEFAULT '' CHECK (char_length(verification_evidence) <= 4000),
  feedback_id           text REFERENCES feedback(id) ON DELETE SET NULL,
  source                text NOT NULL DEFAULT 'manual' CHECK (source IN ('manual','knowledge_gap','feedback')),
  created_by            text NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  created_at            timestamptz NOT NULL DEFAULT now(),
  updated_at            timestamptz NOT NULL DEFAULT now(),
  resolved_at           timestamptz
);
CREATE INDEX ON search_lab_issues (status, updated_at DESC);
CREATE INDEX ON search_lab_issues (category, updated_at DESC);

CREATE TABLE search_lab_issue_cases (
  issue_id   text NOT NULL REFERENCES search_lab_issues(id) ON DELETE CASCADE,
  case_id    text NOT NULL REFERENCES search_lab_cases(id) ON DELETE CASCADE,
  created_at timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (issue_id, case_id)
);
CREATE INDEX ON search_lab_issue_cases (case_id);
