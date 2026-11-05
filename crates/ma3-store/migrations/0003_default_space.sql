SET LOCAL search_path = ma3v2, public;

-- L1-18: a private write falls back to the credential's default space, then the
-- user's default space, then the single writable private space.
ALTER TABLE api_keys
  ADD COLUMN default_space_id text REFERENCES spaces(id) ON DELETE SET NULL;
ALTER TABLE oauth_grants
  ADD COLUMN default_space_id text REFERENCES spaces(id) ON DELETE SET NULL;
ALTER TABLE users
  ADD COLUMN default_space_id text REFERENCES spaces(id) ON DELETE SET NULL;
ALTER TABLE users
  ADD COLUMN default_space_notice_pending boolean NOT NULL DEFAULT false;

-- Keys migrated from v1 keep their old behaviour: they write to the owner's
-- personal space. Production only has such keys when this migration runs.
UPDATE api_keys AS k
SET default_space_id = s.id
FROM spaces AS s
WHERE s.kind = 'personal' AND s.owner_user_id = k.user_id;

-- Same rule for OAuth grants that already exist (migrated or created before
-- L1-18): keep writing to the personal space.
UPDATE oauth_grants AS g
SET default_space_id = s.id
FROM spaces AS s
WHERE s.kind = 'personal' AND s.owner_user_id = g.user_id;
