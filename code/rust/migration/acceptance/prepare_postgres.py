#!/usr/bin/env python3
"""Prepare the isolated loopback PostgreSQL fixtures for the Rust contract jobs.

This script only talks to the fixture-only PostgreSQL service on
127.0.0.1:15439 as ma3_contract. It creates the requested databases when they
are absent, initializes the legacy schema through the historical Python
app.storage.db.initialize_database, adds one synthetic JSONB record, and leaves
an empty fresh database for Rust schema initialization. It never drops or
truncates an existing database.
"""
from __future__ import annotations

import argparse
import json
import os
import re
import sys
from datetime import datetime, timezone
from pathlib import Path
from urllib.parse import urlsplit

import psycopg
from psycopg import sql

HOST = "127.0.0.1"
PORT = 15439
USER = "ma3_contract"
CONTROL_DATABASE = "ma3_contract"
DEFAULT_LEGACY_DATABASE = "ma3_rust_legacy_ci"
DEFAULT_FRESH_DATABASE = "ma3_rust_fresh_ci"
DEFAULT_URL = f"postgresql://{USER}@{HOST}:{PORT}/{CONTROL_DATABASE}"
RESERVED_DATABASES = {
    CONTROL_DATABASE,
    "ma3_rust_fresh_20261104",
    "postgres",
    "template0",
    "template1",
}
IDENTIFIER = re.compile(r"^[a-z][a-z0-9_]{0,62}$")
SYNTHETIC_RECORD_ID = "record_release_metadata_fixture"


def _fail(message: str) -> None:
    raise SystemExit(f"prepare_postgres: {message}")


def _validate_fixture_url(raw: str) -> str:
    parts = urlsplit(raw)
    if parts.scheme not in {"postgresql", "postgres"}:
        _fail("only postgresql loopback URLs are allowed")
    if parts.hostname != HOST:
        _fail(f"database host must be {HOST}")
    if parts.port != PORT:
        _fail(f"database port must be {PORT}")
    if parts.username != USER:
        _fail(f"database user must be {USER}")
    if parts.password:
        _fail("passwords are not allowed for the trust-only local fixture")
    if parts.path != f"/{CONTROL_DATABASE}":
        _fail(f"control database must be {CONTROL_DATABASE}")
    if parts.query or parts.fragment:
        _fail("query parameters and fragments are not allowed")
    return raw


def _validate_database_name(name: str) -> str:
    if not IDENTIFIER.fullmatch(name):
        _fail(f"unsafe database name: {name!r}")
    if name in RESERVED_DATABASES:
        _fail(f"refusing to touch reserved fixture database: {name}")
    if not name.startswith("ma3_rust_"):
        _fail(f"prepare-owned databases must start with ma3_rust_: {name}")
    return name


def _url_for(database: str) -> str:
    return f"postgresql://{USER}@{HOST}:{PORT}/{database}"


def _database_exists(admin: psycopg.Connection, database: str) -> bool:
    with admin.cursor() as cursor:
        cursor.execute("SELECT 1 FROM pg_database WHERE datname = %s", (database,))
        return cursor.fetchone() is not None


def _create_database(admin: psycopg.Connection, database: str) -> None:
    with admin.cursor() as cursor:
        cursor.execute(sql.SQL("CREATE DATABASE {}").format(sql.Identifier(database)))


def _public_table_count(database: str) -> int:
    with psycopg.connect(_url_for(database)) as connection:
        with connection.cursor() as cursor:
            cursor.execute("SELECT COUNT(*) FROM pg_tables WHERE schemaname = 'public'")
            row = cursor.fetchone()
    return int(row[0])


def _initialize_legacy_schema(url: str) -> None:
    server_root = Path(__file__).resolve().parents[4] / "code" / "server"
    sys.path.insert(0, str(server_root))
    os.environ["MA3_DATABASE_URL"] = url
    os.environ["MA3_DISABLE_EMBEDDINGS"] = "1"
    from app.storage.db import initialize_database

    initialize_database()


def _insert_synthetic_record(url: str) -> None:
    payload = json.dumps(
        {
            "tags": ["release-metadata-fixture"],
            "task_type": "fixture",
            "synthetic": True,
        },
        ensure_ascii=False,
        separators=(",", ":"),
    )
    created_at = datetime.now(timezone.utc).replace(microsecond=0).isoformat()
    with psycopg.connect(url) as connection:
        with connection.cursor() as cursor:
            cursor.execute(
                """
                INSERT INTO records (
                  id, library_id, case_id, status, problem, outcome,
                  result_summary, payload_json, created_by, created_at
                )
                VALUES (%s, %s, NULL, 'active', %s, %s, %s, %s::jsonb, NULL, %s)
                ON CONFLICT (id) DO NOTHING
                """,
                (
                    SYNTHETIC_RECORD_ID,
                    "lib_default",
                    "Synthetic release metadata fixture record",
                    "resolved",
                    "Isolated PostgreSQL wire-contract fixture.",
                    payload,
                    created_at,
                ),
            )


def _write_env(path: str | None, legacy_url: str, fresh_url: str) -> None:
    lines = [
        f"MA3_TEST_DATABASE_URL={legacy_url}",
        f"MA3_TEST_FRESH_DATABASE_URL={fresh_url}",
    ]
    for line in lines:
        print(line)
    if path:
        with open(path, "a", encoding="utf-8") as handle:
            handle.write("\n".join(lines) + "\n")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--url",
        default=os.environ.get("MA3_PREPARE_POSTGRES_URL", DEFAULT_URL),
        help="loopback fixture control URL",
    )
    parser.add_argument("--legacy-database", default=DEFAULT_LEGACY_DATABASE)
    parser.add_argument("--fresh-database", default=DEFAULT_FRESH_DATABASE)
    parser.add_argument("--github-env", default=None)
    args = parser.parse_args()

    admin_url = _validate_fixture_url(args.url)
    legacy = _validate_database_name(args.legacy_database)
    fresh = _validate_database_name(args.fresh_database)
    if legacy == fresh:
        _fail("legacy and fresh databases must differ")

    with psycopg.connect(admin_url, autocommit=True) as admin:
        if not _database_exists(admin, CONTROL_DATABASE):
            _fail(f"control database {CONTROL_DATABASE} is missing")

        if not _database_exists(admin, legacy):
            _create_database(admin, legacy)

        if not _database_exists(admin, fresh):
            _create_database(admin, fresh)
        elif _public_table_count(fresh) > 0:
            _fail(
                f"fresh database {fresh} already contains tables; "
                "choose a new --fresh-database instead of dropping it"
            )

    legacy_url = _url_for(legacy)
    fresh_url = _url_for(fresh)
    _initialize_legacy_schema(legacy_url)
    _insert_synthetic_record(legacy_url)
    _write_env(args.github_env, legacy_url, fresh_url)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
