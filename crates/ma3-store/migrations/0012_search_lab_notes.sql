SET LOCAL search_path = ma3v2, public;

-- Human-readable case notes (phase 2 review). Bounded free text so an operator
-- can record why a query is expected to match or not; the service scans it for
-- secrets just like every other shared case field.
ALTER TABLE search_lab_cases
  ADD COLUMN note text NOT NULL DEFAULT ''
    CHECK (char_length(note) <= 2000);
