INSERT INTO public.principals (id, kind, display_name, created_at, sso_user) VALUES
  ('user:alice', 'user', 'Alice_01', '2025-01-01T00:00:00Z', 'alice-auth'),
  ('user:bob', 'user', 'bob', '2025-01-02T00:00:00Z', 'bob-auth'),
  ('user:zhang', 'user', '张三', '2025-01-03T00:00:00Z', NULL),
  ('user:carol', 'user', 'Carol', '2025-01-04T00:00:00Z', NULL);

INSERT INTO public.local_accounts (username, password_hash, principal_id, is_admin, created_at) VALUES
  ('alice', 'pbkdf2-placeholder', 'user:alice', 0, '2025-01-01T00:00:00Z');

INSERT INTO public.organizations (id, name, kind, owner_principal_id) VALUES
  ('org_default', 'Default Organization', 'custom', NULL),
  ('org_houdu', 'houdu', 'team', 'user:alice');

INSERT INTO public.org_members (org_id, principal_id, role, seat_status, joined_at) VALUES
  ('org_default', 'user:alice', 'admin', 'active', '2025-01-01T00:00:00Z'),
  ('org_houdu', 'user:alice', 'admin', 'active', '2025-01-05T00:00:00Z'),
  ('org_houdu', 'user:bob', 'member', 'active', '2025-01-06T00:00:00Z'),
  ('org_houdu', 'user:carol', 'member', 'removed', '2025-01-07T00:00:00Z');

INSERT INTO public.libraries (id, org_id, name, visibility, kind, owner_principal_id) VALUES
  ('lib_default', 'org_default', 'Community Library', 'public', 'community', NULL),
  ('lib_alice', 'org_default', 'Alice personal', 'private', 'personal', 'user:alice'),
  ('lib_zhang', 'org_default', 'Zhang personal', 'private', 'personal', 'user:zhang'),
  ('lib_team', 'org_houdu', 'Houdu Team', 'private', 'custom', NULL);

INSERT INTO public.records
  (id, library_id, case_id, status, problem, outcome, result_summary, payload_json, created_by, created_at, publish_at)
