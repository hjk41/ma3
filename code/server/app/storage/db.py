from __future__ import annotations

import json
import os
import sqlite3
import uuid
from contextlib import contextmanager
from pathlib import Path
from typing import Any, Iterator

from app.core.config import settings

_pgvector_ready = False


def pgvector_ready() -> bool:
    return _pgvector_ready and is_postgres()


def _database_url() -> str:
    return os.environ.get("MA3_DATABASE_URL", settings.database_url)


def is_postgres() -> bool:
    return _database_url().startswith("postgresql")


def _adapt_sql(sql: str) -> str:
    return sql.replace("?", "%s") if is_postgres() else sql


def _sqlite_path() -> Path:
    url = _database_url()
    if not url.startswith("sqlite:///"):
        raise RuntimeError(f"unsupported sqlite url: {url}")
    raw = url.removeprefix("sqlite:///")
    path = Path(raw)
    if not path.is_absolute():
        path = Path.cwd() / path
    path.parent.mkdir(parents=True, exist_ok=True)
    return path


@contextmanager
def connect() -> Iterator[Any]:
    if is_postgres():
        import psycopg
        from psycopg.rows import dict_row

        conn = psycopg.connect(_database_url(), row_factory=dict_row)
        try:
            try:
                from pgvector.psycopg import register_vector

                register_vector(conn)
            except Exception:
                pass
            yield conn
            conn.commit()
        finally:
            conn.close()
    else:
        conn = sqlite3.connect(_sqlite_path(), check_same_thread=False)
        conn.row_factory = sqlite3.Row
        try:
            yield conn
            conn.commit()
        finally:
            conn.close()


def _execute(conn: Any, sql: str, params: tuple | list = ()) -> Any:
    cur = conn.execute(_adapt_sql(sql), params)
    return cur


def _fetchone(conn: Any, sql: str, params: tuple | list = ()) -> Any:
    return _execute(conn, sql, params).fetchone()


def _fetchall(conn: Any, sql: str, params: tuple | list = ()) -> list[Any]:
    return _execute(conn, sql, params).fetchall()


def _row_dict(row: Any) -> dict[str, Any]:
    return dict(row) if row is not None else {}


def initialize_database() -> None:
    payload_type = "JSONB NOT NULL" if is_postgres() else "TEXT NOT NULL"
    blob_type = "BYTEA NOT NULL" if is_postgres() else "BLOB NOT NULL"
    with connect() as conn:
        _execute(
            conn,
            f"""
            CREATE TABLE IF NOT EXISTS organizations (
              id TEXT PRIMARY KEY,
              name TEXT NOT NULL
            )
            """,
        )
        _execute(
            conn,
            f"""
            CREATE TABLE IF NOT EXISTS libraries (
              id TEXT PRIMARY KEY,
              org_id TEXT NOT NULL,
              name TEXT NOT NULL,
              visibility TEXT NOT NULL DEFAULT 'private',
              kind TEXT NOT NULL DEFAULT 'custom',
              owner_principal_id TEXT
            )
            """,
        )
        _execute(
            conn,
            f"""
            CREATE TABLE IF NOT EXISTS cases (
              id TEXT PRIMARY KEY,
              library_id TEXT NOT NULL,
              title TEXT NOT NULL,
              created_at TEXT NOT NULL
            )
            """,
        )
        _execute(
            conn,
            f"""
            CREATE TABLE IF NOT EXISTS records (
              id TEXT PRIMARY KEY,
              library_id TEXT NOT NULL,
              case_id TEXT,
              status TEXT NOT NULL,
              problem TEXT NOT NULL,
              outcome TEXT NOT NULL,
              result_summary TEXT NOT NULL,
              payload_json {payload_type},
              created_by TEXT,
              created_at TEXT NOT NULL
            )
            """,
        )
        if not _column_exists(conn, "records", "created_by"):
            _execute(conn, "ALTER TABLE records ADD COLUMN created_by TEXT")
        _execute(conn, "CREATE INDEX IF NOT EXISTS idx_records_library_status ON records(library_id, status)")
        _execute(conn, "CREATE INDEX IF NOT EXISTS idx_records_case ON records(case_id)")
        _execute(conn, "CREATE INDEX IF NOT EXISTS idx_records_created_by ON records(created_by)")
        _execute(
            conn,
            """
            CREATE TABLE IF NOT EXISTS principals (
              id TEXT PRIMARY KEY,
              kind TEXT NOT NULL,
              display_name TEXT NOT NULL,
              created_at TEXT NOT NULL
            )
            """,
        )
        _execute(
            conn,
            """
            CREATE TABLE IF NOT EXISTS record_feedback (
              record_id TEXT NOT NULL,
              principal_id TEXT NOT NULL,
              vote INTEGER NOT NULL,
              created_at TEXT NOT NULL,
              updated_at TEXT NOT NULL,
              PRIMARY KEY (record_id, principal_id),
              CHECK (vote IN (1, -1))
            )
            """,
        )
        _execute(conn, "CREATE INDEX IF NOT EXISTS idx_record_feedback_record ON record_feedback(record_id)")
        _execute(
            conn,
            """
            CREATE TABLE IF NOT EXISTS record_relations (
              source_id TEXT NOT NULL,
              target_id TEXT NOT NULL,
              relation_type TEXT NOT NULL,
              created_at TEXT NOT NULL,
              PRIMARY KEY (source_id, target_id, relation_type)
            )
            """,
        )
        _execute(conn, "CREATE INDEX IF NOT EXISTS idx_record_relations_target ON record_relations(target_id, relation_type)")
        _execute(
            conn,
            f"""
            CREATE TABLE IF NOT EXISTS record_embeddings (
              record_id TEXT PRIMARY KEY,
              embedding {blob_type},
              model TEXT NOT NULL,
              created_at TEXT NOT NULL
            )
            """,
        )
        # library_id/status are plain columns required by the write path
        # (upsert_record_embedding) on BOTH backends. They must be added in the
        # schema transaction, independent of pgvector — only embedding_vec and
        # the HNSW index depend on the vector extension (see _migrate_pgvector).
        if not _column_exists(conn, "record_embeddings", "library_id"):
            _execute(conn, "ALTER TABLE record_embeddings ADD COLUMN library_id TEXT")
        if not _column_exists(conn, "record_embeddings", "status"):
            _execute(conn, "ALTER TABLE record_embeddings ADD COLUMN status TEXT NOT NULL DEFAULT 'active'")
        if not _column_exists(conn, "record_embeddings", "created_by"):
            _execute(conn, "ALTER TABLE record_embeddings ADD COLUMN created_by TEXT")
        if is_postgres():
            _execute(
                conn,
                """
                CREATE TABLE IF NOT EXISTS record_search_index (
                  record_id TEXT PRIMARY KEY,
                  library_id TEXT,
                  status TEXT NOT NULL,
                  created_by TEXT,
                  search_text TEXT NOT NULL DEFAULT '',
                  tags_text TEXT NOT NULL DEFAULT '',
                  search_tsv TSVECTOR NOT NULL,
                  tags_tsv TSVECTOR NOT NULL,
                  updated_at TEXT NOT NULL
                )
                """,
            )
        else:
            _execute(
                conn,
                """
                CREATE TABLE IF NOT EXISTS record_search_index (
                  record_id TEXT PRIMARY KEY,
                  library_id TEXT,
                  status TEXT NOT NULL,
                  created_by TEXT,
                  search_text TEXT NOT NULL DEFAULT '',
                  tags_text TEXT NOT NULL DEFAULT '',
                  updated_at TEXT NOT NULL
                )
                """,
            )
        if not _column_exists(conn, "record_search_index", "created_by"):
            _execute(conn, "ALTER TABLE record_search_index ADD COLUMN created_by TEXT")
        _execute(
            conn,
            """
            CREATE INDEX IF NOT EXISTS idx_record_search_visibility
            ON record_search_index (library_id, status, created_by)
            """,
        )
        _execute(
            conn,
            """
            CREATE INDEX IF NOT EXISTS idx_record_embeddings_visibility
            ON record_embeddings (library_id, status, created_by)
            """,
        )

        if not _fetchone(conn, "SELECT 1 FROM organizations WHERE id = ?", (settings.default_org_id,)):
            _execute(
                conn,
                "INSERT INTO organizations (id, name) VALUES (?, ?)",
                (settings.default_org_id, "Default Organization"),
            )
        if not _fetchone(conn, "SELECT 1 FROM libraries WHERE id = ?", (settings.default_library_id,)):
            _execute(
                conn,
                "INSERT INTO libraries (id, org_id, name, visibility) VALUES (?, ?, ?, ?)",
                (settings.default_library_id, settings.default_org_id, "Community Library", "public"),
            )
        else:
            _execute(
                conn,
                "UPDATE libraries SET name = ?, visibility = ? WHERE id = ?",
                ("Community Library", "public", settings.default_library_id),
            )

        if not _column_exists(conn, "libraries", "kind"):
            _execute(conn, "ALTER TABLE libraries ADD COLUMN kind TEXT NOT NULL DEFAULT 'custom'")
        if not _column_exists(conn, "libraries", "owner_principal_id"):
            _execute(conn, "ALTER TABLE libraries ADD COLUMN owner_principal_id TEXT")
        if not _column_exists(conn, "libraries", "active_record_count"):
            _execute(conn, "ALTER TABLE libraries ADD COLUMN active_record_count INTEGER NOT NULL DEFAULT 0")
        if not _column_exists(conn, "libraries", "storage_bytes"):
            _execute(conn, "ALTER TABLE libraries ADD COLUMN storage_bytes BIGINT NOT NULL DEFAULT 0")
        _execute(
            conn,
            """
            CREATE UNIQUE INDEX IF NOT EXISTS idx_libraries_personal_owner
            ON libraries (owner_principal_id)
            WHERE kind = 'personal' AND owner_principal_id IS NOT NULL
            """,
        )
        _execute(
            conn,
            "UPDATE libraries SET kind = ?, owner_principal_id = NULL WHERE id = ?",
            ("community", settings.default_library_id),
        )
        _sync_legacy_library(
            settings.default_library_id,
            org_id=settings.default_org_id,
            name="Community Library",
            visibility="public",
        )

        if not _column_exists(conn, "libraries", "deletion_protection"):
            _execute(conn, "ALTER TABLE libraries ADD COLUMN deletion_protection INTEGER NOT NULL DEFAULT 0")
        if not _column_exists(conn, "libraries", "retention_days"):
            _execute(conn, "ALTER TABLE libraries ADD COLUMN retention_days INTEGER NOT NULL DEFAULT 30")
        if not _column_exists(conn, "records", "trashed_at"):
            _execute(conn, "ALTER TABLE records ADD COLUMN trashed_at TEXT")
        if not _column_exists(conn, "libraries", "write_buffer_hours"):
            _execute(conn, "ALTER TABLE libraries ADD COLUMN write_buffer_hours INTEGER NOT NULL DEFAULT 24")
        if not _column_exists(conn, "records", "publish_at"):
            _execute(conn, "ALTER TABLE records ADD COLUMN publish_at TEXT")
        if not _column_exists(conn, "principals", "display_name_locked"):
            _execute(conn, "ALTER TABLE principals ADD COLUMN display_name_locked INTEGER NOT NULL DEFAULT 0")
        if not _column_exists(conn, "principals", "plan_code"):
            _execute(conn, "ALTER TABLE principals ADD COLUMN plan_code TEXT NOT NULL DEFAULT 'free'")
        if _column_exists(conn, "principals", "sso_user") and _column_exists(conn, "principals", "display_name_locked"):
            _execute(
                conn,
                """
                UPDATE principals SET display_name_locked = 1
                WHERE kind = 'user'
                  AND display_name_locked = 0
                  AND sso_user IS NOT NULL
                  AND display_name <> sso_user
                  AND length(display_name) >= 2
                """,
            )
        _execute(
            conn,
            """
            CREATE UNIQUE INDEX IF NOT EXISTS idx_principals_user_display_name
            ON principals (lower(display_name))
            WHERE kind = 'user'
            """,
        )
        if not _column_exists(conn, "record_relations", "source_deleted"):
            _execute(conn, "ALTER TABLE record_relations ADD COLUMN source_deleted INTEGER NOT NULL DEFAULT 0")

        if not _column_exists(conn, "organizations", "kind"):
            _execute(conn, "ALTER TABLE organizations ADD COLUMN kind TEXT NOT NULL DEFAULT 'custom'")
        if not _column_exists(conn, "organizations", "owner_principal_id"):
            _execute(conn, "ALTER TABLE organizations ADD COLUMN owner_principal_id TEXT")
        if not _column_exists(conn, "organizations", "billing_account_id"):
            _execute(conn, "ALTER TABLE organizations ADD COLUMN billing_account_id TEXT")

        # Billing P0 is additive so existing SQLite and Postgres installations
        # can bootstrap in place without a separate migration runner.
        _execute(
            conn,
            """
            CREATE TABLE IF NOT EXISTS plans (
              code TEXT PRIMARY KEY,
              scope TEXT NOT NULL,
              allow_readonly_grants INTEGER NOT NULL DEFAULT 0,
              max_libraries INTEGER NOT NULL,
              storage_bytes_per_library BIGINT NOT NULL DEFAULT 0,
              storage_bytes_total BIGINT NOT NULL DEFAULT 0,
              read_units_per_month INTEGER NOT NULL DEFAULT 0,
              included_seats INTEGER NOT NULL,
              max_keys INTEGER NOT NULL DEFAULT 0,
              requests_per_minute INTEGER NOT NULL DEFAULT 0,
              rpm INTEGER NOT NULL DEFAULT 0
            )
            """,
        )
        # Prefer BIGINT in CREATE (Team 10 GiB exceeds Postgres INT4). If an older
        # install already has INTEGER columns, widen them with a savepoint so a
        # failed ALTER cannot abort the whole initialize_database transaction.
        if is_postgres():
            for col in ("storage_bytes_per_library", "storage_bytes_total"):
                try:
                    _execute(conn, "SAVEPOINT ma3_plans_bigint")
                    _execute(
                        conn,
                        f"ALTER TABLE plans ALTER COLUMN {col} TYPE BIGINT",
                    )
                    _execute(conn, "RELEASE SAVEPOINT ma3_plans_bigint")
                except Exception:
                    try:
                        _execute(conn, "ROLLBACK TO SAVEPOINT ma3_plans_bigint")
                    except Exception:
                        pass
        for plan in (
            ("free", "personal", 0, 1, 10 * 1024 * 1024, 10 * 1024 * 1024, 10000, 1, 10, 60),
            ("pro", "personal", 1, 5, 100 * 1024 * 1024, 500 * 1024 * 1024, 100000, 1, 50, 120),
            ("team_stub", "org", 1, 3, 0, 1024 * 1024 * 1024, 50000, 3, 25, 120),
            ("team", "org", 1, 10, 0, 10 * 1024 * 1024 * 1024, 500000, 5, 200, 300),
        ):
            _execute(
                conn,
                """
                INSERT INTO plans (
                  code, scope, allow_readonly_grants, max_libraries,
                  storage_bytes_per_library, storage_bytes_total,
                  read_units_per_month, included_seats, max_keys, requests_per_minute
                ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                ON CONFLICT (code) DO NOTHING
                """,
                plan,
            )
        if not _column_exists(conn, "plans", "rpm"):
            _execute(conn, "ALTER TABLE plans ADD COLUMN rpm INTEGER NOT NULL DEFAULT 0")
        _execute(conn, "UPDATE plans SET rpm = requests_per_minute WHERE rpm = 0")
        _execute(
            conn,
            """
            CREATE TABLE IF NOT EXISTS usage_events (
              id TEXT PRIMARY KEY,
              billing_account_id TEXT NOT NULL,
              tool_name TEXT NOT NULL,
              units INTEGER NOT NULL,
              records_returned INTEGER NOT NULL,
              status_code INTEGER NOT NULL,
              created_at TEXT NOT NULL
            )
            """,
        )
        _execute(
            conn,
            """
            CREATE TABLE IF NOT EXISTS usage_monthly (
              billing_account_id TEXT NOT NULL,
              period_start TEXT NOT NULL,
              read_units BIGINT NOT NULL DEFAULT 0,
              PRIMARY KEY (billing_account_id, period_start)
            )
            """,
        )
        _execute(conn, "CREATE INDEX IF NOT EXISTS idx_usage_events_ba_created ON usage_events(billing_account_id, created_at)")
        _execute(
            conn,
            """
            CREATE TABLE IF NOT EXISTS billing_grace_notifications (
              billing_account_id TEXT NOT NULL,
              kind TEXT NOT NULL,
              grace_day TEXT NOT NULL,
              created_at TEXT NOT NULL,
              PRIMARY KEY (billing_account_id, kind, grace_day)
            )
            """,
        )
        _execute(
            conn,
            """
            CREATE TABLE IF NOT EXISTS billing_accounts (
              id TEXT PRIMARY KEY,
              owner_type TEXT NOT NULL,
              owner_id TEXT NOT NULL,
              plan_code TEXT NOT NULL,
              status TEXT NOT NULL DEFAULT 'active',
              current_period_start TEXT NOT NULL,
              current_period_end TEXT NOT NULL,
              provider TEXT,
              provider_customer_id TEXT,
              provider_subscription_id TEXT,
              created_at TEXT NOT NULL,
              UNIQUE(owner_type, owner_id)
            )
            """,
        )
        _execute(
            conn,
            """
            CREATE TABLE IF NOT EXISTS quota_overrides (
              billing_account_id TEXT NOT NULL,
              quota_key TEXT NOT NULL,
              value BIGINT NOT NULL,
              reason TEXT,
              expires_at TEXT,
              PRIMARY KEY (billing_account_id, quota_key)
            )
            """,
        )
        _execute(
            conn,
            """
            CREATE TABLE IF NOT EXISTS billing_events (
              id TEXT PRIMARY KEY,
              provider TEXT,
              provider_event_id TEXT,
              type TEXT NOT NULL,
              billing_account_id TEXT,
              payload_json TEXT,
              processed_at TEXT,
              created_at TEXT NOT NULL
            )
            """,
        )
        _execute(
            conn,
            "CREATE UNIQUE INDEX IF NOT EXISTS idx_billing_events_provider_event "
            "ON billing_events(provider, provider_event_id) "
            "WHERE provider_event_id IS NOT NULL",
        )
        if is_postgres():
            problem_length = "octet_length(records.problem)"
            outcome_length = "octet_length(records.outcome)"
            result_length = "octet_length(records.result_summary)"
            payload_length = "octet_length(records.payload_json::text)"
        else:
            problem_length = "length(CAST(records.problem AS BLOB))"
            outcome_length = "length(CAST(records.outcome AS BLOB))"
            result_length = "length(CAST(records.result_summary AS BLOB))"
            payload_length = "length(CAST(records.payload_json AS BLOB))"
        _execute(
            conn,
            f"""
            UPDATE libraries SET
              active_record_count = (
                SELECT COUNT(*) FROM records
                WHERE records.library_id = libraries.id
                  AND records.status IN ('active', 'buffered', 'draft')
              ),
              storage_bytes = (
                SELECT COALESCE(SUM(
                  {problem_length} + {outcome_length}
                  + {result_length} + {payload_length}
                ), 0)
                FROM records
                WHERE records.library_id = libraries.id
                  AND records.status IN ('active', 'buffered', 'draft')
              )
            """,
        )

        _execute(
            conn,
            """
            CREATE TABLE IF NOT EXISTS local_accounts (
              username TEXT PRIMARY KEY,
              password_hash TEXT NOT NULL,
              principal_id TEXT NOT NULL UNIQUE,
              is_admin INTEGER NOT NULL DEFAULT 0,
              created_at TEXT NOT NULL
            )
            """,
        )
        _execute(conn, "CREATE INDEX IF NOT EXISTS idx_local_accounts_principal ON local_accounts(principal_id)")

        _execute(
            conn,
            """
            CREATE TABLE IF NOT EXISTS instance_settings (
              key TEXT PRIMARY KEY,
              value TEXT NOT NULL,
              updated_at TEXT NOT NULL
            )
            """,
        )

        _execute(
            conn,
            """
            CREATE TABLE IF NOT EXISTS org_members (
              org_id TEXT NOT NULL,
              principal_id TEXT NOT NULL,
              role TEXT NOT NULL CHECK (role IN ('admin', 'member')),
              seat_status TEXT NOT NULL DEFAULT 'active'
                CHECK (seat_status IN ('active', 'pending', 'removed')),
              joined_at TEXT NOT NULL,
              alias TEXT,
              PRIMARY KEY (org_id, principal_id)
            )
            """,
        )
        if not _column_exists(conn, "org_members", "alias"):
            _execute(conn, "ALTER TABLE org_members ADD COLUMN alias TEXT")
        _execute(
            conn,
            "CREATE INDEX IF NOT EXISTS idx_org_members_principal ON org_members (principal_id, seat_status)",
        )

        _execute(
            conn,
            """
            CREATE TABLE IF NOT EXISTS org_invites (
              id TEXT PRIMARY KEY,
              org_id TEXT NOT NULL,
              token_hash TEXT NOT NULL UNIQUE,
              role TEXT NOT NULL DEFAULT 'member'
                CHECK (role IN ('admin', 'member')),
              member_alias TEXT,
              max_uses INTEGER NOT NULL DEFAULT 1,
              uses_count INTEGER NOT NULL DEFAULT 0,
              created_by TEXT NOT NULL,
              created_at TEXT NOT NULL,
              expires_at TEXT,
              revoked_at TEXT,
              last_redeemed_at TEXT,
              last_redeemed_by TEXT
            )
            """,
        )
        if not _column_exists(conn, "org_invites", "member_alias"):
            _execute(conn, "ALTER TABLE org_invites ADD COLUMN member_alias TEXT")
        _execute(
            conn,
            "CREATE INDEX IF NOT EXISTS idx_org_invites_org ON org_invites (org_id, revoked_at)",
        )
        _execute(
            conn,
            """
            CREATE TABLE IF NOT EXISTS org_invite_redemptions (
              invite_id TEXT NOT NULL,
              principal_id TEXT NOT NULL,
              redeemed_at TEXT NOT NULL,
              PRIMARY KEY (invite_id, principal_id)
            )
            """,
        )

        _execute(
            conn,
            """
            CREATE TABLE IF NOT EXISTS library_grants (
              library_id TEXT NOT NULL,
              principal_id TEXT NOT NULL,
              role TEXT NOT NULL CHECK (role IN ('reader', 'writer', 'maintainer')),
              created_at TEXT NOT NULL,
              created_by TEXT,
              PRIMARY KEY (library_id, principal_id)
            )
            """,
        )
        _execute(
            conn,
            "CREATE INDEX IF NOT EXISTS idx_library_grants_principal ON library_grants (principal_id)",
        )

        _execute(
            conn,
            """
            CREATE TABLE IF NOT EXISTS write_audit_log (
              id TEXT PRIMARY KEY,
              record_id TEXT NOT NULL,
              library_id TEXT NOT NULL,
              principal_id TEXT NOT NULL,
              api_key_id TEXT NOT NULL,
              report_kind TEXT NOT NULL,
              confirmation TEXT NOT NULL,
              created_at TEXT NOT NULL
            )
            """,
        )
        _execute(conn, "CREATE INDEX IF NOT EXISTS idx_write_audit_principal ON write_audit_log (principal_id, created_at DESC)")
        _execute(conn, "CREATE INDEX IF NOT EXISTS idx_write_audit_record ON write_audit_log (record_id)")

        _execute(
            conn,
            """
            CREATE TABLE IF NOT EXISTS record_deletions (
              record_id TEXT PRIMARY KEY,
              library_id TEXT NOT NULL,
              deleted_by TEXT NOT NULL,
              deleted_at TEXT NOT NULL
            )
            """,
        )

        _execute(
            conn,
            """
            CREATE TABLE IF NOT EXISTS report_idempotency (
              idempotency_key TEXT NOT NULL,
              principal_id TEXT NOT NULL,
              record_id TEXT NOT NULL,
              payload_hash TEXT NOT NULL,
              created_at TEXT NOT NULL,
              PRIMARY KEY (idempotency_key, principal_id)
            )
            """,
        )

        # DB-backed API keys (design/08 §4.2, Phase 2). CREATE IF NOT EXISTS is a
        # no-op where these tables were provisioned by the earlier v4 key-issuance
        # API (e.g. 202), and creates them for fresh installs / sqlite tests.
        _execute(
            conn,
            """
            CREATE TABLE IF NOT EXISTS api_keys (
              key_id TEXT PRIMARY KEY,
              key_hash TEXT NOT NULL UNIQUE,
              principal_id TEXT NOT NULL,
              label TEXT NOT NULL DEFAULT '',
              created_at TEXT NOT NULL,
              created_by TEXT,
              last_used_at TEXT,
              expires_at TEXT,
              revoked_at TEXT
            )
            """,
        )
        _execute(conn, "CREATE INDEX IF NOT EXISTS idx_api_keys_hash ON api_keys (key_hash)")
        _execute(conn, "CREATE INDEX IF NOT EXISTS idx_api_keys_principal ON api_keys (principal_id)")
        if not _column_exists(conn, "api_keys", "key_prefix"):
            _execute(conn, "ALTER TABLE api_keys ADD COLUMN key_prefix TEXT")
        if not _column_exists(conn, "api_keys", "key_ciphertext"):
            _execute(conn, "ALTER TABLE api_keys ADD COLUMN key_ciphertext TEXT")
        if not _column_exists(conn, "api_keys", "billing_account_id"):
            _execute(conn, "ALTER TABLE api_keys ADD COLUMN billing_account_id TEXT")
        _execute(
            conn,
            """
            CREATE TABLE IF NOT EXISTS api_key_grants (
              key_id TEXT NOT NULL,
              library_id TEXT NOT NULL,
              role TEXT NOT NULL,
              PRIMARY KEY (key_id, library_id)
            )
            """,
        )
        _execute(
            conn,
            """
            CREATE TABLE IF NOT EXISTS mcp_oauth_tokens (
              token_id TEXT PRIMARY KEY,
              token_hash TEXT NOT NULL UNIQUE,
              principal_id TEXT NOT NULL,
              resource TEXT NOT NULL,
              scope TEXT NOT NULL DEFAULT '',
              client_id TEXT NOT NULL DEFAULT '',
              expires_at TEXT NOT NULL,
              created_at TEXT NOT NULL,
              revoked_at TEXT
            )
            """,
        )
        _execute(conn, "CREATE INDEX IF NOT EXISTS idx_mcp_oauth_tokens_hash ON mcp_oauth_tokens (token_hash)")
        _execute(
            conn,
            "CREATE INDEX IF NOT EXISTS idx_mcp_oauth_tokens_principal ON mcp_oauth_tokens (principal_id)",
        )
        _execute(
            conn,
            """
            CREATE TABLE IF NOT EXISTS mcp_oauth_auth_codes (
              code_id TEXT PRIMARY KEY,
              code_hash TEXT NOT NULL UNIQUE,
              principal_id TEXT NOT NULL,
              client_id TEXT NOT NULL,
              redirect_uri TEXT NOT NULL,
              code_challenge TEXT NOT NULL,
              code_challenge_method TEXT NOT NULL DEFAULT 'S256',
              resource TEXT NOT NULL,
              scope TEXT NOT NULL DEFAULT '',
              expires_at TEXT NOT NULL,
              created_at TEXT NOT NULL,
              consumed_at TEXT
            )
            """,
        )
        _execute(conn, "CREATE INDEX IF NOT EXISTS idx_mcp_oauth_auth_codes_hash ON mcp_oauth_auth_codes (code_hash)")

    # Attribute pre-existing records to their authors so ma3_list_my_writes can
    # enumerate historical uploads. Idempotent; runs after the schema commits.
    backfill_write_audit_log()
    # Lazy import keeps db usable by billing_service during its own operations.
    from app.services.billing_service import run_billing_backfill
    run_billing_backfill()

    # pgvector setup runs in its OWN connection/transaction. CREATE EXTENSION
    # fails when the pgvector package is absent, which aborts the transaction;
    # keeping it out of the schema transaction above prevents that failure from
    # rolling back all table creation (commit on an aborted tx = rollback).
    if is_postgres():
        _run_pgvector_migration()


