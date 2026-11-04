CREATE TABLE public.principals (
  id text PRIMARY KEY,
  kind text NOT NULL,
  display_name text NOT NULL,
  created_at text NOT NULL,
  sso_user text,
  display_name_locked integer NOT NULL DEFAULT 0,
  plan_code text NOT NULL DEFAULT 'free'
);

CREATE TABLE public.organizations (
  id text PRIMARY KEY,
  name text NOT NULL,
  kind text NOT NULL DEFAULT 'custom',
  owner_principal_id text,
  billing_account_id text
);

CREATE TABLE public.org_members (
  org_id text NOT NULL,
  principal_id text NOT NULL,
  role text NOT NULL CHECK (role IN ('admin', 'member')),
  seat_status text NOT NULL DEFAULT 'active' CHECK (seat_status IN ('active', 'pending', 'removed')),
  joined_at text NOT NULL,
  alias text,
  PRIMARY KEY (org_id, principal_id)
);

CREATE TABLE public.libraries (
  id text PRIMARY KEY,
  org_id text NOT NULL,
  name text NOT NULL,
  visibility text NOT NULL DEFAULT 'private',
  kind text NOT NULL DEFAULT 'custom',
  owner_principal_id text
);

CREATE TABLE public.records (
  id text PRIMARY KEY,
  library_id text NOT NULL,
  case_id text,
  status text NOT NULL,
  problem text NOT NULL,
  outcome text NOT NULL,
  result_summary text NOT NULL,
  payload_json jsonb NOT NULL,
  created_by text,
  created_at text NOT NULL,
  trashed_at text,
  publish_at text
);

CREATE TABLE public.record_relations (
  source_id text NOT NULL,
  target_id text NOT NULL,
  relation_type text NOT NULL,
  created_at text NOT NULL,
  source_deleted integer NOT NULL DEFAULT 0,
  PRIMARY KEY (source_id, target_id, relation_type)
);

CREATE TABLE public.record_feedback (
  record_id text NOT NULL,
  principal_id text NOT NULL,
  vote integer NOT NULL CHECK (vote IN (1, -1)),
  created_at text NOT NULL,
  updated_at text NOT NULL,
  PRIMARY KEY (record_id, principal_id)
);

CREATE TABLE public.write_audit_log (
  id text PRIMARY KEY,
  record_id text NOT NULL,
  library_id text NOT NULL,
  principal_id text NOT NULL,
  api_key_id text NOT NULL,
  report_kind text NOT NULL,
  confirmation text NOT NULL,
  created_at text NOT NULL
);

CREATE TABLE public.api_keys (
  key_id text PRIMARY KEY,
  key_hash text NOT NULL UNIQUE,
  principal_id text NOT NULL,
  label text NOT NULL DEFAULT '',
  created_at text NOT NULL,
  created_by text,
  last_used_at text,
  expires_at text,
  revoked_at text,
  key_prefix text,
  key_ciphertext text
);

CREATE TABLE public.record_embeddings_versioned (
  record_id text NOT NULL,
  model text NOT NULL,
  dimensions integer NOT NULL,
  input_format text NOT NULL,
  content_hash text NOT NULL,
  library_id text,
  status text NOT NULL DEFAULT 'active',
  created_by text,
  embedding bytea NOT NULL,
  created_at text NOT NULL,
  PRIMARY KEY (record_id, model, dimensions, input_format)
);

CREATE TABLE public.local_accounts (
  username text PRIMARY KEY,
  password_hash text NOT NULL,
  principal_id text NOT NULL UNIQUE,
  is_admin integer NOT NULL DEFAULT 0,
  created_at text NOT NULL
);