VALUES
  ('vk_t1', 'lib_alice', 'case-1', 'active',
   'Node EACCES permission denied when installing globally',
   'resolved',
   'Run npm with a writable prefix or fix ownership of the global directory.',
   '{"target":{"product":"node","component":"npm"},"target_product":"ignored","target_component":"ignored2","environment":{"os":"linux","shell":"bash"},"versions":{"node":"20.1.0"},"observations":["EACCES on /usr/lib/node_modules"],"actions":[{"action":"set npm prefix","rationale":"avoid writing to system dirs","ref":"step-1","note":"ignored"}],"evidence":[{"kind":"log","summary":"EACCES stack trace","ref":"https://example.test/log"}],"tags":[" Node ","node","NPM"],"applicable_if":["linux","global install"],"not_applicable_if":["sudo allowed"],"based_on_record_ids":["vk_base"],"case_id":"case-1","report_kind":"new","confirmation":"agent_judged","library_id":"lib_alice","goal":"install a global package","task_type":"debug"}',
   'user:alice', '2026-10-01T00:00:00Z', NULL),
  ('vk_base', 'lib_default', NULL, 'active',
   'Generic base record for relations',
   'General notes',
   'A base record used by relation and vote tests.',
   '{"tags":["base"],"report_kind":"new","library_id":"lib_default"}',
   'user:bob', '2026-09-01T00:00:00Z', NULL),
  ('vk_buf_personal', 'lib_zhang', NULL, 'buffered',
   'Buffered personal record',
   'resolved',
   'A buffered record in a personal library.',
   '{"tags":["personal"],"report_kind":"new","library_id":"lib_zhang"}',
   'user:zhang', '2026-10-02T00:00:00Z', '2026-10-03T00:00:00Z'),
  ('vk_draft', 'lib_alice', NULL, 'draft',
   'Draft personal record',
   'info',
   'A draft record in a personal library.',
   '{"tags":["draft"],"report_kind":"new","library_id":"lib_alice"}',
   'user:alice', '2026-10-03T00:00:00Z', NULL),
  ('vk_buf_commons', 'lib_default', NULL, 'buffered',
   'Buffered commons record',
   'info',
   'A buffered record that should stay pending in Commons.',
   '{"tags":["commons"],"report_kind":"new","library_id":"lib_default"}',
   'user:bob', '2026-10-04T00:00:00Z', '2026-10-20T00:00:00Z'),
  ('vk_title_punct', 'lib_alice', NULL, 'active',
   repeat('a', 280) || '。' || repeat('b', 40),
   'resolved',
   'A record whose problem has a sentence mark within the title limit.',
   '{"tags":["truncate"],"library_id":"lib_alice"}',
   'user:alice', '2026-10-10T00:00:00Z', NULL),
  ('vk_title_hard', 'lib_alice', NULL, 'active',
   repeat('c', 350),
   'resolved',
   'A record whose problem has no sentence punctuation.',
   '{"tags":["truncate"],"library_id":"lib_alice"}',
   'user:alice', '2026-10-11T00:00:00Z', NULL),
  ('vk_out_dead', 'lib_alice', NULL, 'active',
   'Dead end outcome record',
   'Cannot reproduce the failure',
   'No reproduction was possible in this environment.',
   '{"tags":["outcome"],"library_id":"lib_alice"}',
   'user:alice', '2026-10-12T00:00:00Z', NULL),
  ('vk_out_work', 'lib_alice', NULL, 'active',
   'Workaround outcome record',
   'Partial workaround available',
   'A partial mitigation is available but the root cause remains.',
   '{"tags":["outcome"],"library_id":"lib_alice"}',
   'user:alice', '2026-10-13T00:00:00Z', NULL),
  ('vk_out_res', 'lib_alice', NULL, 'active',
   'Resolved outcome record',
   'Fixed by upgrading',
   'The fix is available in a newer release.',
   '{"tags":["outcome"],"library_id":"lib_alice"}',
   'user:alice', '2026-10-14T00:00:00Z', NULL),
  ('vk_out_info', 'lib_alice', NULL, 'active',
   'Info outcome record',
   'General notes',
   'Observations without a clear outcome.',
   '{"tags":["outcome"],"library_id":"lib_alice"}',
   'user:alice', '2026-10-15T00:00:00Z', NULL),
  ('vk_out_sentence', 'lib_alice', NULL, 'active',
   'Sentence length outcome record',
   'We resolved the issue by reinstalling the package after clearing the local cache and restarting the service.',
   'The long outcome text is treated as a sentence.',
   '{"tags":["outcome"],"library_id":"lib_alice"}',
   'user:alice', '2026-10-16T00:00:00Z', NULL),
  ('vk_missing_author', 'lib_default', NULL, 'active',
   'Record written by a missing principal',
   'General notes',
   'The author is not present in v1 principals.',
   '{"tags":["tombstone"],"library_id":"lib_default"}',
   'user:ghost', '2026-10-17T00:00:00Z', NULL),
  ('vk_v_unref', 'lib_alice', NULL, 'active',
   'Verified on Debian',
   'verified',
   'confirms on Debian',
   '{"report_kind":"verify","target_record_id":"vk_t1","environment":{"os":"debian"},"evidence":[{"kind":"test","summary":"works on Debian","ref":"ci-debian"}],"library_id":"lib_alice"}',
   'user:bob', '2026-10-05T00:00:00Z', NULL),
  ('vk_v_ref', 'lib_alice', NULL, 'active',
   'Verified on Ubuntu',
   'verified',
   'confirms on Ubuntu',
   '{"report_kind":"verify","target_record_id":"vk_t1","environment":{"os":"ubuntu"},"evidence":[{"kind":"test","summary":"works on Ubuntu","ref":"ci-ubuntu"}],"library_id":"lib_alice"}',
   'user:bob', '2026-10-07T00:00:00Z', NULL),
  ('vk_r_unref', 'lib_default', NULL, 'active',
   'Did not work on Windows',
   'failed',
   'fails on Windows',
   '{"report_kind":"refute","target_record_id":"vk_base","environment":{"os":"windows"},"evidence":[{"kind":"log","summary":"Windows error","ref":"win-log"}],"library_id":"lib_default"}',
   'user:alice', '2026-10-06T00:00:00Z', NULL),
  ('vk_v_other', 'lib_team', NULL, 'active',
   'Verified on Fedora',
   'verified',
   'confirms on Fedora',
   '{"report_kind":"verify","target_record_id":"vk_t1","environment":{"os":"fedora"},"evidence":[{"kind":"test","summary":"works on Fedora"}],"library_id":"lib_team"}',
   'user:zhang', '2026-10-08T00:00:00Z', NULL),
  ('vk_ref_user', 'lib_default', NULL, 'active',
   'A record that references two verifications',
   'resolved',
   'This record based on two verify records makes them referenced.',
   '{"report_kind":"new","based_on_record_ids":["vk_v_ref","vk_v_other"],"relation_type":"derived_from","library_id":"lib_default","tags":["references"]}',
   'user:carol', '2026-10-09T00:00:00Z', NULL),
  ('vk_v_bad', 'lib_default', NULL, 'active',
   'Verify with a missing target',
   'verified',
   'Target does not exist so this stays a normal record.',
   '{"report_kind":"verify","target_record_id":"vk_ghost","library_id":"lib_default"}',
   'user:bob', '2026-10-18T00:00:00Z', NULL);