def _run_pgvector_migration() -> None:
    try:
        with connect() as conn:
            _migrate_pgvector(conn)
    except Exception:
        pass


def _migrate_pgvector(conn: Any) -> None:
    global _pgvector_ready
    _pgvector_ready = False
    # The app role (e.g. ma3user) often lacks CREATE EXTENSION; deploys pre-create
    # the extension as a superuser. Only attempt CREATE when it is actually missing
    # so a permission error does not abort the rest of the vector migration (which
    # adds embedding_vec + the HNSW index and must run on a fresh schema too).
    already = _fetchone(conn, "SELECT 1 FROM pg_extension WHERE extname = 'vector'")
    if not already:
        try:
            _execute(conn, "CREATE EXTENSION IF NOT EXISTS vector")
        except Exception:
            return
    dim = settings.embedding_dim
    if not _column_exists(conn, "record_embeddings", "library_id"):
        _execute(conn, "ALTER TABLE record_embeddings ADD COLUMN library_id TEXT")
    if not _column_exists(conn, "record_embeddings", "status"):
        _execute(conn, f"ALTER TABLE record_embeddings ADD COLUMN status TEXT NOT NULL DEFAULT 'active'")
    if not _column_exists(conn, "record_embeddings", "created_by"):
        _execute(conn, "ALTER TABLE record_embeddings ADD COLUMN created_by TEXT")
    vec_col = f"embedding_vec vector({dim})"
    if not _column_exists(conn, "record_embeddings", "embedding_vec"):
        _execute(conn, f"ALTER TABLE record_embeddings ADD COLUMN {vec_col}")
    _execute(
        conn,
        """
        UPDATE record_embeddings e
        SET library_id = r.library_id,
            status = r.status,
            created_by = r.created_by
        FROM records r
        WHERE r.id = e.record_id
          AND (e.library_id IS NULL OR e.created_by IS NULL)
        """,
    )
    rows = _fetchall(
        conn,
        "SELECT record_id, embedding FROM record_embeddings WHERE embedding_vec IS NULL",
    )
    from app.services.embedding_service import deserialize_embedding, vector_as_list

    for row in rows:
        blob = row["embedding"]
        if blob is None:
            continue
        if isinstance(blob, memoryview):
            blob = blob.tobytes()
        try:
            vec = vector_as_list(deserialize_embedding(blob))
        except Exception:
            continue
        _execute(
            conn,
            "UPDATE record_embeddings SET embedding_vec = ?::vector WHERE record_id = ?",
            (vec, row["record_id"]),
        )
    try:
        _execute(
            conn,
            f"""
            CREATE INDEX IF NOT EXISTS idx_record_embeddings_hnsw
            ON record_embeddings USING hnsw (embedding_vec vector_cosine_ops)
            WITH (m = 16, ef_construction = 64)
            """,
        )
    except Exception:
        pass
    _pgvector_ready = True


def new_id(prefix: str) -> str:
    return f"{prefix}_{uuid.uuid4().hex[:12]}"


def _search_tokens(problem: str) -> list[str]:
    import re

    tokens = [t for t in re.split(r"\s+", problem.strip()) if len(t) >= 2]
    return tokens[:10] or [problem[:200]]


def _fetch_records_by_ids(
    record_ids: list[str],
    library_ids: set[str],
    *,
    active_only: bool = True,
    include_payload: bool = False,
    principal_id: str | None = None,
) -> list[dict[str, Any]]:
    if not record_ids or not library_ids:
        return []
    id_placeholders = ",".join("?" for _ in record_ids)
    lib_placeholders = ",".join("?" for _ in library_ids)
    payload_col = ", payload_json" if include_payload else ""
    params: list[Any] = [*record_ids, *library_ids]
    if active_only and principal_id:
        status_clause = " AND (status = 'active' OR (status = 'buffered' AND created_by = ?))"
        params.append(principal_id)
    else:
        status_clause = " AND status = 'active'" if active_only else ""
    query = f"""
        SELECT id, library_id, case_id, status, problem, outcome, result_summary, created_at{payload_col}
        FROM records
        WHERE id IN ({id_placeholders})
          AND library_id IN ({lib_placeholders}){status_clause}
    """
    with connect() as conn:
        rows = _fetchall(conn, query, params)
    out: list[dict[str, Any]] = []
    for row in rows:
        item = _row_dict(row)
        if include_payload and "payload_json" in item:
            payload = item.pop("payload_json")
            if isinstance(payload, str):
                item["payload"] = json.loads(payload)
            else:
                item["payload"] = payload
        out.append(item)
    return out


def _list_searchable_record_ids(
    library_ids: set[str],
    limit: int | None = None,
    *,
    principal_id: str | None = None,
) -> set[str]:
    if not library_ids:
        return set()
    if limit is None:
        limit = settings.vector_scan_limit
    placeholders = ",".join("?" for _ in library_ids)
    params: list[Any] = list(library_ids)
    if principal_id:
        status_clause = "(status = 'active' OR (status = 'buffered' AND created_by = ?))"
        params.append(principal_id)
    else:
        status_clause = "status = 'active'"
    query = f"""
        SELECT id
        FROM records
        WHERE library_id IN ({placeholders}) AND {status_clause}
        ORDER BY created_at DESC
        LIMIT ?
    """
    params.append(limit)
    with connect() as conn:
        rows = _fetchall(conn, query, params)
    return {str(row["id"]) for row in rows}


def count_active_records(library_ids: set[str] | None = None) -> int:
    with connect() as conn:
        if library_ids:
            placeholders = ",".join("?" for _ in library_ids)
            row = _fetchone(
                conn,
                f"SELECT COUNT(*) AS c FROM records WHERE status = 'active' AND library_id IN ({placeholders})",
                list(library_ids),
            )
        else:
            row = _fetchone(conn, "SELECT COUNT(*) AS c FROM records WHERE status = 'active'")
    return int(row["c"])


def get_embeddings_batch(record_ids: set[str]) -> dict[str, Any]:
    if not record_ids:
        return {}
    from app.services.embedding_service import deserialize_embedding

    placeholders = ",".join("?" for _ in record_ids)
    with connect() as conn:
        rows = _fetchall(
            conn,
            f"SELECT record_id, embedding FROM record_embeddings WHERE record_id IN ({placeholders})",
            list(record_ids),
        )
    return {str(row["record_id"]): deserialize_embedding(row["embedding"]) for row in rows}


def count_embeddings() -> int:
    with connect() as conn:
        if not _table_exists(conn, "record_embeddings"):
            return 0
        row = _fetchone(conn, "SELECT COUNT(*) AS c FROM record_embeddings")
    return int(row["c"])


def _record_index_text(
    *,
    problem: str,
    outcome: str,
    result_summary: str,
    payload: dict[str, Any],
) -> tuple[str, str]:
    parts = [problem, outcome, result_summary]
    for action in payload.get("actions") or []:
        if isinstance(action, dict) and action.get("action"):
            parts.append(str(action["action"]))
    for item in payload.get("evidence") or []:
        if isinstance(item, dict) and item.get("summary"):
            parts.append(str(item["summary"]))
    for key in ("applicable_if", "not_applicable_if"):
        for rule in payload.get(key) or []:
            parts.append(str(rule))
    env = payload.get("environment")
    if isinstance(env, dict):
        parts.extend(f"{k}={v}" for k, v in env.items() if v is not None)
    target = payload.get("target")
    if isinstance(target, dict):
        parts.extend(str(target.get(k)) for k in ("product", "component") if target.get(k))
    search_text = " ".join(part for part in parts if part)
    tags = payload.get("tags") or []
    tags_text = " ".join(str(tag) for tag in tags)
    return search_text, tags_text


