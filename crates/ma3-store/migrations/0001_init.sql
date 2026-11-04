CREATE EXTENSION IF NOT EXISTS vector;
CREATE EXTENSION IF NOT EXISTS pg_trgm;
CREATE EXTENSION IF NOT EXISTS citext;
CREATE SCHEMA IF NOT EXISTS ma3v2;
SET LOCAL search_path = ma3v2, public;

-- ── 身份 ──────────────────────────────────────────────
CREATE TABLE users (
  id                 text PRIMARY KEY,
  handle             citext NOT NULL UNIQUE CHECK (handle ~ '^[a-z0-9][a-z0-9_-]{1,38}$'),
  display_name       text NOT NULL,
  email              text,
  locale             text NOT NULL DEFAULT 'zh-CN',
  handle_changed_at  timestamptz,
  banned_at          timestamptz,
  created_at         timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE identities (
  provider   text NOT NULL CHECK (provider IN ('authing','oidc','local')),
  subject    text NOT NULL,
  user_id    text NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  created_at timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (provider, subject)
);

CREATE TABLE local_passwords (
  user_id       text PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
  password_hash text NOT NULL,
  updated_at    timestamptz NOT NULL DEFAULT now()
);

-- ── 组织 ──────────────────────────────────────────────
CREATE TABLE orgs (
  id             text PRIMARY KEY,
  slug           citext NOT NULL UNIQUE CHECK (slug ~ '^[a-z0-9][a-z0-9-]{1,38}$'),
  name           text NOT NULL,
  created_by     text NOT NULL REFERENCES users(id),
  trial_ends_at  timestamptz,
  created_at     timestamptz NOT NULL DEFAULT now(),
  deleted_at     timestamptz
);

CREATE TABLE org_members (
  org_id    text NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
  user_id   text NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  role      text NOT NULL CHECK (role IN ('owner','member')),
  joined_at timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (org_id, user_id)
);
CREATE INDEX ON org_members (user_id);

CREATE TABLE org_invites (
  id          text PRIMARY KEY,
  org_id      text NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
  token_hash  text NOT NULL UNIQUE,
  role        text NOT NULL DEFAULT 'member' CHECK (role IN ('owner','member')),
  max_uses    int  NOT NULL DEFAULT 1,
  uses        int  NOT NULL DEFAULT 0,
  expires_at  timestamptz,
  revoked_at  timestamptz,
  created_by  text NOT NULL REFERENCES users(id),
  created_at  timestamptz NOT NULL DEFAULT now()
);

-- ── 空间与知识 ────────────────────────────────────────
CREATE TABLE spaces (
  id             text PRIMARY KEY,
  kind           text NOT NULL CHECK (kind IN ('commons','personal','org')),
  owner_user_id  text REFERENCES users(id) ON DELETE CASCADE,
  owner_org_id   text REFERENCES orgs(id) ON DELETE CASCADE,
  created_at     timestamptz NOT NULL DEFAULT now(),
  CHECK ((kind='commons'  AND owner_user_id IS NULL AND owner_org_id IS NULL)
      OR (kind='personal' AND owner_user_id IS NOT NULL AND owner_org_id IS NULL)
      OR (kind='org'      AND owner_org_id IS NOT NULL AND owner_user_id IS NULL))
);
CREATE UNIQUE INDEX ON spaces (owner_user_id) WHERE kind='personal';
CREATE UNIQUE INDEX ON spaces (owner_org_id)  WHERE kind='org';
CREATE UNIQUE INDEX ON spaces (kind)          WHERE kind='commons';

CREATE TABLE records (
  id                 text PRIMARY KEY,
  space_id           text NOT NULL REFERENCES spaces(id) ON DELETE CASCADE,
  author_id          text NOT NULL REFERENCES users(id),
  credential_id      text,
  client             text,
  status             text NOT NULL CHECK (status IN ('pending','published','hidden')),
  title              text NOT NULL,
  summary            text NOT NULL,
  outcome            text NOT NULL CHECK (outcome IN ('resolved','workaround','dead_end','info')),
  applicable_if      text[] NOT NULL DEFAULT '{}',
  not_applicable_if  text[] NOT NULL DEFAULT '{}',
  steps              jsonb NOT NULL DEFAULT '[]',
  evidence           jsonb NOT NULL DEFAULT '[]',
  tags               text[] NOT NULL DEFAULT '{}',
  target_product     text,
  target_component   text,
  environment        jsonb NOT NULL DEFAULT '{}',
  extra              jsonb NOT NULL DEFAULT '{}',
  size_bytes         int  NOT NULL CHECK (size_bytes <= 16384),
  content_hash       text NOT NULL,
  search_text        text NOT NULL,
  embedding          vector(1024),
  embedding_model    text,
  embedding_hash     text,
  publish_at         timestamptz,
  published_at       timestamptz,
  hidden_at          timestamptz,
  hidden_reason      text,
  created_at         timestamptz NOT NULL DEFAULT now(),
  updated_at         timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX ON records (space_id, status);
CREATE INDEX ON records (author_id, created_at DESC);
CREATE INDEX ON records (status, publish_at) WHERE status='pending';
CREATE INDEX ON records USING gin (search_text gin_trgm_ops);
CREATE INDEX ON records USING gin (tags);
CREATE INDEX ON records USING hnsw (embedding vector_cosine_ops) WITH (m=16, ef_construction=64);

CREATE TABLE record_links (
  source_id   text NOT NULL REFERENCES records(id) ON DELETE CASCADE,
  target_id   text NOT NULL,
  kind        text NOT NULL CHECK (kind IN ('derived_from','supersedes')),
  created_at  timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (source_id, target_id, kind)
);
CREATE INDEX ON record_links (target_id, kind);

CREATE TABLE attestations (
  record_id     text NOT NULL REFERENCES records(id) ON DELETE CASCADE,
  user_id       text NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  verdict       text NOT NULL CHECK (verdict IN ('confirm','refute')),
  note          text,
  environment   jsonb NOT NULL DEFAULT '{}',
  evidence      jsonb NOT NULL DEFAULT '[]',
  credential_id text,
  created_at    timestamptz NOT NULL DEFAULT now(),
  updated_at    timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (record_id, user_id)
);
CREATE INDEX ON attestations (user_id);

CREATE TABLE attestation_events (
  id          bigserial PRIMARY KEY,
  record_id   text NOT NULL,
  user_id     text NOT NULL,
  verdict     text NOT NULL CHECK (verdict IN ('confirm','refute','clear')),
  note        text,
  environment jsonb NOT NULL DEFAULT '{}',
  evidence    jsonb NOT NULL DEFAULT '[]',
  created_at  timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX ON attestation_events (record_id, created_at);

CREATE TABLE flags (
  id          text PRIMARY KEY,
  record_id   text NOT NULL REFERENCES records(id) ON DELETE CASCADE,
  reporter_id text NOT NULL REFERENCES users(id),
  reason      text NOT NULL CHECK (reason IN ('privacy','secret','illegal','spam','other')),
  note        text,
  status      text NOT NULL DEFAULT 'open' CHECK (status IN ('open','upheld','dismissed')),
  handled_by  text REFERENCES users(id),
  handled_at  timestamptz,
  created_at  timestamptz NOT NULL DEFAULT now(),
  UNIQUE (record_id, reporter_id)
);
CREATE INDEX ON flags (status, created_at);

-- ── 凭证 ──────────────────────────────────────────────
CREATE TABLE api_keys (
  id                text PRIMARY KEY,
  user_id           text NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  name              text NOT NULL DEFAULT '',
  prefix            text NOT NULL,
  secret_hash       text NOT NULL UNIQUE,
  secret_ciphertext bytea NOT NULL,
  read_only         boolean NOT NULL DEFAULT false,
  space_ids         text[],
  expires_at        timestamptz,
  last_used_at      timestamptz,
  last_revealed_at  timestamptz,
  created_at        timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX ON api_keys (user_id);

CREATE TABLE oauth_grants (
  id           text PRIMARY KEY,
  user_id      text NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  client_id    text NOT NULL,
  client_name  text,
  scope        text NOT NULL DEFAULT 'ma3',
  created_at   timestamptz NOT NULL DEFAULT now(),
  last_used_at timestamptz,
  revoked_at   timestamptz
);

CREATE TABLE oauth_codes (
  code_hash       text PRIMARY KEY,
  grant_id        text NOT NULL REFERENCES oauth_grants(id) ON DELETE CASCADE,
  redirect_uri    text NOT NULL,
  code_challenge  text NOT NULL,
  resource        text NOT NULL,
  expires_at      timestamptz NOT NULL,
  consumed_at     timestamptz
);

CREATE TABLE oauth_tokens (
  token_hash  text PRIMARY KEY,
  grant_id    text NOT NULL REFERENCES oauth_grants(id) ON DELETE CASCADE,
  kind        text NOT NULL CHECK (kind IN ('access','refresh')),
  resource    text NOT NULL,
  expires_at  timestamptz NOT NULL,
  rotated_at  timestamptz,
  created_at  timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX ON oauth_tokens (grant_id);

CREATE TABLE sessions (
  id_hash     text PRIMARY KEY,
  user_id     text NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  csrf_token  text NOT NULL,
  created_at  timestamptz NOT NULL DEFAULT now(),
  expires_at  timestamptz NOT NULL,
  revoked_at  timestamptz
);

-- ── 计费 ──────────────────────────────────────────────
CREATE TABLE subscriptions (
  org_id                    text PRIMARY KEY REFERENCES orgs(id) ON DELETE CASCADE,
  plan                      text NOT NULL CHECK (plan IN ('team','enterprise')),
  billing_mode              text NOT NULL CHECK (billing_mode IN ('auto','prepaid','manual')),
  provider                  text,
  provider_customer_id      text,
  provider_subscription_id  text UNIQUE,
  interval                  text CHECK (interval IN ('month','year')),
  currency                  text,
  seats                     int  NOT NULL,
  status                    text NOT NULL CHECK (status IN ('active','past_due','canceled','expired')),
  current_period_end        timestamptz,
  cancel_at_period_end      boolean NOT NULL DEFAULT false,
  synced_at                 timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE payment_orders (
  id                   text PRIMARY KEY,
  org_id               text NOT NULL REFERENCES orgs(id),
  provider             text NOT NULL,
  provider_txn_id      text UNIQUE,
  kind                 text NOT NULL CHECK (kind IN ('prepaid_term','seat_topup')),
  seats                int  NOT NULL,
  interval             text CHECK (interval IN ('month','year')),
  amount_minor         bigint NOT NULL,
  currency             text NOT NULL,
  status               text NOT NULL CHECK (status IN ('created','paid','failed','refunded')),
  period_start         timestamptz,
  period_end           timestamptz,
  created_at           timestamptz NOT NULL DEFAULT now(),
  paid_at              timestamptz
);

CREATE TABLE payment_events (
  provider     text NOT NULL,
  event_id     text NOT NULL,
  event_type   text NOT NULL,
  received_at  timestamptz NOT NULL DEFAULT now(),
  processed_at timestamptz,
  error        text,
  payload      jsonb NOT NULL,
  PRIMARY KEY (provider, event_id)
);

-- ── 运行 ──────────────────────────────────────────────
CREATE TABLE search_logs (
  id             bigserial PRIMARY KEY,
  user_id        text NOT NULL,
  credential_id  text,
  query          text NOT NULL,
  scope          text NOT NULL,
  result_ids     text[] NOT NULL,
  latency_ms     int NOT NULL,
  created_at     timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX ON search_logs (created_at);

CREATE TABLE org_usage_daily (
  org_id        text NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
  day           date NOT NULL,
  searches      int NOT NULL DEFAULT 0,
  org_hits      int NOT NULL DEFAULT 0,
  reuses        int NOT NULL DEFAULT 0,
  writes        int NOT NULL DEFAULT 0,
  active_users  int NOT NULL DEFAULT 0,
  PRIMARY KEY (org_id, day)
);

CREATE TABLE jobs (
  id            bigserial PRIMARY KEY,
  kind          text NOT NULL,
  dedupe_key    text UNIQUE,
  payload       jsonb NOT NULL DEFAULT '{}',
  run_at        timestamptz NOT NULL DEFAULT now(),
  attempts      int NOT NULL DEFAULT 0,
  max_attempts  int NOT NULL DEFAULT 10,
  locked_by     text,
  locked_until  timestamptz,
  last_error    text,
  created_at    timestamptz NOT NULL DEFAULT now(),
  done_at       timestamptz
);
CREATE INDEX ON jobs (run_at) WHERE done_at IS NULL;

CREATE TABLE rate_counters (
  subject      text NOT NULL,
  bucket       text NOT NULL,
  count        int  NOT NULL DEFAULT 0,
  expires_at   timestamptz NOT NULL,
  PRIMARY KEY (subject, bucket)
);

CREATE TABLE admin_audit (
  id          bigserial PRIMARY KEY,
  actor_id    text NOT NULL,
  action      text NOT NULL,
  target      text NOT NULL,
  detail      jsonb NOT NULL DEFAULT '{}',
  created_at  timestamptz NOT NULL DEFAULT now()
);

-- ── 声誉（L1-13）──────────────────────────────────────
CREATE MATERIALIZED VIEW user_reputation AS
SELECT r.author_id AS user_id, count(*)::int AS score
FROM attestations a
JOIN records r ON r.id = a.record_id
WHERE r.space_id = 'commons' AND r.status = 'published'
  AND a.verdict = 'confirm' AND a.user_id <> r.author_id
GROUP BY r.author_id;
CREATE UNIQUE INDEX ON user_reputation (user_id);

INSERT INTO spaces(id, kind) VALUES ('commons','commons') ON CONFLICT DO NOTHING;