INSERT INTO public.record_relations (source_id, target_id, relation_type, created_at, source_deleted) VALUES
  ('vk_t1', 'vk_base', 'derived_from', '2026-10-01T01:00:00Z', 0),
  ('vk_ref_user', 'vk_v_ref', 'derived_from', '2026-10-09T01:00:00Z', 0),
  ('vk_ref_user', 'vk_v_other', 'derived_from', '2026-10-09T01:00:00Z', 0),
  ('vk_t1', 'vk_base', 'related', '2026-10-01T02:00:00Z', 0),
  ('vk_draft', 'vk_base', 'derived_from', '2026-10-03T01:00:00Z', 1),
  ('vk_v_unref', 'vk_t1', 'derived_from', '2026-10-05T01:00:00Z', 0),
  ('vk_t1', 'vk_v_unref', 'derived_from', '2026-10-01T03:00:00Z', 0),
  ('vk_v_bad', 'vk_ghost', 'derived_from', '2026-10-18T01:00:00Z', 0);

INSERT INTO public.record_feedback (record_id, principal_id, vote, created_at, updated_at) VALUES
  ('vk_t1', 'user:bob', -1, '2026-10-06T00:00:00Z', '2026-10-09T00:00:00Z'),
  ('vk_base', 'user:alice', 1, '2026-10-05T00:00:00Z', '2026-10-05T00:00:00Z'),
  ('vk_base', 'user:zhang', 1, '2026-10-05T12:00:00Z', '2026-10-05T12:00:00Z'),
  ('vk_t1', 'user:alice', 1, '2026-10-02T00:00:00Z', '2026-10-02T00:00:00Z'),
  ('vk_v_unref', 'user:carol', 1, '2026-10-05T12:00:00Z', '2026-10-05T12:00:00Z');

INSERT INTO public.write_audit_log
  (id, record_id, library_id, principal_id, api_key_id, report_kind, confirmation, created_at)
VALUES
  ('audit-1', 'vk_t1', 'lib_alice', 'user:alice', 'key_old', 'new', 'agent_judged', '2026-10-01T01:00:00Z'),
  ('audit-2', 'vk_t1', 'lib_alice', 'user:alice', 'key_valid', 'new', 'agent_judged', '2026-10-01T02:00:00Z');

INSERT INTO public.record_embeddings_versioned
  (record_id, model, dimensions, input_format, content_hash, library_id, status, created_by, embedding, created_at)
VALUES
  ('vk_t1', 'qwen3.7-text-embedding-flash', 1024, 'ma3-record-v1-query-instruct-prefix-v1-l2-f32le',
   'hash-t1', 'lib_alice', 'active', 'user:alice',
   decode('0000803f' || repeat('00000000', 1023), 'hex'), '2026-10-01T00:00:00Z'),
  ('vk_base', 'qwen3.7-text-embedding-flash', 1024, 'ma3-record-v1-query-instruct-prefix-v1-l2-f32le',
   'hash-base', 'lib_default', 'active', 'user:bob',
   decode('00000040' || repeat('00000000', 1023), 'hex'), '2026-09-01T00:00:00Z'),
  ('vk_buf_commons', 'qwen3.7-text-embedding-flash', 1024, 'ma3-record-v1-query-instruct-prefix-v1-l2-f32le',
   'hash-buf', 'lib_default', 'active', 'user:bob',
   decode('00004040' || repeat('00000000', 1023), 'hex'), '2026-10-04T00:00:00Z');