def upsert_record_search_index(
    *,
    record_id: str,
    library_id: str,
    status: str,
    created_by: str | None,
    search_text: str,
    tags_text: str,
    updated_at: str,
) -> None:
    with connect() as conn:
        if is_postgres():
            _execute(
                conn,
                """
                INSERT INTO record_search_index (
                    record_id, library_id, status, created_by, search_text, tags_text,
                    search_tsv, tags_tsv, updated_at
                )
                VALUES (?, ?, ?, ?, ?, ?, to_tsvector('simple', ?), to_tsvector('simple', ?), ?)
                ON CONFLICT (record_id) DO UPDATE SET
                    library_id = EXCLUDED.library_id,
                    status = EXCLUDED.status,
                    created_by = EXCLUDED.created_by,
                    search_text = EXCLUDED.search_text,
                    tags_text = EXCLUDED.tags_text,
                    search_tsv = EXCLUDED.search_tsv,
                    tags_tsv = EXCLUDED.tags_tsv,
                    updated_at = EXCLUDED.updated_at
                """,
                (
                    record_id,
                    library_id,
                    status,
                    created_by,
                    search_text,
                    tags_text,
                    search_text,
                    tags_text,
                    updated_at,
                ),
            )
            return
        _execute(
            conn,
            """
            INSERT INTO record_search_index (
                record_id, library_id, status, created_by, search_text, tags_text, updated_at
            )
            VALUES (?, ?, ?, ?, ?, ?, ?)
            ON CONFLICT (record_id) DO UPDATE SET
                library_id = excluded.library_id,
                status = excluded.status,
                created_by = excluded.created_by,
                search_text = excluded.search_text,
                tags_text = excluded.tags_text,
                updated_at = excluded.updated_at
            """,
            (record_id, library_id, status, created_by, search_text, tags_text, updated_at),
        )


def upsert_record_embedding(
    *,
    record_id: str,
    embedding: bytes,
    model: str,
    created_at: str,
    library_id: str,
    status: str,
    created_by: str | None,
) -> None:
    from app.services.embedding_service import deserialize_embedding, vector_as_list

    with connect() as conn:
        vec_list: list[float] | None = None
        if is_postgres() and pgvector_ready():
            try:
                vec_list = vector_as_list(deserialize_embedding(embedding))
            except Exception:
                vec_list = None
        if is_postgres() and vec_list is not None:
            _execute(
                conn,
                """
                INSERT INTO record_embeddings (
                    record_id, embedding, model, created_at, library_id, status, created_by, embedding_vec
                )
                VALUES (?, ?, ?, ?, ?, ?, ?, ?::vector)
                ON CONFLICT (record_id) DO UPDATE SET
                    embedding = EXCLUDED.embedding,
                    model = EXCLUDED.model,
                    created_at = EXCLUDED.created_at,
                    library_id = EXCLUDED.library_id,
                    status = EXCLUDED.status,
                    created_by = EXCLUDED.created_by,
                    embedding_vec = EXCLUDED.embedding_vec
                """,
                (record_id, embedding, model, created_at, library_id, status, created_by, vec_list),
            )
            return
        if is_postgres():
            _execute(
                conn,
                """
                INSERT INTO record_embeddings (record_id, embedding, model, created_at, library_id, status, created_by)
                VALUES (?, ?, ?, ?, ?, ?, ?)
                ON CONFLICT (record_id) DO UPDATE SET
                    embedding = EXCLUDED.embedding,
                    model = EXCLUDED.model,
                    created_at = EXCLUDED.created_at,
                    library_id = EXCLUDED.library_id,
                    status = EXCLUDED.status,
                    created_by = EXCLUDED.created_by
                """,
                (record_id, embedding, model, created_at, library_id, status, created_by),
            )
            return
        _execute(
            conn,
            """
            INSERT INTO record_embeddings (record_id, embedding, model, created_at, library_id, status, created_by)
            VALUES (?, ?, ?, ?, ?, ?, ?)
            ON CONFLICT (record_id) DO UPDATE SET
                embedding = excluded.embedding,
                model = excluded.model,
                created_at = excluded.created_at,
                library_id = excluded.library_id,
                status = excluded.status,
                created_by = excluded.created_by
            """,
            (record_id, embedding, model, created_at, library_id, status, created_by),
        )


def index_record(
    *,
    record_id: str,
    library_id: str,
    status: str,
    created_by: str | None,
    problem: str,
    outcome: str,
    result_summary: str,
    payload: dict[str, Any],
    created_at: str,
) -> None:
    from app.core.config import settings as app_settings
    from app.services.embedding_service import embed_record_text, serialize_embedding

    search_text, tags_text = _record_index_text(
        problem=problem,
        outcome=outcome,
        result_summary=result_summary,
        payload=payload,
    )
    upsert_record_search_index(
        record_id=record_id,
        library_id=library_id,
        status=status,
        created_by=created_by,
        search_text=search_text,
        tags_text=tags_text,
        updated_at=created_at,
    )
    if status == "invalid":
        _delete_record_embeddings(record_id)
        return
    if app_settings.disable_embeddings:
        return
    vector = embed_record_text(
        problem=problem,
        outcome=outcome,
        result_summary=result_summary,
        payload=payload,
    )
    if vector is None:
        return
    model_name = app_settings.embedding_model.rsplit("/", 1)[-1]
    upsert_record_embedding(
        record_id=record_id,
        embedding=serialize_embedding(vector),
        model=model_name,
        created_at=created_at,
        library_id=library_id,
        status=status,
        created_by=created_by,
    )


def ann_vector_search(
    library_ids: set[str],
    query_vector: Any,
    limit: int,
    *,
    principal_id: str | None = None,
) -> dict[str, float]:
    if not pgvector_ready() or not library_ids:
        return {}
    from app.services.embedding_service import vector_as_list

    try:
        vec_list = vector_as_list(query_vector)
    except Exception:
        return {}
    placeholders = ",".join("?" for _ in library_ids)
    if principal_id:
        status_clause = "(status = 'active' OR (status = 'buffered' AND created_by = ?))"
    else:
        status_clause = "status = 'active'"
    sql = f"""
        SELECT record_id, 1 - (embedding_vec <=> ?::vector) AS score
        FROM record_embeddings
        WHERE embedding_vec IS NOT NULL
          AND library_id IN ({placeholders})
          AND {status_clause}
        ORDER BY embedding_vec <=> ?::vector
        LIMIT ?
    """
    params: list[Any] = [vec_list, *library_ids]
    if principal_id:
        params.append(principal_id)
    params.extend([vec_list, limit])
    with connect() as conn:
        _execute(conn, "SET LOCAL hnsw.ef_search = 80")
        rows = _fetchall(conn, sql, params)
    out: dict[str, float] = {}
    for row in rows:
        score = max(0.0, float(row["score"]))
        if score > 0:
            out[str(row["record_id"])] = score
    return out


def get_idempotent_report(idempotency_key: str, principal_id: str) -> dict[str, Any] | None:
    with connect() as conn:
        row = _fetchone(
            conn,
            """
            SELECT idempotency_key, principal_id, record_id, payload_hash, created_at
            FROM report_idempotency
            WHERE idempotency_key = ? AND principal_id = ?
            """,
            (idempotency_key, principal_id),
        )
    return _row_dict(row) if row else None


def insert_record(
    *,
    library_id: str,
    case_id: str | None,
    status: str,
    problem: str,
    outcome: str,
    result_summary: str,
    payload: dict[str, Any],
    idempotency_key: str | None = None,
    principal_id: str | None = None,
    payload_hash: str | None = None,
    publish_at: str | None = None,
) -> dict[str, Any]:
    from datetime import datetime, timezone

    rid = new_id("vk")
    now = datetime.now(timezone.utc).replace(microsecond=0).isoformat()
    raw = json.dumps(payload)
    idempotent_replay = False
    with connect() as conn:
        if idempotency_key and principal_id:
            existing = _fetchone(
                conn,
                """
                SELECT record_id, payload_hash
                FROM report_idempotency
                WHERE idempotency_key = ? AND principal_id = ?
                """,
                (idempotency_key, principal_id),
            )
            if existing:
                if payload_hash and str(existing["payload_hash"]) != payload_hash:
                    from fastapi import HTTPException

                    raise HTTPException(status_code=409, detail="idempotency_key reused with different payload")
                rid = str(existing["record_id"])
                idempotent_replay = True
                row = _fetchone(conn, "SELECT library_id, case_id, status, created_at FROM records WHERE id = ?", (rid,))
                if not row:
                    idempotent_replay = False
                else:
                    return {
                        "record_id": rid,
                        "library_id": row["library_id"],
                        "case_id": row["case_id"],
                        "status": row["status"],
                        "created_at": row["created_at"],
                        "idempotent_replay": True,
                    }
        if is_postgres():
            _execute(
                conn,
                """
                INSERT INTO records (id, library_id, case_id, status, problem, outcome, result_summary, payload_json, created_by, created_at, publish_at)
                VALUES (?, ?, ?, ?, ?, ?, ?, ?::jsonb, ?, ?, ?)
                """,
                (rid, library_id, case_id, status, problem, outcome, result_summary, raw, principal_id, now, publish_at),
            )
        if status in _QUOTA_RECORD_STATUSES:
            if not is_postgres():
                _execute(
                    conn,
                    """
                    INSERT INTO records (id, library_id, case_id, status, problem, outcome, result_summary, payload_json, created_by, created_at, publish_at)
                    VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                    """,
                    (rid, library_id, case_id, status, problem, outcome, result_summary, raw, principal_id, now, publish_at),
                )
            _execute(
                conn,
                """
                UPDATE libraries
                SET active_record_count = active_record_count + 1,
                    storage_bytes = storage_bytes + ?
                WHERE id = ?
                """,
                (
                    len(problem.encode("utf-8"))
                    + len(outcome.encode("utf-8"))
                    + len(result_summary.encode("utf-8"))
                    + len(raw.encode("utf-8")),
                    library_id,
                ),
            )
            if is_postgres():
                problem_length = "octet_length(problem)"
                outcome_length = "octet_length(outcome)"
                result_length = "octet_length(result_summary)"
                payload_length = "octet_length(payload_json::text)"
            else:
                problem_length = "length(CAST(problem AS BLOB))"
                outcome_length = "length(CAST(outcome AS BLOB))"
                result_length = "length(CAST(result_summary AS BLOB))"
                payload_length = "length(CAST(payload_json AS BLOB))"
            _execute(
                conn,
                f"""
                UPDATE libraries SET
                  active_record_count = (
                    SELECT COUNT(*) FROM records
                    WHERE library_id = ? AND status IN ('active', 'buffered', 'draft')
                  ),
                  storage_bytes = (
                    SELECT COALESCE(SUM({problem_length} + {outcome_length}
                      + {result_length} + {payload_length}), 0)
                    FROM records
                    WHERE library_id = ? AND status IN ('active', 'buffered', 'draft')
                  )
                WHERE id = ?
                """,
                (library_id, library_id, library_id),
            )
        else:
            _execute(
                conn,
                """
                INSERT INTO records (id, library_id, case_id, status, problem, outcome, result_summary, payload_json, created_by, created_at, publish_at)
                VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                """,
                (rid, library_id, case_id, status, problem, outcome, result_summary, raw, principal_id, now, publish_at),
            )
        if idempotency_key and principal_id and payload_hash:
            _execute(
                conn,
                """
                INSERT INTO report_idempotency (idempotency_key, principal_id, record_id, payload_hash, created_at)
                VALUES (?, ?, ?, ?, ?)
                ON CONFLICT (idempotency_key, principal_id) DO NOTHING
                """,
                (idempotency_key, principal_id, rid, payload_hash, now),
            )
            winner = _fetchone(
                conn,
                """
                SELECT record_id, payload_hash
                FROM report_idempotency
                WHERE idempotency_key = ? AND principal_id = ?
                """,
                (idempotency_key, principal_id),
            )
            if winner and str(winner["record_id"]) != rid:
                _execute(conn, "DELETE FROM records WHERE id = ?", (rid,))
                if payload_hash != str(winner["payload_hash"]):
                    from fastapi import HTTPException

                    raise HTTPException(status_code=409, detail="idempotency_key reused with different payload")
                rid = str(winner["record_id"])
                idempotent_replay = True
                row = _fetchone(conn, "SELECT library_id, case_id, status, created_at FROM records WHERE id = ?", (rid,))
                if row:
                    return {
                        "record_id": rid,
                        "library_id": row["library_id"],
                        "case_id": row["case_id"],
                        "status": row["status"],
                        "created_at": row["created_at"],
                        "idempotent_replay": True,
                    }
    if idempotent_replay:
        sync_record_search_index(rid)
        row = get_record(rid)
        return {
            "record_id": rid,
            "library_id": row["library_id"] if row else library_id,
            "case_id": row["case_id"] if row else case_id,
            "status": row["status"] if row else status,
            "created_at": row["created_at"] if row else now,
            "idempotent_replay": True,
        }
    index_record(
        record_id=rid,
        library_id=library_id,
        status=status,
        created_by=principal_id,
        problem=problem,
        outcome=outcome,
        result_summary=result_summary,
        payload=payload,
        created_at=now,
    )
    result = {
        "record_id": rid,
        "library_id": library_id,
        "case_id": case_id,
        "status": status,
        "created_at": now,
        "idempotent_replay": False,
    }
    if status == "buffered":
        result["publish_at"] = publish_at
    return result


def get_record(record_id: str) -> dict[str, Any] | None:
    with connect() as conn:
        row = _fetchone(conn, "SELECT * FROM records WHERE id = ?", (record_id,))
    if not row:
        return None
    out = _row_dict(row)
    payload = out.pop("payload_json")
    if isinstance(payload, str):
        out["payload"] = json.loads(payload)
    else:
        out["payload"] = payload
    return out


def set_record_feedback(record_id: str, principal_id: str, vote: int) -> None:
    from datetime import datetime, timezone

    now = datetime.now(timezone.utc).replace(microsecond=0).isoformat()
    with connect() as conn:
        _execute(
            conn,
            """
            INSERT INTO record_feedback (record_id, principal_id, vote, created_at, updated_at)
            VALUES (?, ?, ?, ?, ?)
            ON CONFLICT (record_id, principal_id) DO UPDATE SET
              vote = excluded.vote,
              updated_at = excluded.updated_at
            """,
            (record_id, principal_id, vote, now, now),
        )


def clear_record_feedback(record_id: str, principal_id: str) -> None:
    with connect() as conn:
        _execute(
            conn,
            "DELETE FROM record_feedback WHERE record_id = ? AND principal_id = ?",
            (record_id, principal_id),
        )


def get_feedback_summaries(
    record_ids: list[str],
    *,
    principal_id: str | None = None,
) -> dict[str, dict[str, Any]]:
    if not record_ids:
        return {}
    placeholders = ",".join("?" for _ in record_ids)
    with connect() as conn:
        rows = _fetchall(
            conn,
            f"""
            SELECT record_id,
                   SUM(CASE WHEN vote = 1 THEN 1 ELSE 0 END) AS up,
                   SUM(CASE WHEN vote = -1 THEN 1 ELSE 0 END) AS down
            FROM record_feedback
            WHERE record_id IN ({placeholders})
            GROUP BY record_id
            """,
            record_ids,
        )
        my_votes: dict[str, int] = {}
        if principal_id:
            mine = _fetchall(
                conn,
                f"""
                SELECT record_id, vote
                FROM record_feedback
                WHERE principal_id = ? AND record_id IN ({placeholders})
                """,
                [principal_id, *record_ids],
            )
            my_votes = {str(r["record_id"]): int(r["vote"]) for r in mine}

    out: dict[str, dict[str, Any]] = {}
    seen = set(record_ids)
    for row in rows:
        rid = str(row["record_id"])
        seen.discard(rid)
        out[rid] = _feedback_summary_row(int(row["up"]), int(row["down"]), my_votes.get(rid))
    for rid in seen:
        out[rid] = _feedback_summary_row(0, 0, my_votes.get(rid))
    return out


def _feedback_summary_row(up: int, down: int, my_vote: int | None) -> dict[str, Any]:
    summary: dict[str, Any] = {"up": up, "down": down}
    if my_vote is not None:
        summary["my_vote"] = "up" if my_vote == 1 else "down"
    return summary


def list_drafts(library_id: str, limit: int, offset: int, *, include_payload: bool = False) -> list[dict[str, Any]]:
    payload_col = ", payload_json" if include_payload else ""
    with connect() as conn:
        rows = _fetchall(
            conn,
            f"""
            SELECT id, library_id, case_id, status, problem, outcome, result_summary, created_at{payload_col}
            FROM records WHERE library_id = ? AND status = 'draft'
            ORDER BY created_at DESC LIMIT ? OFFSET ?
            """,
            (library_id, limit, offset),
        )
    out: list[dict[str, Any]] = []
    for row in rows:
        item = _row_dict(row)
        if include_payload and "payload_json" in item:
            payload = item.pop("payload_json")
            if isinstance(payload, str):
                item["payload"] = json.loads(payload)
            else:
                item["payload"] = payload
        out.append(item)
    return out


def set_record_status(record_id: str, status: str) -> dict[str, Any] | None:
    with connect() as conn:
        _execute(conn, "UPDATE records SET status = ? WHERE id = ?", (status, record_id))
    sync_record_search_index(record_id)
    return get_record(record_id)


def sync_record_search_index(record_id: str) -> None:
    record = get_record(record_id)
    if not record:
        return
    payload = record.get("payload") or {}
    if status := record.get("status"):
        index_record(
            record_id=record_id,
            library_id=str(record["library_id"]),
            status=str(status),
            created_by=str(record["created_by"]) if record.get("created_by") else None,
            problem=str(record["problem"]),
            outcome=str(record["outcome"]),
            result_summary=str(record["result_summary"]),
            payload=payload if isinstance(payload, dict) else {},
            created_at=str(record.get("created_at") or ""),
        )


