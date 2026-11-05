SET LOCAL search_path = ma3v2, public;

-- Public ids (L3-13). Users no longer have a handle: public attribution uses
-- the editable display name, while an immutable `u_…` public id disambiguates
-- people in member lists, admin pages and MCP whoami. The `handle` columns are
-- dropped (no rollback compatibility with the previous binary is required).
ALTER TABLE users ADD COLUMN public_id text;

UPDATE users SET public_id = 'u_' || substr(md5(random()::text || id), 1, 12);

ALTER TABLE users ALTER COLUMN public_id SET NOT NULL;
CREATE UNIQUE INDEX users_public_id_key ON users (public_id);

-- Display names are now shown publicly, so reset names that leaked an e-mail
-- address or the external identity subject (non-local providers).
UPDATE users u
SET display_name = u.public_id
WHERE u.display_name LIKE '%@%'
   OR EXISTS (
       SELECT 1
       FROM identities i
       WHERE i.user_id = u.id
         AND i.provider <> 'local'
         AND i.subject = u.display_name
   );

ALTER TABLE users DROP COLUMN handle, DROP COLUMN handle_changed_at;