def _delete_record_embeddings(record_id: str) -> None:
    with connect() as conn:
        if _table_exists(conn, "record_embeddings"):
            _execute(conn, "DELETE FROM record_embeddings WHERE record_id = ?", (record_id,))


def insert_record_relations(
    *,
    source_id: str,
    based_on_record_ids: list[str],
    relation_type: str | None,
) -> None:
    from datetime import datetime, timezone

    if not based_on_record_ids:
        return
    rel_type = relation_type or "derived_from"
    now = datetime.now(timezone.utc).replace(microsecond=0).isoformat()
    with connect() as conn:
        for target_id in based_on_record_ids:
            _execute(
                conn,
                """
                INSERT INTO record_relations (source_id, target_id, relation_type, created_at)
                VALUES (?, ?, ?, ?)
                ON CONFLICT (source_id, target_id, relation_type) DO NOTHING
                """,
                (source_id, target_id, rel_type, now),
            )


def delete_record_relations_for_source(source_id: str) -> None:
    with connect() as conn:
        _execute(conn, "DELETE FROM record_relations WHERE source_id = ?", (source_id,))


def get_record_relations(
    record_ids: list[str],
    *,
    readable_library_ids: set[str] | None = None,
) -> dict[str, list[dict[str, Any]]]:
    if not record_ids:
        return {}
    placeholders = ",".join("?" for _ in record_ids)
    lib_filter = ""
    lib_params: list[Any] = []
    if readable_library_ids is not None:
        if not readable_library_ids:
            return {rid: [] for rid in record_ids}
        lib_placeholders = ",".join("?" for _ in readable_library_ids)
        lib_filter = f" AND r.library_id IN ({lib_placeholders})"
        lib_params = list(readable_library_ids)
    with connect() as conn:
        outgoing = _fetchall(
            conn,
            f"""
            SELECT rr.source_id, rr.target_id, rr.relation_type, rr.created_at
            FROM record_relations rr
            JOIN records r ON r.id = rr.target_id
            WHERE rr.source_id IN ({placeholders}){lib_filter} AND r.status <> 'buffered'
            ORDER BY rr.created_at
            """,
            [*record_ids, *lib_params],
        )
        incoming = _fetchall(
            conn,
            f"""
            SELECT rr.source_id, rr.target_id, rr.relation_type, rr.created_at
            FROM record_relations rr
            JOIN records r ON r.id = rr.source_id
            WHERE rr.target_id IN ({placeholders}){lib_filter} AND r.status <> 'buffered'
            ORDER BY rr.created_at
            """,
            [*record_ids, *lib_params],
        )
    out: dict[str, list[dict[str, Any]]] = {rid: [] for rid in record_ids}
    for row in outgoing:
        sid = str(row["source_id"])
        out.setdefault(sid, []).append(
            {"direction": "out", "peer_id": row["target_id"], "relation_type": row["relation_type"], "created_at": row["created_at"]}
        )
    for row in incoming:
        tid = str(row["target_id"])
        out.setdefault(tid, []).append(
            {"direction": "in", "peer_id": row["source_id"], "relation_type": row["relation_type"], "created_at": row["created_at"]}
        )
    return out


def get_superseded_record_ids(record_ids: list[str], library_ids: set[str]) -> set[str]:
    if not record_ids or not library_ids:
        return set()
    id_placeholders = ",".join("?" for _ in record_ids)
    lib_placeholders = ",".join("?" for _ in library_ids)
    with connect() as conn:
        rows = _fetchall(
            conn,
            f"""
            SELECT DISTINCT rr.target_id
            FROM record_relations rr
            JOIN records src ON src.id = rr.source_id
            WHERE rr.relation_type = 'supersedes'
              AND rr.target_id IN ({id_placeholders})
              AND src.status = 'active'
              AND src.library_id IN ({lib_placeholders})
            """,
            [*record_ids, *library_ids],
        )
    return {str(row["target_id"]) for row in rows}


def get_or_create_case(library_id: str, title: str) -> str:
    from datetime import datetime, timezone

    with connect() as conn:
        row = _fetchone(
            conn,
            "SELECT id FROM cases WHERE library_id = ? AND title = ?",
            (library_id, title[:500]),
        )
        if row:
            return row["id"]
        cid = new_id("cs")
        now = datetime.now(timezone.utc).replace(microsecond=0).isoformat()
        _execute(
            conn,
            "INSERT INTO cases (id, library_id, title, created_at) VALUES (?, ?, ?, ?)",
            (cid, library_id, title[:500], now),
        )
    return cid


def get_case(
    case_id: str,
    *,
    library_ids: set[str] | None = None,
    active_only: bool = True,
    include_payload: bool = False,
) -> dict[str, Any] | None:
    with connect() as conn:
        row = _fetchone(conn, "SELECT * FROM cases WHERE id = ?", (case_id,))
        if not row:
            return None
        case = _row_dict(row)
        if library_ids is not None and case.get("library_id") not in library_ids:
            return None
        payload_col = ", payload_json" if include_payload else ""
        status_clause = " AND status = 'active'" if active_only else ""
        recs = _fetchall(
            conn,
            f"""
            SELECT id, library_id, case_id, status, problem, outcome, result_summary, created_by, created_at{payload_col}
            FROM records
            WHERE case_id = ? AND library_id = ?{status_clause}
            ORDER BY created_at
            """,
            (case_id, case["library_id"]),
        )
        records: list[dict[str, Any]] = []
        for rec in recs:
            item = _row_dict(rec)
            if include_payload and "payload_json" in item:
                payload = item.pop("payload_json")
                if isinstance(payload, str):
                    item["payload"] = json.loads(payload)
                else:
                    item["payload"] = payload
            records.append(item)
        case["records"] = records
    return case


def count_records() -> int:
    with connect() as conn:
        row = _fetchone(conn, "SELECT COUNT(*) AS c FROM records")
    return int(row["c"])


def sum_library_record_content_bytes(library_id: str, *, exclude_record_id: str | None = None) -> int:
    """Sum UTF-8 byte size of billable record content (active, buffered, draft)."""
    status_placeholders = ",".join("?" for _ in _QUOTA_RECORD_STATUSES)
    params: list[Any] = [library_id, *_QUOTA_RECORD_STATUSES]
    exclude_clause = ""
    if exclude_record_id:
        exclude_clause = " AND id <> ?"
        params.append(exclude_record_id)
    if is_postgres():
        sql = f"""
            SELECT COALESCE(SUM(
                octet_length(problem) + octet_length(outcome) + octet_length(result_summary)
                + octet_length(payload_json::text)
            ), 0) AS total
            FROM records
            WHERE library_id = ? AND status IN ({status_placeholders}){exclude_clause}
        """
    else:
        sql = f"""
            SELECT COALESCE(SUM(
                length(CAST(problem AS BLOB)) + length(CAST(outcome AS BLOB))
                + length(CAST(result_summary AS BLOB)) + length(CAST(payload_json AS BLOB))
            ), 0) AS total
            FROM records
            WHERE library_id = ? AND status IN ({status_placeholders}){exclude_clause}
        """
    with connect() as conn:
        row = _fetchone(conn, sql, tuple(params))
    return int(row["total"]) if row else 0


_QUOTA_RECORD_STATUSES = ("active", "buffered", "draft")


def _table_exists(conn: Any, table_name: str) -> bool:
    if is_postgres():
        row = _fetchone(
            conn,
            """
            SELECT 1
            FROM information_schema.tables
            WHERE table_schema = 'public' AND table_name = ?
            """,
            (table_name,),
        )
    else:
        row = _fetchone(
            conn,
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?",
            (table_name,),
        )
    return row is not None


def _principal_id_column(conn: Any) -> str:
    if is_postgres():
        row = _fetchone(
            conn,
            """
            SELECT column_name
            FROM information_schema.columns
            WHERE table_schema = 'public' AND table_name = 'principals'
              AND column_name IN ('principal_id', 'id')
            ORDER BY CASE column_name WHEN 'principal_id' THEN 0 ELSE 1 END
            LIMIT 1
            """,
        )
        return str(row["column_name"]) if row else "id"
    return "id"


def _column_exists(conn: Any, table_name: str, column_name: str) -> bool:
    if is_postgres():
        row = _fetchone(
            conn,
            """
            SELECT 1
            FROM information_schema.columns
            WHERE table_schema = 'public' AND table_name = ? AND column_name = ?
            """,
            (table_name, column_name),
        )
    else:
        row = _fetchone(conn, f"SELECT 1 FROM pragma_table_info('{table_name}') WHERE name = ?", (column_name,))
    return row is not None


def get_user_principal(principal_id: str) -> dict[str, Any] | None:
    with connect() as conn:
        if not _table_exists(conn, "principals"):
            return None
        id_col = _principal_id_column(conn)
        locked_col = ", display_name_locked" if _column_exists(conn, "principals", "display_name_locked") else ""
        plan_col = ", plan_code" if _column_exists(conn, "principals", "plan_code") else ""
        row = _fetchone(
            conn,
            f"SELECT {id_col} AS principal_id, kind, display_name{locked_col}{plan_col}, created_at FROM principals WHERE {id_col} = ?",
            (principal_id,),
        )
    return _row_dict(row) if row else None


def get_principal_plan_code(principal_id: str) -> str:
    row = get_user_principal(principal_id)
    if not row:
        return "free"
    code = str(row.get("plan_code") or "free").strip().lower()
    return code or "free"


def set_principal_plan_code(principal_id: str, plan_code: str) -> dict[str, Any] | None:
    """Set personal plan_code on a user principal ('free' | 'pro')."""
    code = str(plan_code or "free").strip().lower()
    if code not in {"free", "pro"}:
        raise ValueError(f"unsupported plan_code: {plan_code}")
    with connect() as conn:
        if not _table_exists(conn, "principals"):
            return None
        if not _column_exists(conn, "principals", "plan_code"):
            raise RuntimeError("principals.plan_code column missing; run initialize_database")
        id_col = _principal_id_column(conn)
        existing = _fetchone(
            conn,
            f"SELECT {id_col} AS principal_id, kind FROM principals WHERE {id_col} = ?",
            (principal_id,),
        )
        if not existing:
            return None
        if str(existing["kind"]) != "user":
            raise ValueError("plan_code can only be set on user principals")
        _execute(
            conn,
            f"UPDATE principals SET plan_code = ? WHERE {id_col} = ?",
            (code, principal_id),
        )
    return get_user_principal(principal_id)


def list_user_principals_for_ops(
    *,
    query: str | None = None,
    paid_only: bool = False,
    limit: int = 100,
    offset: int = 0,
) -> tuple[int, list[dict[str, Any]]]:
    """List user principals for Observatory billing ops (includes plan_code)."""
    q = " ".join(str(query or "").strip().split())
    capped = max(1, min(int(limit), 200))
    off = max(0, int(offset))
    with connect() as conn:
        if not _table_exists(conn, "principals"):
            return 0, []
        id_col = _principal_id_column(conn)
        has_plan = _column_exists(conn, "principals", "plan_code")
        plan_select = "plan_code" if has_plan else "'free' AS plan_code"
        where = ["kind = 'user'"]
        params: list[Any] = []
        if paid_only and has_plan:
            where.append("lower(plan_code) = 'pro'")
        if q:
            where.append(f"(lower(display_name) LIKE ? OR {id_col} LIKE ?)")
            like = f"%{q.lower()}%"
            params.extend([like, f"%{q}%"])
        where_sql = " AND ".join(where)
        count_row = _fetchone(
            conn,
            f"SELECT COUNT(*) AS c FROM principals WHERE {where_sql}",
            tuple(params),
        )
        rows = _fetchall(
            conn,
            f"""
            SELECT {id_col} AS principal_id, kind, display_name, {plan_select}, created_at
            FROM principals
            WHERE {where_sql}
            ORDER BY created_at DESC
            LIMIT ? OFFSET ?
            """,
            tuple(params + [capped, off]),
        )
    return int(count_row["c"]) if count_row else 0, [_row_dict(r) for r in rows]


def count_principals_by_plan_code(plan_code: str = "pro") -> int:
    code = str(plan_code or "pro").strip().lower()
    with connect() as conn:
        if not _table_exists(conn, "principals") or not _column_exists(conn, "principals", "plan_code"):
            return 0
        row = _fetchone(
            conn,
            "SELECT COUNT(*) AS c FROM principals WHERE kind = 'user' AND lower(plan_code) = ?",
            (code,),
        )
    return int(row["c"]) if row else 0


def list_organizations_for_ops(*, limit: int = 200) -> list[dict[str, Any]]:
    capped = max(1, min(int(limit), 500))
    with connect() as conn:
        if not _table_exists(conn, "organizations"):
            return []
        has_members = _table_exists(conn, "org_members")
        if has_members:
            rows = _fetchall(
                conn,
                """
                SELECT o.id, o.name, o.kind, o.owner_principal_id, o.billing_account_id,
                       COALESCE(m.member_count, 0) AS member_count
                FROM organizations o
                LEFT JOIN (
                  SELECT org_id, COUNT(*) AS member_count
                  FROM org_members
                  WHERE seat_status = 'active'
                  GROUP BY org_id
                ) m ON m.org_id = o.id
                ORDER BY o.kind, o.name
                LIMIT ?
                """,
                (capped,),
            )
        else:
            rows = _fetchall(
                conn,
                """
                SELECT id, name, kind, owner_principal_id, billing_account_id, 0 AS member_count
                FROM organizations
                ORDER BY kind, name
                LIMIT ?
                """,
                (capped,),
            )
    return [_row_dict(r) for r in rows]


def set_organization_billing_account_id(org_id: str, billing_account_id: str | None) -> dict[str, Any] | None:
    with connect() as conn:
        if not _table_exists(conn, "organizations"):
            return None
        if not get_organization(org_id):
            return None
        _execute(
            conn,
            "UPDATE organizations SET billing_account_id = ? WHERE id = ?",
            (billing_account_id, org_id),
        )
    return get_organization(org_id)


def create_local_account(
    *,
    username: str,
    password_hash: str,
    principal_id: str,
    is_admin: bool = False,
) -> dict[str, Any]:
    from datetime import datetime, timezone

    now = datetime.now(timezone.utc).replace(microsecond=0).isoformat()
    with connect() as conn:
        if not _table_exists(conn, "local_accounts"):
            raise RuntimeError("local_accounts table missing; run initialize_database")
        _execute(
            conn,
            """
            INSERT INTO local_accounts (username, password_hash, principal_id, is_admin, created_at)
            VALUES (?, ?, ?, ?, ?)
            """,
            (username, password_hash, principal_id, 1 if is_admin else 0, now),
        )
    row = get_local_account(username)
    assert row is not None
    return row


def get_local_account(username: str) -> dict[str, Any] | None:
    with connect() as conn:
        if not _table_exists(conn, "local_accounts"):
            return None
        row = _fetchone(
            conn,
            """
            SELECT username, password_hash, principal_id, is_admin, created_at
            FROM local_accounts WHERE username = ?
            """,
            (username,),
        )
    return _row_dict(row) if row else None


def get_local_account_by_principal(principal_id: str) -> dict[str, Any] | None:
    with connect() as conn:
        if not _table_exists(conn, "local_accounts"):
            return None
        row = _fetchone(
            conn,
            """
            SELECT username, password_hash, principal_id, is_admin, created_at
            FROM local_accounts WHERE principal_id = ?
            """,
            (principal_id,),
        )
    return _row_dict(row) if row else None


def count_local_accounts() -> int:
    with connect() as conn:
        if not _table_exists(conn, "local_accounts"):
            return 0
        row = _fetchone(conn, "SELECT COUNT(*) AS c FROM local_accounts")
    return int(row["c"]) if row else 0


def count_local_admins() -> int:
    with connect() as conn:
        if not _table_exists(conn, "local_accounts"):
            return 0
        row = _fetchone(conn, "SELECT COUNT(*) AS c FROM local_accounts WHERE is_admin = 1")
    return int(row["c"]) if row else 0


def list_local_accounts(*, limit: int = 200) -> list[dict[str, Any]]:
    capped = max(1, min(int(limit), 500))
    with connect() as conn:
        if not _table_exists(conn, "local_accounts"):
            return []
        rows = _fetchall(
            conn,
            """
            SELECT username, principal_id, is_admin, created_at
            FROM local_accounts
            ORDER BY created_at ASC
            LIMIT ?
            """,
            (capped,),
        )
    return [_row_dict(r) for r in rows]


def set_local_account_admin(username: str, *, is_admin: bool) -> dict[str, Any] | None:
    with connect() as conn:
        if not _table_exists(conn, "local_accounts"):
            return None
        _execute(
            conn,
            "UPDATE local_accounts SET is_admin = ? WHERE username = ?",
            (1 if is_admin else 0, username),
        )
    return get_local_account(username)


def get_instance_setting(key: str) -> str | None:
    with connect() as conn:
        if not _table_exists(conn, "instance_settings"):
            return None
        row = _fetchone(conn, "SELECT value FROM instance_settings WHERE key = ?", (key,))
    if not row:
        return None
    return str(row["value"])


def set_instance_setting(key: str, value: str) -> None:
    from datetime import datetime, timezone

    now = datetime.now(timezone.utc).replace(microsecond=0).isoformat()
    with connect() as conn:
        if not _table_exists(conn, "instance_settings"):
            raise RuntimeError("instance_settings table missing; run initialize_database")
        if is_postgres():
            _execute(
                conn,
                """
                INSERT INTO instance_settings (key, value, updated_at)
                VALUES (?, ?, ?)
                ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, updated_at = EXCLUDED.updated_at
                """,
                (key, value, now),
            )
        else:
            _execute(
                conn,
                """
                INSERT INTO instance_settings (key, value, updated_at)
                VALUES (?, ?, ?)
                ON CONFLICT (key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at
                """,
                (key, value, now),
            )


def delete_instance_setting(key: str) -> None:
    with connect() as conn:
        if not _table_exists(conn, "instance_settings"):
            return
        _execute(conn, "DELETE FROM instance_settings WHERE key = ?", (key,))


def count_api_keys_for_principal(principal_id: str) -> int:
    with connect() as conn:
        if not _table_exists(conn, "api_keys"):
            return 0
        row = _fetchone(
            conn,
            "SELECT COUNT(*) AS c FROM api_keys WHERE principal_id = ? AND revoked_at IS NULL",
            (principal_id,),
        )
    return int(row["c"]) if row else 0


def user_display_name_is_locked(principal_id: str) -> bool:
    row = get_user_principal(principal_id)
    if not row:
        return False
    return bool(row.get("display_name_locked"))


def find_user_by_display_name(
    display_name: str,
    *,
    exclude_principal_id: str | None = None,
) -> dict[str, Any] | None:
    with connect() as conn:
        if not _table_exists(conn, "principals"):
            return None
        id_col = _principal_id_column(conn)
        sql = (
            f"SELECT {id_col} AS principal_id, kind, display_name, created_at "
            "FROM principals WHERE kind = 'user' AND lower(display_name) = lower(?)"
        )
        params: list[Any] = [display_name]
        if exclude_principal_id:
            sql += f" AND {id_col} <> ?"
            params.append(exclude_principal_id)
        row = _fetchone(conn, sql, tuple(params))
    return _row_dict(row) if row else None


def set_user_display_name(principal_id: str, display_name: str) -> dict[str, Any] | None:
    with connect() as conn:
        if not _table_exists(conn, "principals"):
            return None
        id_col = _principal_id_column(conn)
        if _column_exists(conn, "principals", "display_name_locked"):
            _execute(
                conn,
                f"UPDATE principals SET display_name = ?, display_name_locked = 1 WHERE {id_col} = ?",
                (display_name, principal_id),
            )
        else:
            _execute(
                conn,
                f"UPDATE principals SET display_name = ? WHERE {id_col} = ?",
                (display_name, principal_id),
            )
    return get_user_principal(principal_id)


def set_library_name(library_id: str, name: str) -> None:
    with connect() as conn:
        _execute(conn, "UPDATE libraries SET name = ? WHERE id = ?", (name, library_id))


def upsert_user_principal(
    *,
    sso_user: str,
    display_name: str,
    metadata: dict[str, Any] | None = None,
) -> dict[str, Any]:
    from datetime import datetime, timezone

    principal_id = f"user:{sso_user}"
    now = datetime.now(timezone.utc).replace(microsecond=0).isoformat()
    payload = json.dumps(metadata or {})
    with connect() as conn:
        if not _table_exists(conn, "principals"):
            return {"principal_id": principal_id, "display_name": display_name, "sso_user": sso_user}

        id_col = _principal_id_column(conn)
        has_sso_user = _column_exists(conn, "principals", "sso_user")
        has_metadata = _column_exists(conn, "principals", "metadata_json")
        has_locked = _column_exists(conn, "principals", "display_name_locked")
        if has_locked:
            if is_postgres():
                locked_sql = (
                    "display_name = CASE WHEN principals.display_name_locked = 1 "
                    "THEN principals.display_name ELSE EXCLUDED.display_name END,"
                )
            else:
                locked_sql = (
                    "display_name = CASE WHEN display_name_locked = 1 "
                    "THEN display_name ELSE excluded.display_name END,"
                )
        else:
            locked_sql = (
                "display_name = EXCLUDED.display_name," if is_postgres() else "display_name = excluded.display_name,"
            )

        if is_postgres() and has_sso_user and has_metadata:
            _execute(
                conn,
                f"""
                INSERT INTO principals ({id_col}, kind, display_name, sso_user, created_at, metadata_json)
                VALUES (?, 'user', ?, ?, ?, ?::jsonb)
                ON CONFLICT ({id_col}) DO UPDATE SET
                    {locked_sql}
                    sso_user = EXCLUDED.sso_user,
                    metadata_json = EXCLUDED.metadata_json
                """,
                (principal_id, display_name, sso_user, now, payload),
            )
        elif has_sso_user:
            _execute(
                conn,
                f"""
                INSERT INTO principals ({id_col}, kind, display_name, sso_user, created_at)
                VALUES (?, 'user', ?, ?, ?)
                ON CONFLICT ({id_col}) DO UPDATE SET
                    {locked_sql}
                    sso_user = excluded.sso_user
                """,
                (principal_id, display_name, sso_user, now),
            )
        else:
            _execute(
                conn,
                f"""
                INSERT INTO principals ({id_col}, kind, display_name, created_at)
                VALUES (?, 'user', ?, ?)
                ON CONFLICT ({id_col}) DO UPDATE SET
                    {locked_sql.rstrip(',')}
                """,
                (principal_id, display_name, now),
            )

        row = _fetchone(
            conn,
            f"SELECT {id_col} AS principal_id, display_name FROM principals WHERE {id_col} = ?",
            (principal_id,),
        )

    effective_name = str(row["display_name"]) if row else display_name
    return {"principal_id": principal_id, "display_name": effective_name, "sso_user": sso_user}


def _list_principals(conn: Any) -> tuple[int, list[dict[str, Any]]]:
    if not _table_exists(conn, "principals"):
        return 0, []
    count_row = _fetchone(conn, "SELECT COUNT(*) AS c FROM principals")
    id_col = _principal_id_column(conn)
    rows = _fetchall(
        conn,
        f"""
        SELECT {id_col} AS id, kind, display_name, created_at
        FROM principals
        ORDER BY created_at DESC
        LIMIT 50
        """,
    )
    return int(count_row["c"]), [_row_dict(r) for r in rows]


def get_system_stats() -> dict[str, Any]:
    with connect() as conn:
        organizations = [_row_dict(r) for r in _fetchall(conn, "SELECT id, name FROM organizations ORDER BY name")]
        libraries = [_row_dict(r) for r in _fetchall(conn, "SELECT id, org_id, name, visibility FROM libraries ORDER BY name")]

        cases_row = _fetchone(conn, "SELECT COUNT(*) AS c FROM cases")
        principals_count, principals = _list_principals(conn)

        status_rows = _fetchall(conn, "SELECT status, COUNT(*) AS c FROM records GROUP BY status")
        by_status = {str(r["status"]): int(r["c"]) for r in status_rows}
        total_records = sum(by_status.values())

        outcome_rows = _fetchall(
            conn,
            "SELECT outcome, COUNT(*) AS c FROM records GROUP BY outcome ORDER BY c DESC, outcome",
        )
        by_outcome = [{"outcome": str(r["outcome"]), "count": int(r["c"])} for r in outcome_rows]

        if is_postgres():
            task_rows = _fetchall(
                conn,
                """
                SELECT COALESCE(payload_json->>'task_type', 'unknown') AS task_type, COUNT(*) AS c
                FROM records
                GROUP BY 1
                ORDER BY c DESC, task_type
                """,
            )
        else:
            task_rows = _fetchall(
                conn,
                """
                SELECT COALESCE(json_extract(payload_json, '$.task_type'), 'unknown') AS task_type,
                       COUNT(*) AS c
                FROM records
                GROUP BY 1
                ORDER BY c DESC, task_type
                """,
            )
        by_task_type = [{"task_type": str(r["task_type"]), "count": int(r["c"])} for r in task_rows]

        lib_record_rows = _fetchall(
            conn,
            "SELECT library_id, status, COUNT(*) AS c FROM records GROUP BY library_id, status",
        )
        lib_case_rows = _fetchall(conn, "SELECT library_id, COUNT(*) AS c FROM cases GROUP BY library_id")
        org_names = {o["id"]: o["name"] for o in organizations}

    lib_records: dict[str, dict[str, int]] = {}
    for row in lib_record_rows:
        lid = str(row["library_id"])
        lib_records.setdefault(lid, {})
        lib_records[lid][str(row["status"])] = int(row["c"])

    lib_cases = {str(r["library_id"]): int(r["c"]) for r in lib_case_rows}

    library_stats = []
    for lib in libraries:
        lid = lib["id"]
        rec = lib_records.get(lid, {})
        rec_total = sum(rec.values())
        library_stats.append(
            {
                **lib,
                "org_name": org_names.get(lib["org_id"], lib["org_id"]),
                "cases": lib_cases.get(lid, 0),
                "records": {
                    "total": rec_total,
                    "by_status": rec,
                },
            }
        )

    return {
        "organizations": {"count": len(organizations), "items": organizations},
        "libraries": {"count": len(libraries), "items": library_stats},
        "users": {
            "count": principals_count,
            "items": principals,
            "note": (
                "Authing / OIDC 登录用户登记在 principals 表；Agent 使用 API key 不计入。"
                if __import__("app.core.config", fromlist=["settings"]).settings.authing_configured
                else "OIDC 用户与 API key 持有者登记在 principals 表；dev_auth 管理员不计入。"
            ),
        },
        "knowledge": {
            "cases": int(cases_row["c"]),
            "records": {
                "total": total_records,
                "by_status": by_status,
            },
            "by_outcome": by_outcome,
            "by_task_type": by_task_type,
        },
    }


def all_library_ids() -> set[str]:
    with connect() as conn:
        rows = _fetchall(conn, "SELECT id FROM libraries")
    return {r["id"] for r in rows}


def get_library(library_id: str) -> dict[str, Any] | None:
    with connect() as conn:
        row = _fetchone(conn, "SELECT * FROM libraries WHERE id = ?", (library_id,))
    return _row_dict(row) if row else None


def _legacy_libraries_is_mirror(conn: Any) -> bool:
    """True when legacy_libraries is the old FK mirror table (library_id column), not a renamed v1 libraries table."""
    return _table_exists(conn, "legacy_libraries") and _column_exists(conn, "legacy_libraries", "library_id")


def _sync_legacy_library_if_needed(
    conn: Any,
    library_id: str,
    *,
    name: str,
    org_id: str,
    visibility: str,
) -> None:
    """Keep legacy_libraries in sync on migrated Postgres (api_key_grants FK)."""
    if not _legacy_libraries_is_mirror(conn):
        return
    from datetime import datetime, timezone

    now = datetime.now(timezone.utc).replace(microsecond=0).isoformat()
    is_public = visibility == "public"
    if is_postgres():
        _execute(
            conn,
            """
            INSERT INTO legacy_libraries (library_id, organization_id, name, description, is_public, created_at)
            VALUES (?, ?, ?, '', ?, ?)
            ON CONFLICT (library_id) DO UPDATE SET
                name = EXCLUDED.name,
                organization_id = EXCLUDED.organization_id,
                is_public = EXCLUDED.is_public
            """,
            (library_id, org_id, name, is_public, now),
        )
    else:
        _execute(
            conn,
            """
            INSERT OR REPLACE INTO legacy_libraries (library_id, organization_id, name, description, is_public, created_at)
            VALUES (?, ?, ?, '', ?, ?)
            """,
            (library_id, org_id, name, is_public, now),
        )


def _format_library_row(row: dict[str, Any]) -> dict[str, Any]:
    lib_id = str(row["id"])
    kind = str(row.get("kind") or "custom")
    return {
        "library_id": lib_id,
        "org_id": row.get("org_id"),
        "name": row["name"],
        "visibility": row["visibility"],
        "kind": kind,
        "owner_principal_id": row.get("owner_principal_id"),
        "write_buffer_hours": int(row.get("write_buffer_hours") if row.get("write_buffer_hours") is not None else 24),
        "is_personal": kind == "personal",
        "is_public_default": lib_id == settings.default_library_id,
    }


def _sync_legacy_library(
    library_id: str,
    *,
    org_id: str,
    name: str,
    visibility: str,
) -> None:
    """Mirror v1 libraries into legacy_libraries when Postgres FKs still reference it."""
    if not is_postgres():
        return
    from datetime import datetime, timezone

    now = datetime.now(timezone.utc).replace(microsecond=0).isoformat()
    is_public = visibility == "public"
    with connect() as conn:
        if not _legacy_libraries_is_mirror(conn):
            return
        if is_postgres():
            _execute(
                conn,
                """
                INSERT INTO legacy_libraries (library_id, organization_id, name, description, is_public, created_at)
                VALUES (?, ?, ?, '', ?, ?)
                ON CONFLICT (library_id) DO UPDATE SET
                    organization_id = EXCLUDED.organization_id,
                    name = EXCLUDED.name,
                    is_public = EXCLUDED.is_public
                """,
                (library_id, org_id, name, is_public, now),
            )
        else:
            _execute(
                conn,
                """
                INSERT OR REPLACE INTO legacy_libraries (library_id, organization_id, name, description, is_public, created_at)
                VALUES (?, ?, ?, '', ?, ?)
                """,
                (library_id, org_id, name, is_public, now),
            )


def count_personal_libraries(owner_principal_id: str) -> int:
    with connect() as conn:
        row = _fetchone(
            conn,
            """
            SELECT COUNT(*) AS c FROM libraries
            WHERE kind = 'personal' AND owner_principal_id = ?
            """,
            (owner_principal_id,),
        )
    return int(row["c"]) if row else 0


def count_org_libraries(org_id: str) -> int:
    """Libraries billed to an org (excludes platform Community Library)."""
    with connect() as conn:
        row = _fetchone(
            conn,
            """
            SELECT COUNT(*) AS c FROM libraries
            WHERE org_id = ? AND id <> ?
            """,
            (org_id, settings.default_library_id),
        )
    return int(row["c"]) if row else 0


def search_users_by_display_name(query: str, *, limit: int = 10) -> list[dict[str, Any]]:
    """Prefix and substring match on user display names; optional principal_id prefix."""
    q = " ".join(str(query or "").strip().split())
    if len(q) < 2:
        return []
    capped = max(1, min(int(limit), 50))
    with connect() as conn:
        if not _table_exists(conn, "principals"):
            return []
        id_col = _principal_id_column(conn)
        like = f"%{q.lower()}%"
        prefix = f"{q.lower()}%"
        principal_prefix = q if q.startswith("user:") else None
        if principal_prefix:
            rows = _fetchall(
                conn,
                f"""
                SELECT {id_col} AS principal_id, kind, display_name, created_at
                FROM principals
                WHERE kind = 'user'
                  AND (
                    lower(display_name) LIKE ?
                    OR lower(display_name) LIKE ?
                    OR {id_col} LIKE ?
                  )
                ORDER BY
                  CASE WHEN lower(display_name) = lower(?) THEN 0
                       WHEN lower(display_name) LIKE ? THEN 1
                       WHEN {id_col} = ? THEN 2
                       ELSE 3 END,
                  display_name
                LIMIT ?
                """,
                (
                    prefix,
                    like,
                    f"{principal_prefix}%",
                    q,
                    prefix,
                    principal_prefix,
                    capped,
                ),
            )
        else:
            rows = _fetchall(
                conn,
                f"""
                SELECT {id_col} AS principal_id, kind, display_name, created_at
                FROM principals
                WHERE kind = 'user'
                  AND (
                    lower(display_name) LIKE ?
                    OR lower(display_name) LIKE ?
                  )
                ORDER BY
                  CASE WHEN lower(display_name) = lower(?) THEN 0
                       WHEN lower(display_name) LIKE ? THEN 1
                       ELSE 2 END,
                  display_name
                LIMIT ?
                """,
                (prefix, like, q, prefix, capped),
            )
    return [_row_dict(row) for row in rows]


def create_organization(
    org_id: str,
    *,
    name: str,
    kind: str = "custom",
    owner_principal_id: str | None = None,
    billing_account_id: str | None = None,
) -> dict[str, Any]:
    with connect() as conn:
        _execute(
            conn,
            """
            INSERT INTO organizations (id, name, kind, owner_principal_id, billing_account_id)
            VALUES (?, ?, ?, ?, ?)
            """,
            (org_id, name, kind, owner_principal_id, billing_account_id),
        )
    org = get_organization(org_id)
    assert org is not None
    return org


def get_organization(org_id: str) -> dict[str, Any] | None:
    with connect() as conn:
        if not _table_exists(conn, "organizations"):
            return None
        row = _fetchone(
            conn,
            """
            SELECT id, name, kind, owner_principal_id, billing_account_id
            FROM organizations
            WHERE id = ?
            """,
            (org_id,),
        )
    return _row_dict(row) if row else None


def list_orgs_for_principal(principal_id: str) -> list[dict[str, Any]]:
    with connect() as conn:
        if not _table_exists(conn, "org_members"):
            return []
        rows = _fetchall(
            conn,
            """
            SELECT o.id, o.name, o.kind, o.owner_principal_id, o.billing_account_id,
                   m.role, m.seat_status, m.joined_at
            FROM org_members m
            JOIN organizations o ON o.id = m.org_id
            WHERE m.principal_id = ? AND m.seat_status = 'active'
            ORDER BY o.name
            """,
            (principal_id,),
        )
    return [_row_dict(row) for row in rows]


def get_org_member(org_id: str, principal_id: str) -> dict[str, Any] | None:
    with connect() as conn:
        if not _table_exists(conn, "org_members"):
            return None
        has_alias = _column_exists(conn, "org_members", "alias")
        cols = "org_id, principal_id, role, seat_status, joined_at"
        if has_alias:
            cols += ", alias"
        row = _fetchone(
            conn,
            f"""
            SELECT {cols}
            FROM org_members
            WHERE org_id = ? AND principal_id = ?
            """,
            (org_id, principal_id),
        )
    return _row_dict(row) if row else None


def list_org_members(org_id: str, *, include_removed: bool = False) -> list[dict[str, Any]]:
    with connect() as conn:
        if not _table_exists(conn, "org_members"):
            return []
        id_col = _principal_id_column(conn) if _table_exists(conn, "principals") else "principal_id"
        has_alias = _column_exists(conn, "org_members", "alias")
        alias_col = ", m.alias" if has_alias else ", NULL AS alias"
        sql = (
            f"""
            SELECT m.org_id, m.principal_id, m.role, m.seat_status, m.joined_at{alias_col},
                   p.display_name
            FROM org_members m
            LEFT JOIN principals p ON p.{id_col} = m.principal_id
            WHERE m.org_id = ?
            """
        )
        params: list[Any] = [org_id]
        if not include_removed:
            sql += " AND m.seat_status = 'active'"
        sql += " ORDER BY m.role DESC, COALESCE(m.alias, p.display_name), m.principal_id" if has_alias else (
            " ORDER BY m.role DESC, p.display_name, m.principal_id"
        )
        rows = _fetchall(conn, sql, tuple(params))
    return [_row_dict(row) for row in rows]


def count_active_org_admins(org_id: str) -> int:
    with connect() as conn:
        if not _table_exists(conn, "org_members"):
            return 0
        row = _fetchone(
            conn,
            """
            SELECT COUNT(*) AS c FROM org_members
            WHERE org_id = ? AND role = 'admin' AND seat_status = 'active'
            """,
            (org_id,),
        )
    return int(row["c"]) if row else 0


def find_active_org_member_by_alias(
    org_id: str,
    alias: str,
    *,
    exclude_principal_id: str | None = None,
) -> dict[str, Any] | None:
    needle = " ".join(str(alias or "").strip().split())
    if not needle:
        return None
    with connect() as conn:
        if not _table_exists(conn, "org_members") or not _column_exists(conn, "org_members", "alias"):
            return None
        rows = _fetchall(
            conn,
            """
            SELECT org_id, principal_id, role, seat_status, joined_at, alias
            FROM org_members
            WHERE org_id = ? AND seat_status = 'active' AND alias IS NOT NULL
            """,
            (org_id,),
        )
    needle_l = needle.lower()
    for row in rows:
        if str(row["alias"] or "").strip().lower() != needle_l:
            continue
        if exclude_principal_id and str(row["principal_id"]) == exclude_principal_id:
            continue
        return _row_dict(row)
    return None


def add_org_member(
    *,
    org_id: str,
    principal_id: str,
    role: str = "member",
    joined_at: str | None = None,
    alias: str | None = None,
) -> dict[str, Any]:
    from datetime import datetime, timezone

    now = joined_at or datetime.now(timezone.utc).replace(microsecond=0).isoformat()
    with connect() as conn:
        has_alias = _column_exists(conn, "org_members", "alias")
        if has_alias:
            if is_postgres():
                upsert = """
                    INSERT INTO org_members (org_id, principal_id, role, seat_status, joined_at, alias)
                    VALUES (?, ?, ?, 'active', ?, ?)
                    ON CONFLICT (org_id, principal_id) DO UPDATE SET
                      role = EXCLUDED.role,
                      seat_status = 'active',
                      alias = COALESCE(EXCLUDED.alias, org_members.alias)
                    """
            else:
                upsert = """
                    INSERT INTO org_members (org_id, principal_id, role, seat_status, joined_at, alias)
                    VALUES (?, ?, ?, 'active', ?, ?)
                    ON CONFLICT(org_id, principal_id) DO UPDATE SET
                      role = excluded.role,
                      seat_status = 'active',
                      alias = COALESCE(excluded.alias, org_members.alias)
                    """
            _execute(conn, upsert, (org_id, principal_id, role, now, alias))
        else:
            if is_postgres():
                upsert = """
                    INSERT INTO org_members (org_id, principal_id, role, seat_status, joined_at)
                    VALUES (?, ?, ?, 'active', ?)
                    ON CONFLICT (org_id, principal_id) DO UPDATE SET
                      role = EXCLUDED.role,
                      seat_status = 'active'
                    """
            else:
                upsert = """
                    INSERT INTO org_members (org_id, principal_id, role, seat_status, joined_at)
                    VALUES (?, ?, ?, 'active', ?)
                    ON CONFLICT(org_id, principal_id) DO UPDATE SET
                      role = excluded.role,
                      seat_status = 'active'
                    """
            _execute(conn, upsert, (org_id, principal_id, role, now))
    row = get_org_member(org_id, principal_id)
    assert row is not None
    return row


def set_org_member_alias(*, org_id: str, principal_id: str, alias: str | None) -> dict[str, Any]:
    with connect() as conn:
        if not _column_exists(conn, "org_members", "alias"):
            raise RuntimeError("org_members.alias column missing; run initialize_database")
        _execute(
            conn,
            """
            UPDATE org_members SET alias = ?
            WHERE org_id = ? AND principal_id = ? AND seat_status = 'active'
            """,
            (alias, org_id, principal_id),
        )
    row = get_org_member(org_id, principal_id)
    assert row is not None
    return row


def create_org_invite(
    *,
    invite_id: str,
    org_id: str,
    token_hash: str,
    role: str,
    created_by: str,
    max_uses: int = 1,
    expires_at: str | None = None,
    created_at: str | None = None,
    member_alias: str | None = None,
) -> dict[str, Any]:
    from datetime import datetime, timezone

    now = created_at or datetime.now(timezone.utc).replace(microsecond=0).isoformat()
    with connect() as conn:
        if not _table_exists(conn, "org_invites"):
            raise RuntimeError("org_invites table missing; run initialize_database")
        has_alias = _column_exists(conn, "org_invites", "member_alias")
        if has_alias:
            _execute(
                conn,
                """
                INSERT INTO org_invites (
                  id, org_id, token_hash, role, member_alias, max_uses, uses_count,
                  created_by, created_at, expires_at, revoked_at,
                  last_redeemed_at, last_redeemed_by
                ) VALUES (?, ?, ?, ?, ?, ?, 0, ?, ?, ?, NULL, NULL, NULL)
                """,
                (invite_id, org_id, token_hash, role, member_alias, int(max_uses), created_by, now, expires_at),
            )
        else:
            _execute(
                conn,
                """
                INSERT INTO org_invites (
                  id, org_id, token_hash, role, max_uses, uses_count,
                  created_by, created_at, expires_at, revoked_at,
                  last_redeemed_at, last_redeemed_by
                ) VALUES (?, ?, ?, ?, ?, 0, ?, ?, ?, NULL, NULL, NULL)
                """,
                (invite_id, org_id, token_hash, role, int(max_uses), created_by, now, expires_at),
            )
    row = get_org_invite(invite_id)
    assert row is not None
    return row


def get_org_invite(invite_id: str) -> dict[str, Any] | None:
    with connect() as conn:
        if not _table_exists(conn, "org_invites"):
            return None
        row = _fetchone(conn, "SELECT * FROM org_invites WHERE id = ?", (invite_id,))
    return _row_dict(row) if row else None


def get_org_invite_by_token_hash(token_hash: str) -> dict[str, Any] | None:
    with connect() as conn:
        if not _table_exists(conn, "org_invites"):
            return None
        row = _fetchone(conn, "SELECT * FROM org_invites WHERE token_hash = ?", (token_hash,))
    return _row_dict(row) if row else None


def list_org_invites(org_id: str, *, include_revoked: bool = False) -> list[dict[str, Any]]:
    with connect() as conn:
        if not _table_exists(conn, "org_invites"):
            return []
        sql = "SELECT * FROM org_invites WHERE org_id = ?"
        params: list[Any] = [org_id]
        if not include_revoked:
            sql += " AND revoked_at IS NULL"
        sql += " ORDER BY created_at DESC"
        rows = _fetchall(conn, sql, tuple(params))
    return [_row_dict(r) for r in rows]


def revoke_org_invite(invite_id: str, *, revoked_at: str | None = None) -> dict[str, Any] | None:
    from datetime import datetime, timezone

    now = revoked_at or datetime.now(timezone.utc).replace(microsecond=0).isoformat()
    with connect() as conn:
        if not _table_exists(conn, "org_invites"):
            return None
        _execute(
            conn,
            "UPDATE org_invites SET revoked_at = ? WHERE id = ? AND revoked_at IS NULL",
            (now, invite_id),
        )
    return get_org_invite(invite_id)


def try_consume_org_invite(
    *,
    invite_id: str,
    principal_id: str,
    now: str,
) -> str:
    """Atomically record redemption + increment uses.

    Returns: 'ok' | 'already' | 'exhausted' | 'missing'
    """
    with connect() as conn:
        if not _table_exists(conn, "org_invites"):
            return "missing"
        invite = _fetchone(conn, "SELECT * FROM org_invites WHERE id = ?", (invite_id,))
        if not invite:
            return "missing"
        prior = _fetchone(
            conn,
            "SELECT 1 AS x FROM org_invite_redemptions WHERE invite_id = ? AND principal_id = ?",
            (invite_id, principal_id),
        )
        if prior:
            return "already"
        if invite["revoked_at"] is not None:
            return "exhausted"
        if int(invite["uses_count"] or 0) >= int(invite["max_uses"] or 1):
            return "exhausted"
        expires = invite["expires_at"]
        if expires and str(expires) <= now:
            return "exhausted"
        cur = _execute(
            conn,
            """
            UPDATE org_invites
            SET uses_count = uses_count + 1,
                last_redeemed_at = ?,
                last_redeemed_by = ?
            WHERE id = ?
              AND revoked_at IS NULL
              AND uses_count < max_uses
              AND (expires_at IS NULL OR expires_at > ?)
            """,
            (now, principal_id, invite_id, now),
        )
        if int(getattr(cur, "rowcount", 0) or 0) == 0:
            return "exhausted"
        _execute(
            conn,
            "INSERT INTO org_invite_redemptions (invite_id, principal_id, redeemed_at) VALUES (?, ?, ?)",
            (invite_id, principal_id, now),
        )
    return "ok"


def set_org_member_role(*, org_id: str, principal_id: str, role: str) -> dict[str, Any]:
    with connect() as conn:
        _execute(
            conn,
            """
            UPDATE org_members SET role = ?
            WHERE org_id = ? AND principal_id = ? AND seat_status = 'active'
            """,
            (role, org_id, principal_id),
        )
    row = get_org_member(org_id, principal_id)
    assert row is not None
    return row


def mark_org_member_removed(*, org_id: str, principal_id: str) -> dict[str, Any] | None:
    with connect() as conn:
        _execute(
            conn,
            """
            UPDATE org_members SET seat_status = 'removed'
            WHERE org_id = ? AND principal_id = ?
            """,
            (org_id, principal_id),
        )
    return get_org_member(org_id, principal_id)


def count_team_orgs_owned(owner_principal_id: str) -> int:
    with connect() as conn:
        if not _table_exists(conn, "organizations"):
            return 0
        row = _fetchone(
            conn,
            """
            SELECT COUNT(*) AS c FROM organizations
            WHERE kind = 'team' AND owner_principal_id = ?
            """,
            (owner_principal_id,),
        )
    return int(row["c"]) if row else 0


def list_org_libraries(org_id: str) -> list[dict[str, Any]]:
    with connect() as conn:
        rows = _fetchall(
            conn,
            """
            SELECT id, org_id, name, visibility, kind, owner_principal_id
            FROM libraries
            WHERE org_id = ? AND id <> ?
            ORDER BY name, id
            """,
            (org_id, settings.default_library_id),
        )
    return [_format_library_row(_row_dict(r)) for r in rows]


def count_active_org_members(org_id: str) -> int:
    with connect() as conn:
        if not _table_exists(conn, "org_members"):
            return 0
        row = _fetchone(
            conn,
            """
            SELECT COUNT(*) AS c FROM org_members
            WHERE org_id = ? AND seat_status = 'active'
            """,
            (org_id,),
        )
    return int(row["c"]) if row else 0


def set_library_org_id(library_id: str, org_id: str) -> None:
    with connect() as conn:
        _execute(conn, "UPDATE libraries SET org_id = ? WHERE id = ?", (org_id, library_id))


def list_library_grants(library_id: str) -> list[dict[str, Any]]:
    with connect() as conn:
        if not _table_exists(conn, "library_grants"):
            return []
        id_col = _principal_id_column(conn) if _table_exists(conn, "principals") else "principal_id"
        rows = _fetchall(
            conn,
            f"""
            SELECT g.library_id, g.principal_id, g.role, g.created_at, g.created_by,
                   p.display_name
            FROM library_grants g
            LEFT JOIN principals p ON p.{id_col} = g.principal_id
            WHERE g.library_id = ?
            ORDER BY g.role DESC, p.display_name, g.principal_id
            """,
            (library_id,),
        )
    return [_row_dict(r) for r in rows]


def list_library_grants_for_principal(principal_id: str) -> list[dict[str, Any]]:
    with connect() as conn:
        if not _table_exists(conn, "library_grants"):
            return []
        rows = _fetchall(
            conn,
            """
            SELECT library_id, principal_id, role, created_at, created_by
            FROM library_grants
            WHERE principal_id = ?
            """,
            (principal_id,),
        )
    return [_row_dict(r) for r in rows]


def get_library_grant(library_id: str, principal_id: str) -> dict[str, Any] | None:
    with connect() as conn:
        if not _table_exists(conn, "library_grants"):
            return None
        row = _fetchone(
            conn,
            """
            SELECT library_id, principal_id, role, created_at, created_by
            FROM library_grants
            WHERE library_id = ? AND principal_id = ?
            """,
            (library_id, principal_id),
        )
    return _row_dict(row) if row else None


def upsert_library_grant(
    *,
    library_id: str,
    principal_id: str,
    role: str,
    created_by: str | None = None,
) -> dict[str, Any]:
    from datetime import datetime, timezone

    now = datetime.now(timezone.utc).replace(microsecond=0).isoformat()
    if is_postgres():
        sql = """
            INSERT INTO library_grants (library_id, principal_id, role, created_at, created_by)
            VALUES (?, ?, ?, ?, ?)
            ON CONFLICT (library_id, principal_id) DO UPDATE SET role = EXCLUDED.role
            """
    else:
        sql = """
            INSERT INTO library_grants (library_id, principal_id, role, created_at, created_by)
            VALUES (?, ?, ?, ?, ?)
            ON CONFLICT(library_id, principal_id) DO UPDATE SET role = excluded.role
            """
    with connect() as conn:
        _execute(conn, sql, (library_id, principal_id, role, now, created_by))
    row = get_library_grant(library_id, principal_id)
    assert row is not None
    return row


def delete_library_grant(*, library_id: str, principal_id: str) -> None:
    with connect() as conn:
        if not _table_exists(conn, "library_grants"):
            return
        _execute(
            conn,
            "DELETE FROM library_grants WHERE library_id = ? AND principal_id = ?",
            (library_id, principal_id),
        )


def count_records_for_library(
    library_id: str,
    *,
    status: str | None = None,
) -> int:
    with connect() as conn:
        if status:
            row = _fetchone(
                conn,
                "SELECT COUNT(*) AS c FROM records WHERE library_id = ? AND status = ?",
                (library_id, status),
            )
        else:
            row = _fetchone(
                conn,
                "SELECT COUNT(*) AS c FROM records WHERE library_id = ?",
                (library_id,),
            )
    return int(row["c"]) if row else 0


def list_records_for_library(
    library_id: str,
    *,
    status: str | None = None,
    limit: int = 50,
    offset: int = 0,
) -> tuple[list[dict[str, Any]], int]:
    capped = max(1, min(int(limit), 100))
    offset = max(0, int(offset))
    params: list[Any] = [library_id]
    where = "WHERE library_id = ?"
    if status and status != "all":
        where += " AND status = ?"
        params.append(status)
    with connect() as conn:
        count_row = _fetchone(conn, f"SELECT COUNT(*) AS c FROM records {where}", tuple(params))
        rows = _fetchall(
            conn,
            f"""
            SELECT id, library_id, case_id, status, problem, outcome, result_summary,
                   created_by, created_at, publish_at
            FROM records
            {where}
            ORDER BY created_at DESC, id DESC
            LIMIT ? OFFSET ?
            """,
            tuple(params + [capped, offset]),
        )
    total = int(count_row["c"]) if count_row else 0
    return [_row_dict(r) for r in rows], total


def sum_org_storage_bytes(org_id: str) -> int:
    total = 0
    for lib in list_org_libraries(org_id):
        total += sum_library_record_content_bytes(str(lib["library_id"]))
    return total


def create_library(
    library_id: str,
    *,
    name: str,
    visibility: str = "private",
    org_id: str | None = None,
    kind: str = "custom",
    owner_principal_id: str | None = None,
) -> dict[str, Any]:
    from app.services.library_quota_service import assert_library_creation_allowed

    org = org_id or settings.default_org_id
    # Internal seed helpers may create an additional private fixture library
    # for a personal owner; only the canonical personal library uses the
    # one-per-owner ``personal`` kind/index.
    if kind == "personal" and owner_principal_id and find_personal_library(owner_principal_id):
        kind = "custom"
    # Bootstrap/test seeding without an explicit organization is an internal
    # primitive, not a user-initiated library admission path.
    if org_id is not None:
        assert_library_creation_allowed(
            library_id=library_id,
            kind=kind,
            org_id=org,
            owner_principal_id=owner_principal_id,
        )
    with connect() as conn:
        _execute(
            conn,
            """
            INSERT INTO libraries (
              id, org_id, name, visibility, kind, owner_principal_id,
              deletion_protection, retention_days
            )
            VALUES (?, ?, ?, ?, ?, ?, 0, 30)
            """,
            (library_id, org, name, visibility, kind, owner_principal_id),
        )
    _sync_legacy_library(library_id, org_id=org, name=name, visibility=visibility)
    lib = get_library(library_id)
    assert lib is not None
    return lib


def ensure_library(
    library_id: str,
    *,
    name: str,
    visibility: str = "private",
    org_id: str | None = None,
    kind: str = "custom",
    owner_principal_id: str | None = None,
) -> dict[str, Any]:
    """Create or update library metadata (idempotent bootstrap helper)."""
    existing = get_library(library_id)
    if existing is None:
        # Bootstrap/test seeding must be idempotent and must not consume a
        # user-facing library-creation admission slot.
        org = org_id or settings.default_org_id
        insert_kind = kind
        if kind == "personal" and owner_principal_id and find_personal_library(owner_principal_id):
            insert_kind = "custom"
        with connect() as conn:
            _execute(
                conn,
                """
                INSERT INTO libraries (
                  id, org_id, name, visibility, kind, owner_principal_id,
                  deletion_protection, retention_days
                ) VALUES (?, ?, ?, ?, ?, ?, 0, 30)
                """,
                (library_id, org, name, visibility, insert_kind, owner_principal_id),
            )
        _sync_legacy_library(library_id, org_id=org, name=name, visibility=visibility)
        lib = get_library(library_id)
        assert lib is not None
        return lib
    org = org_id or existing.get("org_id") or settings.default_org_id
    with connect() as conn:
        _execute(
            conn,
            """
            UPDATE libraries
            SET org_id = ?, name = ?, visibility = ?, kind = ?, owner_principal_id = ?
            WHERE id = ?
            """,
            (org, name, visibility, kind, owner_principal_id, library_id),
        )
    _sync_legacy_library(library_id, org_id=org, name=name, visibility=visibility)
    lib = get_library(library_id)
    assert lib is not None
    return lib


def set_deletion_protection(library_id: str, *, enabled: bool, retention_days: int = 30) -> None:
    with connect() as conn:
        _execute(
            conn,
            "UPDATE libraries SET deletion_protection = ?, retention_days = ? WHERE id = ?",
            (1 if enabled else 0, retention_days, library_id),
        )


def list_libraries(library_ids: set[str] | None = None) -> list[dict[str, Any]]:
    cols = "id, name, visibility, kind, owner_principal_id"
    with connect() as conn:
        if library_ids is None:
            rows = _fetchall(conn, f"SELECT {cols} FROM libraries ORDER BY id")
        elif not library_ids:
            return []
        else:
            placeholders = ",".join("?" for _ in library_ids)
            rows = _fetchall(
                conn,
                f"SELECT {cols} FROM libraries WHERE id IN ({placeholders}) ORDER BY id",
                list(library_ids),
            )
    return [_format_library_row(_row_dict(r)) for r in rows]


def get_api_key_by_id(key_id: str) -> dict[str, Any] | None:
    with connect() as conn:
        if not _table_exists(conn, "api_keys"):
            return None
        row = _fetchone(
            conn,
            """
            SELECT key_id, principal_id, label, created_at, revoked_at, expires_at
            FROM api_keys WHERE key_id = ?
            """,
            (key_id,),
        )
    return _row_dict(row) if row else None


def upsert_api_key_grant(key_id: str, library_id: str, role: str) -> None:
    with connect() as conn:
        if not _table_exists(conn, "api_key_grants"):
            return
        existing = _fetchone(
            conn,
            "SELECT 1 FROM api_key_grants WHERE key_id = ? AND library_id = ?",
            (key_id, library_id),
        )
        if existing:
            _execute(
                conn,
                "UPDATE api_key_grants SET role = ? WHERE key_id = ? AND library_id = ?",
                (role, key_id, library_id),
            )
        else:
            _execute(
                conn,
                "INSERT INTO api_key_grants (key_id, library_id, role) VALUES (?, ?, ?)",
                (key_id, library_id, role),
            )


def get_api_key_by_hash(key_hash: str) -> dict[str, Any] | None:
    with connect() as conn:
        if not _table_exists(conn, "api_keys"):
            return None
        row = _fetchone(
            conn,
            """
            SELECT key_id, principal_id, label, created_at, revoked_at, expires_at,
                   billing_account_id
            FROM api_keys WHERE key_hash = ?
            """,
            (key_hash,),
        )
    return _row_dict(row) if row else None


def get_api_key_grants(key_id: str) -> list[dict[str, Any]]:
    with connect() as conn:
        if not _table_exists(conn, "api_key_grants"):
            return []
        rows = _fetchall(
            conn,
            "SELECT library_id, role FROM api_key_grants WHERE key_id = ?",
            (key_id,),
        )
    return [{"library_id": r["library_id"], "role": r["role"]} for r in rows]


def touch_api_key_last_used(key_id: str, when: str | None = None) -> None:
    from datetime import datetime, timezone

    ts = when or datetime.now(timezone.utc).replace(microsecond=0).isoformat()
    try:
        with connect() as conn:
            if not _table_exists(conn, "api_keys"):
                return
            _execute(conn, "UPDATE api_keys SET last_used_at = ? WHERE key_id = ?", (ts, key_id))
    except Exception:
        # last_used_at is best-effort telemetry; never fail a request over it.
        pass


def find_personal_library(owner_principal_id: str) -> dict[str, Any] | None:
    with connect() as conn:
        row = _fetchone(
            conn,
            """
            SELECT id, name, visibility, kind, owner_principal_id
            FROM libraries
            WHERE kind = 'personal' AND owner_principal_id = ?
            ORDER BY id
            LIMIT 1
            """,
            (owner_principal_id,),
        )
    return _format_library_row(_row_dict(row)) if row else None


def count_active_api_keys(principal_id: str) -> int:
    with connect() as conn:
        if not _table_exists(conn, "api_keys"):
            return 0
        row = _fetchone(
            conn,
            "SELECT COUNT(*) AS c FROM api_keys WHERE principal_id = ? AND revoked_at IS NULL",
            (principal_id,),
        )
    return int(row["c"]) if row else 0


def list_api_keys_for_principal(principal_id: str) -> list[dict[str, Any]]:
    with connect() as conn:
        if not _table_exists(conn, "api_keys"):
            return []
        rows = _fetchall(
            conn,
            """
            SELECT key_id, key_prefix, principal_id, label, created_at, created_by, last_used_at, expires_at, revoked_at, key_ciphertext
            FROM api_keys
            WHERE principal_id = ? AND revoked_at IS NULL
            ORDER BY created_at DESC
            """,
            (principal_id,),
        )
    out: list[dict[str, Any]] = []
    lib_names = {lib["library_id"]: lib["name"] for lib in list_libraries()}
    for row in rows:
        item = _row_dict(row)
        grants = get_api_key_grants(str(item["key_id"]))
        item["grants"] = [
            {
                "library_id": g["library_id"],
                "library_name": lib_names.get(g["library_id"], g["library_id"]),
                "role": g["role"],
            }
            for g in grants
        ]
        out.append(item)
    return out


def revoke_api_key(key_id: str, *, principal_id: str) -> bool:
    """Soft-revoke legacy/admin keys. Self-service UI uses delete_api_key instead."""
    from datetime import datetime, timezone

    now = datetime.now(timezone.utc).replace(microsecond=0).isoformat()
    with connect() as conn:
        if not _table_exists(conn, "api_keys"):
            return False
        cur = _execute(
            conn,
            """
            UPDATE api_keys
            SET revoked_at = ?
            WHERE key_id = ? AND principal_id = ? AND revoked_at IS NULL
            """,
            (now, key_id, principal_id),
        )
    return bool(getattr(cur, "rowcount", 0))


def get_api_key_for_principal(key_id: str, *, principal_id: str) -> dict[str, Any] | None:
    with connect() as conn:
        if not _table_exists(conn, "api_keys"):
            return None
        row = _fetchone(
            conn,
            """
            SELECT key_id, key_prefix, principal_id, label, created_at, created_by, last_used_at, expires_at, revoked_at, key_ciphertext
            FROM api_keys
            WHERE key_id = ? AND principal_id = ? AND revoked_at IS NULL
            """,
            (key_id, principal_id),
        )
    if not row:
        return None
    item = _row_dict(row)
    grants = get_api_key_grants(str(item["key_id"]))
    lib_names = {lib["library_id"]: lib["name"] for lib in list_libraries()}
    item["grants"] = [
        {
            "library_id": g["library_id"],
            "library_name": lib_names.get(g["library_id"], g["library_id"]),
            "role": g["role"],
        }
        for g in grants
    ]
    return item


def update_api_key_label(key_id: str, *, principal_id: str, label: str) -> dict[str, Any] | None:
    with connect() as conn:
        if not _table_exists(conn, "api_keys"):
            return None
        existing = _fetchone(
            conn,
            "SELECT key_id FROM api_keys WHERE key_id = ? AND principal_id = ? AND revoked_at IS NULL",
            (key_id, principal_id),
        )
        if not existing:
            return None
        _execute(
            conn,
            "UPDATE api_keys SET label = ? WHERE key_id = ? AND principal_id = ?",
            (label, key_id, principal_id),
        )
    return get_api_key_for_principal(key_id, principal_id=principal_id)


def replace_api_key_grants(
    key_id: str,
    *,
    principal_id: str,
    grants: list[dict[str, str]],
) -> dict[str, Any] | None:
    if get_api_key_for_principal(key_id, principal_id=principal_id) is None:
        return None
    with connect() as conn:
        if not _table_exists(conn, "api_key_grants"):
            return None
        _execute(conn, "DELETE FROM api_key_grants WHERE key_id = ?", (key_id,))
        for grant in grants:
            _execute(
                conn,
                "INSERT INTO api_key_grants (key_id, library_id, role) VALUES (?, ?, ?)",
                (key_id, grant["library_id"], grant["role"]),
            )
    return get_api_key_for_principal(key_id, principal_id=principal_id)


def delete_api_key(key_id: str, *, principal_id: str) -> bool:
    with connect() as conn:
        if not _table_exists(conn, "api_keys"):
            return False
        row = _fetchone(
            conn,
            "SELECT key_id FROM api_keys WHERE key_id = ? AND principal_id = ? AND revoked_at IS NULL",
            (key_id, principal_id),
        )
        if not row:
            return False
        _execute(conn, "DELETE FROM api_key_grants WHERE key_id = ?", (key_id,))
        cur = _execute(
            conn,
            "DELETE FROM api_keys WHERE key_id = ? AND principal_id = ?",
            (key_id, principal_id),
        )
    return bool(getattr(cur, "rowcount", 0))


def insert_api_key(
    *,
    key_id: str,
    key_hash: str,
    principal_id: str,
    label: str = "",
    created_by: str | None = None,
    created_at: str | None = None,
    expires_at: str | None = None,
    key_prefix: str | None = None,
    key_ciphertext: str | None = None,
    billing_account_id: str | None = None,
    grants: list[dict[str, str]] | None = None,
) -> dict[str, Any]:
    """Create an API key with grants. Primarily used by tests and key issuance."""
    from datetime import datetime, timezone

    now = created_at or datetime.now(timezone.utc).replace(microsecond=0).isoformat()
    with connect() as conn:
        _execute(
            conn,
            """
            INSERT INTO api_keys (key_id, key_hash, principal_id, label, created_at, created_by, expires_at, key_prefix, key_ciphertext, billing_account_id)
            VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            """,
            (key_id, key_hash, principal_id, label, now, created_by or principal_id, expires_at, key_prefix, key_ciphertext, billing_account_id),
        )
        for grant in grants or []:
            _execute(
                conn,
                "INSERT INTO api_key_grants (key_id, library_id, role) VALUES (?, ?, ?)",
                (key_id, grant["library_id"], grant["role"]),
            )
    return {"key_id": key_id, "principal_id": principal_id, "grants": grants or []}


def insert_mcp_oauth_token(
    *,
    token_id: str,
    token_hash: str,
    principal_id: str,
    resource: str,
    expires_at: str,
    scope: str = "",
    client_id: str = "",
    created_at: str | None = None,
) -> dict[str, Any]:
    from datetime import datetime, timezone

    now = created_at or datetime.now(timezone.utc).replace(microsecond=0).isoformat()
    with connect() as conn:
        _execute(
            conn,
            """
            INSERT INTO mcp_oauth_tokens (
              token_id, token_hash, principal_id, resource, scope, client_id, expires_at, created_at
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?)
            """,
            (token_id, token_hash, principal_id, resource, scope, client_id, expires_at, now),
        )
    return {
        "token_id": token_id,
        "principal_id": principal_id,
        "resource": resource,
        "expires_at": expires_at,
        "client_id": client_id,
        "scope": scope,
    }


def get_mcp_oauth_token_by_hash(token_hash: str) -> dict[str, Any] | None:
    with connect() as conn:
        row = _fetchone(conn, "SELECT * FROM mcp_oauth_tokens WHERE token_hash = ?", (token_hash,))
    return _row_dict(row) if row else None


def revoke_mcp_oauth_token(token_id: str, *, revoked_at: str | None = None) -> bool:
    from datetime import datetime, timezone

    now = revoked_at or datetime.now(timezone.utc).replace(microsecond=0).isoformat()
    with connect() as conn:
        cur = _execute(
            conn,
            "UPDATE mcp_oauth_tokens SET revoked_at = ? WHERE token_id = ? AND revoked_at IS NULL",
            (now, token_id),
        )
    return bool(getattr(cur, "rowcount", 0))


def insert_mcp_oauth_auth_code(
    *,
    code_id: str,
    code_hash: str,
    principal_id: str,
    client_id: str,
    redirect_uri: str,
    code_challenge: str,
    resource: str,
    expires_at: str,
    scope: str = "",
    code_challenge_method: str = "S256",
    created_at: str | None = None,
) -> dict[str, Any]:
    from datetime import datetime, timezone

    now = created_at or datetime.now(timezone.utc).replace(microsecond=0).isoformat()
    with connect() as conn:
        _execute(
            conn,
            """
            INSERT INTO mcp_oauth_auth_codes (
              code_id, code_hash, principal_id, client_id, redirect_uri,
              code_challenge, code_challenge_method, resource, scope, expires_at, created_at
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            """,
            (
                code_id,
                code_hash,
                principal_id,
                client_id,
                redirect_uri,
                code_challenge,
                code_challenge_method,
                resource,
                scope,
                expires_at,
                now,
            ),
        )
    return {"code_id": code_id, "principal_id": principal_id, "expires_at": expires_at}


def get_mcp_oauth_auth_code_by_hash(code_hash: str) -> dict[str, Any] | None:
    with connect() as conn:
        row = _fetchone(conn, "SELECT * FROM mcp_oauth_auth_codes WHERE code_hash = ?", (code_hash,))
    return _row_dict(row) if row else None


def consume_mcp_oauth_auth_code(code_id: str, *, consumed_at: str | None = None) -> bool:
    from datetime import datetime, timezone

    now = consumed_at or datetime.now(timezone.utc).replace(microsecond=0).isoformat()
    with connect() as conn:
        cur = _execute(
            conn,
            "UPDATE mcp_oauth_auth_codes SET consumed_at = ? WHERE code_id = ? AND consumed_at IS NULL",
            (now, code_id),
        )
    return bool(getattr(cur, "rowcount", 0))


def append_write_audit_log(
    *,
    record_id: str,
    library_id: str,
    principal_id: str,
    api_key_id: str,
    report_kind: str,
    confirmation: str,
) -> None:
    from datetime import datetime, timezone

    now = datetime.now(timezone.utc).replace(microsecond=0).isoformat()
    with connect() as conn:
        _execute(
            conn,
            """
            INSERT INTO write_audit_log (
              id, record_id, library_id, principal_id, api_key_id, report_kind, confirmation, created_at
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?)
            """,
            (new_id("wa"), record_id, library_id, principal_id, api_key_id, report_kind, confirmation, now),
        )


def backfill_write_audit_log() -> int:
    """Create write_audit_log rows for pre-existing records that lack one.

    Records written before the audit log existed are attributed to their
    ``created_by`` principal so ``ma3_list_my_writes`` can enumerate historical
    uploads. Records with no known author (``created_by`` NULL — e.g. legacy
    migrated rows) cannot be attributed and are skipped. Idempotent: only rows
    missing an audit entry are inserted, and the audit ``created_at`` mirrors the
    record so chronological ordering stays correct. Historical entries are marked
    ``confirmation='backfilled'`` / ``api_key_id='backfill'`` to distinguish them
    from writes captured live.
    """
    inserted = 0
    with connect() as conn:
        rows = _fetchall(
            conn,
            """
            SELECT r.id, r.library_id, r.created_by, r.payload_json, r.created_at
            FROM records r
            LEFT JOIN write_audit_log w ON w.record_id = r.id
            WHERE w.record_id IS NULL AND r.created_by IS NOT NULL
            """,
        )
        for row in rows:
            payload = row["payload_json"]
            if isinstance(payload, str):
                try:
                    payload = json.loads(payload)
                except (TypeError, ValueError):
                    payload = {}
            if not isinstance(payload, dict):
                payload = {}
            report_kind = payload.get("report_kind") or "new"
            confirmation = payload.get("confirmation") or "backfilled"
            _execute(
                conn,
                """
                INSERT INTO write_audit_log (
                  id, record_id, library_id, principal_id, api_key_id, report_kind, confirmation, created_at
                ) VALUES (?, ?, ?, ?, ?, ?, ?, ?)
                """,
                (
                    new_id("wa"),
                    row["id"],
                    row["library_id"],
                    row["created_by"],
                    "backfill",
                    report_kind,
                    confirmation,
                    row["created_at"],
                ),
            )
            inserted += 1
    return inserted


def get_write_audit_for_record(record_id: str) -> dict[str, Any] | None:
    with connect() as conn:
        row = _fetchone(
            conn,
            """
            SELECT id, record_id, library_id, principal_id, api_key_id, report_kind, confirmation, created_at
            FROM write_audit_log
            WHERE record_id = ?
            ORDER BY created_at DESC
            LIMIT 1
            """,
            (record_id,),
        )
    return _row_dict(row) if row else None


def list_write_audit_for_principal(
    principal_id: str,
    *,
    limit: int = 50,
    offset: int = 0,
    status_filter: str | None = None,
    sort_by: str = "created_at",
    sort_dir: str = "desc",
) -> list[dict[str, Any]]:
    order_col = {
        "created_at": "w.created_at",
        "record_status": "r.status",
        "library_name": "l.name",
        "report_kind": "w.report_kind",
    }.get(sort_by, "w.created_at")
    direction = "ASC" if sort_dir == "asc" else "DESC"
    status_clause = ""
    if status_filter == "deleted":
        status_clause = " AND rd.record_id IS NOT NULL"
    elif status_filter == "buffered":
        status_clause = " AND rd.record_id IS NULL AND r.status = 'buffered'"
    elif status_filter == "active":
        status_clause = " AND rd.record_id IS NULL AND r.status = 'active'"
    with connect() as conn:
        rows = _fetchall(
            conn,
            f"""
            SELECT w.id, w.record_id, w.library_id, w.principal_id, w.api_key_id,
                   w.report_kind, w.confirmation, w.created_at, l.name AS library_name,
                   k.key_prefix, r.problem, r.status AS record_status, r.publish_at,
                   (rd.record_id IS NOT NULL) AS is_deleted
            FROM write_audit_log w
            LEFT JOIN libraries l ON l.id = w.library_id
            LEFT JOIN api_keys k ON k.key_id = w.api_key_id
            LEFT JOIN records r ON r.id = w.record_id
            LEFT JOIN record_deletions rd ON rd.record_id = w.record_id
            WHERE w.principal_id = ?
            {status_clause}
            ORDER BY {order_col} {direction}, w.created_at DESC
            LIMIT ? OFFSET ?
            """,
            (principal_id, limit, offset),
        )
    return [_row_dict(r) for r in rows]


def count_write_audit_for_principal(
    principal_id: str,
    *,
    status_filter: str | None = None,
) -> int:
    status_clause = ""
    if status_filter == "deleted":
        status_clause = " AND rd.record_id IS NOT NULL"
    elif status_filter == "buffered":
        status_clause = " AND rd.record_id IS NULL AND r.status = 'buffered'"
    elif status_filter == "active":
        status_clause = " AND rd.record_id IS NULL AND r.status = 'active'"
    with connect() as conn:
        row = _fetchone(
            conn,
            f"""
            SELECT COUNT(*) AS c FROM write_audit_log w
            LEFT JOIN records r ON r.id = w.record_id
            LEFT JOIN record_deletions rd ON rd.record_id = w.record_id
            WHERE w.principal_id = ?
            {status_clause}
            """,
            (principal_id,),
        )
    return int(row["c"]) if row else 0


def count_buffered_for_principal(principal_id: str) -> int:
    with connect() as conn:
        row = _fetchone(
            conn,
            """
            SELECT COUNT(*) AS c FROM records
            WHERE status = 'buffered' AND created_by = ?
            """,
            (principal_id,),
        )
    return int(row["c"]) if row else 0


def get_library_write_buffer_hours(library_id: str) -> int:
    lib = get_library(library_id)
    if not lib:
        return 24
    try:
        return max(0, int(lib.get("write_buffer_hours") if lib.get("write_buffer_hours") is not None else 24))
    except (TypeError, ValueError):
        return 24


def set_library_write_buffer_hours(library_id: str, hours: int) -> None:
    hours = max(0, min(hours, 168))
    with connect() as conn:
        _execute(conn, "UPDATE libraries SET write_buffer_hours = ? WHERE id = ?", (hours, library_id))


def apply_record_relations_from_payload(record_id: str, payload: dict[str, Any]) -> None:
    based_on = payload.get("based_on_record_ids") if isinstance(payload, dict) else []
    if isinstance(based_on, list) and based_on:
        insert_record_relations(
            source_id=record_id,
            based_on_record_ids=[str(x) for x in based_on],
            relation_type=payload.get("relation_type") if isinstance(payload, dict) else None,
        )


def _record_from_row(row: Any) -> dict[str, Any]:
    rec = _row_dict(row)
    payload = rec.pop("payload_json", None)
    if isinstance(payload, str):
        rec["payload"] = json.loads(payload)
    else:
        rec["payload"] = payload if payload is not None else {}
    return rec


def fetch_buffered_records_for_principal(
    record_ids: list[str],
    principal_id: str,
) -> list[dict[str, Any]]:
    unique_ids = list(dict.fromkeys(str(rid) for rid in record_ids if rid))
    if not unique_ids:
        return []
    placeholders = ",".join("?" for _ in unique_ids)
    with connect() as conn:
        rows = _fetchall(
            conn,
            f"""
            SELECT r.*, l.deletion_protection, l.retention_days
            FROM records r
            INNER JOIN write_audit_log w ON w.record_id = r.id AND w.principal_id = ?
            LEFT JOIN record_deletions rd ON rd.record_id = r.id
            LEFT JOIN libraries l ON l.id = r.library_id
            WHERE r.id IN ({placeholders})
              AND r.status = 'buffered'
              AND rd.record_id IS NULL
            """,
            (principal_id, *unique_ids),
        )
    out: list[dict[str, Any]] = []
    for row in rows:
        rec = _record_from_row(row)
        rec["deletion_protection"] = bool(rec.pop("deletion_protection", False))
        rec["retention_days"] = int(rec.pop("retention_days") or 30)
        out.append(rec)
    return out


def publish_buffered_records_batch(record_ids: list[str], principal_id: str) -> int:
    records = fetch_buffered_records_for_principal(record_ids, principal_id)
    if not records:
        return 0
    ids = [str(record["id"]) for record in records]
    placeholders = ",".join("?" for _ in ids)
    with connect() as conn:
        _execute(
            conn,
            f"""
            UPDATE records SET status = ?, publish_at = NULL
            WHERE id IN ({placeholders}) AND status = 'buffered'
            """,
            ("active", *ids),
        )
    for record in records:
        rid = str(record["id"])
        sync_record_search_index(rid)
        apply_record_relations_from_payload(rid, record.get("payload") or {})
    return len(records)


def delete_buffered_records_for_principal_batch(record_ids: list[str], principal_id: str) -> int:
    records = fetch_buffered_records_for_principal(record_ids, principal_id)
    count = 0
    for record in records:
        rid = str(record["id"])
        if record.get("deletion_protection"):
            soft_delete_record(rid)
        else:
            hard_delete_record(rid, deleted_by=principal_id)
        count += 1
    return count


def publish_buffered_record(
    record_id: str,
    *,
    record: dict[str, Any] | None = None,
) -> dict[str, Any] | None:
    if record is None:
        record = get_record(record_id)
    if not record or record.get("status") != "buffered":
        return None
    with connect() as conn:
        _execute(
            conn,
            "UPDATE records SET status = ?, publish_at = NULL WHERE id = ? AND status = 'buffered'",
            ("active", record_id),
        )
    sync_record_search_index(record_id)
    return get_record(record_id)


def update_buffered_record(
    record_id: str,
    *,
    problem: str,
    outcome: str,
    result_summary: str,
    payload: dict[str, Any],
    publish_at: str | None,
) -> dict[str, Any] | None:
    record = get_record(record_id)
    if not record or record.get("status") != "buffered":
        return None
    raw = json.dumps(payload)
    with connect() as conn:
        if is_postgres():
            _execute(
                conn,
                """
                UPDATE records
                SET problem = ?, outcome = ?, result_summary = ?, payload_json = ?::jsonb, publish_at = ?
                WHERE id = ? AND status = 'buffered'
                """,
                (problem, outcome, result_summary, raw, publish_at, record_id),
            )
        else:
            _execute(
                conn,
                """
                UPDATE records
                SET problem = ?, outcome = ?, result_summary = ?, payload_json = ?, publish_at = ?
                WHERE id = ? AND status = 'buffered'
                """,
                (problem, outcome, result_summary, raw, publish_at, record_id),
            )
    sync_record_search_index(record_id)
    return get_record(record_id)


def publish_due_buffered_records(*, limit: int = 500) -> int:
    from datetime import datetime, timezone

    now = datetime.now(timezone.utc).replace(microsecond=0).isoformat()
    with connect() as conn:
        rows = _fetchall(
            conn,
            """
            SELECT id FROM records
            WHERE status = 'buffered' AND publish_at IS NOT NULL AND publish_at <= ?
            ORDER BY publish_at ASC
            LIMIT ?
            """,
            (now, limit),
        )
    count = 0
    for row in rows:
        rid = str(row["id"])
        record = get_record(rid)
        if publish_buffered_record(rid, record=record):
            apply_record_relations_from_payload(rid, (record or {}).get("payload") or {})
            count += 1
    return count


def backfill_buffered_search_indexes(*, limit: int = 1000) -> int:
    """Build missing owner-scoped indexes for records created before this feature."""
    embedding_clause = ""
    if not settings.disable_embeddings:
        embedding_clause = """
          OR e.record_id IS NULL
          OR e.status != r.status
          OR COALESCE(e.created_by, '') != COALESCE(r.created_by, '')
        """
    with connect() as conn:
        rows = _fetchall(
            conn,
            f"""
            SELECT r.id
            FROM records r
            LEFT JOIN record_search_index i ON i.record_id = r.id
            LEFT JOIN record_embeddings e ON e.record_id = r.id
            WHERE r.status = 'buffered'
              AND (
                i.record_id IS NULL
                OR i.status != r.status
                OR COALESCE(i.created_by, '') != COALESCE(r.created_by, '')
                {embedding_clause}
              )
            ORDER BY r.created_at DESC
            LIMIT ?
            """,
            (limit,),
        )
    count = 0
    for row in rows:
        sync_record_search_index(str(row["id"]))
        count += 1
    return count


def list_feedback_for_principal(
    principal_id: str,
    *,
    limit: int = 50,
    offset: int = 0,
    vote_filter: str | None = None,
    sort_by: str = "updated_at",
    sort_dir: str = "desc",
) -> list[dict[str, Any]]:
    order_col = {
        "updated_at": "f.updated_at",
        "vote": "f.vote",
        "library_name": "l.name",
    }.get(sort_by, "f.updated_at")
    direction = "ASC" if sort_dir == "asc" else "DESC"
    vote_clause = ""
    if vote_filter == "up":
        vote_clause = " AND f.vote > 0"
    elif vote_filter == "down":
        vote_clause = " AND f.vote < 0"
    with connect() as conn:
        rows = _fetchall(
            conn,
            f"""
            SELECT f.record_id, f.vote, f.updated_at,
                   r.problem, r.library_id, r.status,
                   l.name AS library_name
            FROM record_feedback f
            LEFT JOIN records r ON r.id = f.record_id
            LEFT JOIN libraries l ON l.id = r.library_id
            WHERE f.principal_id = ?
            {vote_clause}
            ORDER BY {order_col} {direction}, f.updated_at DESC
            LIMIT ? OFFSET ?
            """,
            (principal_id, limit, offset),
        )
    return [_row_dict(r) for r in rows]


def count_feedback_for_principal(
    principal_id: str,
    *,
    vote_filter: str | None = None,
) -> int:
    vote_clause = ""
    if vote_filter == "up":
        vote_clause = " AND vote > 0"
    elif vote_filter == "down":
        vote_clause = " AND vote < 0"
    with connect() as conn:
        row = _fetchone(
            conn,
            f"SELECT COUNT(*) AS c FROM record_feedback WHERE principal_id = ?{vote_clause}",
            (principal_id,),
        )
    return int(row["c"]) if row else 0


def get_library_stats(library_id: str) -> dict[str, Any] | None:
    lib = get_library(library_id)
    if not lib:
        return None
    with connect() as conn:
        case_row = _fetchone(conn, "SELECT COUNT(*) AS c FROM cases WHERE library_id = ?", (library_id,))
        status_rows = _fetchall(
            conn,
            "SELECT status, COUNT(*) AS c FROM records WHERE library_id = ? GROUP BY status",
            (library_id,),
        )
        if is_postgres():
            outcome_rows = _fetchall(
                conn,
                """
                SELECT outcome, COUNT(*) AS c FROM records
                WHERE library_id = ? AND status = 'active'
                GROUP BY outcome ORDER BY c DESC, outcome
                """,
                (library_id,),
            )
            task_rows = _fetchall(
                conn,
                """
                SELECT COALESCE(payload_json->>'task_type', 'unknown') AS task_type, COUNT(*) AS c
                FROM records WHERE library_id = ? AND status = 'active'
                GROUP BY 1 ORDER BY c DESC, task_type
                """,
                (library_id,),
            )
        else:
            outcome_rows = _fetchall(
                conn,
                """
                SELECT outcome, COUNT(*) AS c FROM records
                WHERE library_id = ? AND status = 'active'
                GROUP BY outcome ORDER BY c DESC, outcome
                """,
                (library_id,),
            )
            task_rows = _fetchall(
                conn,
                """
                SELECT COALESCE(json_extract(payload_json, '$.task_type'), 'unknown') AS task_type,
                       COUNT(*) AS c
                FROM records WHERE library_id = ? AND status = 'active'
                GROUP BY 1 ORDER BY c DESC, task_type
                """,
                (library_id,),
            )
        org_row = _fetchone(conn, "SELECT name FROM organizations WHERE id = ?", (lib.get("org_id"),))
    by_status = {str(r["status"]): int(r["c"]) for r in status_rows}
    return {
        **lib,
        "org_name": org_row["name"] if org_row else str(lib.get("org_id") or ""),
        "cases": int(case_row["c"]) if case_row else 0,
        "records": {
            "total": sum(by_status.values()),
            "by_status": by_status,
        },
        "by_outcome": [{"outcome": str(r["outcome"]), "count": int(r["c"])} for r in outcome_rows],
        "by_task_type": [{"task_type": str(r["task_type"]), "count": int(r["c"])} for r in task_rows],
    }


def get_record_deletion(record_id: str) -> dict[str, Any] | None:
    with connect() as conn:
        row = _fetchone(conn, "SELECT * FROM record_deletions WHERE record_id = ?", (record_id,))
    return _row_dict(row) if row else None


def insert_record_deletion(*, record_id: str, library_id: str, deleted_by: str) -> None:
    from datetime import datetime, timezone

    now = datetime.now(timezone.utc).replace(microsecond=0).isoformat()
    with connect() as conn:
        _execute(
            conn,
            """
            INSERT INTO record_deletions (record_id, library_id, deleted_by, deleted_at)
            VALUES (?, ?, ?, ?)
            ON CONFLICT (record_id) DO NOTHING
            """,
            (record_id, library_id, deleted_by, now),
        )


def delete_record_search_index(record_id: str) -> None:
    with connect() as conn:
        if _table_exists(conn, "record_search_index"):
            _execute(conn, "DELETE FROM record_search_index WHERE record_id = ?", (record_id,))


def mark_relations_source_deleted(record_id: str) -> None:
    with connect() as conn:
        _execute(
            conn,
            """
            UPDATE record_relations
            SET source_deleted = 1
            WHERE target_id = ? OR source_id = ?
            """,
            (record_id, record_id),
        )


def relation_source_deleted(*, source_id: str, target_id: str) -> bool:
    with connect() as conn:
        row = _fetchone(
            conn,
            """
            SELECT source_deleted FROM record_relations
            WHERE source_id = ? AND target_id = ?
            LIMIT 1
            """,
            (source_id, target_id),
        )
    parsed = _row_dict(row)
    return bool(parsed and parsed.get("source_deleted"))


def set_trashed_at(record_id: str, trashed_at: str) -> None:
    with connect() as conn:
        _execute(conn, "UPDATE records SET trashed_at = ? WHERE id = ?", (trashed_at, record_id))


def is_record_owner(record_id: str, principal_id: str) -> bool:
    record = get_record(record_id)
    if not record:
        return False
    if record.get("created_by") == principal_id:
        return True
    audit = get_write_audit_for_record(record_id)
    return audit is not None and audit.get("principal_id") == principal_id


def hard_delete_record(record_id: str, *, deleted_by: str) -> None:
    record = get_record(record_id)
    if not record:
        return
    library_id = str(record["library_id"])
    insert_record_deletion(record_id=record_id, library_id=library_id, deleted_by=deleted_by)
    mark_relations_source_deleted(record_id)
    with connect() as conn:
        _execute(conn, "DELETE FROM records WHERE id = ?", (record_id,))
    _delete_record_embeddings(record_id)
    delete_record_search_index(record_id)


def soft_delete_record(record_id: str) -> None:
    from datetime import datetime, timezone

    now = datetime.now(timezone.utc).replace(microsecond=0).isoformat()
    with connect() as conn:
        _execute(
            conn,
            "UPDATE records SET status = ?, trashed_at = ? WHERE id = ?",
            ("trashed", now, record_id),
        )
    sync_record_search_index(record_id)


def restore_trashed_record(record_id: str) -> None:
    with connect() as conn:
        _execute(
            conn,
            "UPDATE records SET status = ?, trashed_at = NULL WHERE id = ?",
            ("active", record_id),
        )
    sync_record_search_index(record_id)


def purge_expired_trashed_record(record_id: str, *, deleted_by: str) -> None:
    hard_delete_record(record_id, deleted_by=deleted_by)


def library_deletion_protection(library_id: str) -> tuple[bool, int]:
    lib = get_library(library_id)
    if not lib:
        return False, 30
    return bool(lib.get("deletion_protection")), int(lib.get("retention_days") or 30)


def is_trash_restore_expired(record_id: str) -> bool:
    record = get_record(record_id)
    if not record or record.get("status") != "trashed":
        return False
    trashed_at = record.get("trashed_at")
    if not trashed_at:
        return False
    protected, retention_days = library_deletion_protection(str(record["library_id"]))
    if not protected:
        return False
    from datetime import datetime, timedelta, timezone

    try:
        ts = datetime.fromisoformat(str(trashed_at))
    except ValueError:
        return False
    if ts.tzinfo is None:
        ts = ts.replace(tzinfo=timezone.utc)
    expiry = ts + timedelta(days=retention_days)
    return datetime.now(timezone.utc) >= expiry


from app.storage.search import search_records  # noqa: E402
