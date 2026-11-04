"""Run unchanged legacy HTTP integration tests against the Rust process.

Only HTTP fixtures are replaced. Existing Python storage helpers seed an isolated
SQLite database, so Rust is checked against the actual historical schema and
unchanged assertions. Python monkeypatches to application functions cannot affect
the external Rust process; tests requiring such mocks need explicit wire mocks.
"""
from __future__ import annotations

import base64
import hashlib
import json
import os
import socket
import sqlite3
import subprocess
import time
import threading
from dataclasses import fields
from pathlib import Path
from urllib.parse import unquote

import httpx
import pytest

_ACTIVE_CLIENT = None
_ACTIVE_DATABASE_URL = None
_BRIDGED_IDENTITY = None


def _runtime_settings(settings, baseline):
    """Translate test configuration into a real Rust process environment.

    Legacy tests mutate Python settings between requests. Restarting this owned
    fixture applies the same configuration without any production backdoor or
    Python-generated API responses. Function/network mocks remain separate.
    """
    env = dict(baseline)
    bools = ("local_auth", "local_auth_open_registration", "rate_limit_enabled",
             "read_quota_enforce", "org_storage_quota_enforce", "metrics_enabled",
             "authing_enabled")
    scalars = ("max_keys_per_principal", "max_record_bytes",
               "personal_library_quota_bytes_free", "personal_library_quota_bytes_paid",
               "billing_provider", "public_base_url", "vector_scan_limit",
               "authing_issuer", "authing_app_id", "authing_app_secret",
               "authing_redirect_uri", "authing_post_logout_redirect_uri", "authing_account_url",
               "stripe_secret_key", "stripe_webhook_secret", "stripe_price_pro", "stripe_price_team")
    lists = ("writer_api_keys", "maintainer_api_keys", "paid_principal_ids", "auth_admin_users")
    for name in bools:
        if hasattr(settings, name): env["MA3_"+name.upper()] = "1" if getattr(settings,name) else "0"
    for name in scalars:
        if hasattr(settings,name):
            value=getattr(settings,name)
            env["MA3_"+name.upper()] = "" if value is None else str(value)
    for name in lists:
        if hasattr(settings,name): env["MA3_"+name.upper()] = ",".join(getattr(settings,name) or ())
    env["MA3_PRINCIPAL_STORAGE_TIERS"] = ",".join(
        f"{principal}={tier}" for principal,tier in sorted(settings.principal_storage_tiers.items()))
    for field in fields(settings):
        name=field.name;value=getattr(settings,name)
        if name.startswith(("search_", "plan_max_libraries_")) and isinstance(value,(str,int,float,bool)):
            env["MA3_"+name.upper()] = str(value).lower() if isinstance(value,bool) else str(value)
    return env


def _sqlite_path(url: str) -> Path | None:
    if not url.startswith("sqlite:"):
        return None
    raw = url.removeprefix("sqlite://")
    if raw.startswith("/"):
        return Path(unquote(raw))
    return Path(unquote(raw.lstrip("/")))


def _session_token(principal_id: str, username: str, is_admin: bool) -> str:
    from cryptography.fernet import Fernet

    secret = "ma3-dev-insecure-key-encryption"
    key = base64.urlsafe_b64encode(hashlib.sha256(secret.encode()).digest())
    payload = {
        "v": 1,
        "pid": principal_id,
        "u": username,
        "admin": bool(is_admin),
        "exp": int(time.time()) + 7 * 24 * 3600,
    }
    token = Fernet(key).encrypt(
        json.dumps(payload, separators=(",", ":")).encode("utf-8")
    )
    return "local.v1." + token.decode("ascii")


def _bridge_session(user) -> None:
    """Give the external Rust process a real locally-signed test session.

    This is a test-harness identity bridge only. It uses the same Fernet format
    and SQLite account rows the Rust server verifies; no production header or
    backdoor is introduced.
    """
    client = _ACTIVE_CLIENT
    if client is None:
        return
    try:
        client.cookies.delete("ma3_session")
    except Exception:
        pass
    if user is None:
        return
    path = _sqlite_path(_ACTIVE_DATABASE_URL or "")
    if path is not None and not path.exists():
        return
    if path is None and not (_ACTIVE_DATABASE_URL or "").startswith("postgresql:"):
        return
    username = "harness_" + hashlib.sha256(user.principal_id.encode()).hexdigest()[:16]
    display_name = (user.display_name or user.sub or username)[:32]
    from app.storage import db
    timestamp=time.strftime("%Y-%m-%dT%H:%M:%S+00:00",time.gmtime())
    with db.connect() as conn:
        db._execute(conn,
            "INSERT INTO principals(id,kind,display_name,sso_user,display_name_locked,plan_code,created_at) "
            "VALUES (?, 'user', ?, ?, 0, 'free', ?) "
            "ON CONFLICT(id) DO UPDATE SET display_name=CASE WHEN principals.display_name_locked=1 "
            "THEN principals.display_name ELSE excluded.display_name END",
            (user.principal_id, display_name, user.sub or username,timestamp),
        )
        db._execute(conn,
            "INSERT INTO local_accounts(username,password_hash,principal_id,is_admin,created_at) "
            "VALUES (?, 'harness', ?, ?, ?) "
            "ON CONFLICT(username) DO UPDATE SET principal_id=excluded.principal_id, is_admin=excluded.is_admin",
            (username, user.principal_id, 1 if user.is_admin else 0,timestamp),
        )
    token = _session_token(user.principal_id, username, bool(user.is_admin))
    client.cookies.set("ma3_session", token)
    # Some legacy tests clear the cookie jar to test locale defaults while the
    # Python identity monkeypatch would still authenticate. Preserve only the
    # signed session cookie in that case.
    jar = client.cookies
    if not getattr(jar, "_ma3_bridge_clear", False):
        original_clear = jar.clear

        def keep_session_clear(*args, **kwargs):
            session = jar.get("ma3_session")
            original_clear(*args, **kwargs)
            if session:
                jar.set("ma3_session", session)

        try:
            jar.clear = keep_session_clear
            jar._ma3_bridge_clear = True
        except Exception:
            pass


def _bridge_test_modules():
    import sys

    for module in list(sys.modules.values()):
        path = getattr(module, "__file__", "") or ""
        if "code/server/tests/" not in path:
            continue
        original = getattr(module, "_patch_session", None)
        if not callable(original) or getattr(original, "_ma3_bridged", False):
            continue

        def bridged(monkeypatch, user, _original=original):
            _original(monkeypatch, user)
            # Mirror the identity mock's lifetime, including nested
            # MonkeyPatch.context() scopes, without changing API responses.
            monkeypatch.setattr(sys.modules[__name__], "_BRIDGED_IDENTITY", (user, object()))
            _bridge_session(user)

        bridged._ma3_bridged = True
        setattr(module, "_patch_session", bridged)


def pytest_sessionstart(session):
    _bridge_test_modules()


def pytest_collection_modifyitems(config, items):
    _bridge_test_modules()


@pytest.hookimpl(tryfirst=True)
def pytest_fixture_setup(fixturedef, request):
    if fixturedef.argname != "isolated_client":
        return None

    from app.core.config import settings
    from app.storage import db

    root = Path(__file__).resolve().parents[4]
    binary = Path(os.environ.get("MA3_ACCEPTANCE_BINARY", str(root / "target/debug/ma3")))
    if not binary.is_file():
        raise RuntimeError("Build the Rust executable before running HTTP acceptance")
    tmp_path = request.getfixturevalue("tmp_path")
    monkeypatch = request.getfixturevalue("monkeypatch")
    ci_postgres=None
    if os.environ.get("MA3_CI_DATABASE_URL"):
        from urllib.parse import urlparse
        target=urlparse(os.environ["MA3_CI_DATABASE_URL"])
        if target.hostname!="127.0.0.1" or target.port!=15439:
            raise RuntimeError("Reviewer PostgreSQL adapter only targets the owned loopback:15439 fixture")
        ci_postgres=request.getfixturevalue("_ci_postgres_admin")
    database_url = ci_postgres["test_url"] if ci_postgres else "sqlite:///" + str(tmp_path / "legacy-http.db")
    monkeypatch.setenv("MA3_DATABASE_URL", database_url)
    for name, value in {"database_url": database_url, "dev_auth": True,
                        "dev_api_key": "ma3dev", "disable_embeddings": True,
                        "public_base_url": "http://testserver"}.items():
        monkeypatch.setattr(settings, name, value)
    global _ACTIVE_DATABASE_URL, _BRIDGED_IDENTITY
    _ACTIVE_DATABASE_URL = database_url
    _BRIDGED_IDENTITY = None
    db.initialize_database()
    if ci_postgres:
        from tests.integration.conftest import _truncate_postgres_public_tables
        _truncate_postgres_public_tables()
        db.initialize_database()
    db.set_library_write_buffer_hours(settings.default_library_id, 0)

    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    env = dict(os.environ)
    env.update({"MA3_DATABASE_URL": database_url, "MA3_API_KEY_ENCRYPTION_SECRET": "ma3-dev-insecure-key-encryption",
                "MA3_LISTEN": f"127.0.0.1:{port}",
                "MA3_DEV_AUTH": "1", "MA3_DEV_API_KEY": "ma3dev",
                "MA3_DISABLE_EMBEDDINGS": "1", "MA3_BOOTSTRAP_SELFHOST": "0",
                "MA3_PUBLIC_BASE_URL": "http://testserver", "MA3_CLIENT_DIR": str(root / "code/client"),
                "MA3_RATE_LIMIT_ENABLED": "1" if settings.rate_limit_enabled else "0",
                "MA3_READ_QUOTA_ENFORCE": "1" if settings.read_quota_enforce else "0"})
    log_path = tmp_path / "rust-http.log"
    log_file = log_path.open("w")
    current_runtime = _runtime_settings(settings,env)
    identity_scope = _BRIDGED_IDENTITY
    initial_bootstrap = settings.bootstrap_selfhost
    import app.auth.session as session_module
    baseline_resolver = session_module.resolve_session_user
    previous_resolver = baseline_resolver
    process = subprocess.Popen([str(binary), "serve"], cwd=root, env=current_runtime,
                               stdout=log_file, stderr=subprocess.STDOUT)
    restart_lock = threading.Lock()

    def stop_process():
        process.terminate()
        try: process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            process.kill();process.wait(timeout=5)

    def before_request(http_request):
        nonlocal process,current_runtime,identity_scope,previous_resolver
        with restart_lock:
            resolver = session_module.resolve_session_user
            if http_request.url.path.startswith("/api/keys"):
                import app.services.portal_actor_service as portal_actor_service
                resolver = portal_actor_service.resolve_session_user
            elif http_request.url.path.startswith("/ui/keys"):
                import app.api.routes_keys as routes_keys
                resolver = routes_keys.resolve_session_user
            scope_changed = _BRIDGED_IDENTITY is not identity_scope
            resolver_changed = resolver is not previous_resolver
            if scope_changed or resolver_changed:
                identity_scope = _BRIDGED_IDENTITY
                previous_resolver = resolver
                code = getattr(resolver, "__code__", None)
                is_test_resolver = code and Path(code.co_filename).resolve().is_relative_to(root / "code/server/tests")
                if is_test_resolver:
                    # Some original fixtures define their identity lambda inline
                    # instead of calling _patch_session. Execute only that owned
                    # test identity function, never the production OIDC resolver.
                    user = resolver(None)
                else:
                    user = identity_scope[0] if identity_scope else None
                _bridge_session(user)
                # httpx prepares Cookie before invoking request hooks. Reflect
                # the identity scope while retaining per-request locale cookies.
                cookies = [part.strip() for part in http_request.headers.get("cookie", "").split(";")
                           if part.strip() and part.split("=", 1)[0].strip() != "ma3_session"]
                session = client.cookies.get("ma3_session")
                if session:
                    cookies.append("ma3_session=" + session)
                if cookies:
                    http_request.headers["cookie"] = "; ".join(cookies)
                else:
                    http_request.headers.pop("cookie", None)
            next_runtime = _runtime_settings(settings,env)
            if settings.bootstrap_selfhost != initial_bootstrap:
                next_runtime["MA3_BOOTSTRAP_SELFHOST"] = "1" if settings.bootstrap_selfhost else "0"
            if next_runtime != current_runtime:
                stop_process()
                current_runtime = next_runtime
                process = subprocess.Popen([str(binary), "serve"],cwd=root,env=current_runtime,
                                           stdout=log_file,stderr=subprocess.STDOUT)
                deadline = time.monotonic()+10
                with httpx.Client(trust_env=False,timeout=.5) as probe:
                    while time.monotonic()<deadline:
                        if process.poll() is not None:
                            raise RuntimeError(f"Rust fixture config reload failed; inspect {log_path}")
                        try:
                            if probe.get(f"http://127.0.0.1:{port}/healthz").status_code==200:break
                        except httpx.TransportError:pass
                        time.sleep(.03)
                    else:raise RuntimeError("Rust fixture config reload timed out")
        # ASGI TestClient routes this logical host back to the application.
        # Preserve server-generated headers/body; route only the owned fixture.
        if http_request.url.host == "testserver":
            http_request.url=http_request.url.copy_with(scheme="http",host="127.0.0.1",port=port)

    client = httpx.Client(base_url=f"http://127.0.0.1:{port}", headers={"Host": "testserver"},
                          follow_redirects=True, trust_env=False, timeout=10,
                          event_hooks={"request":[before_request]})

    def cleanup():
        global _ACTIVE_CLIENT
        _ACTIVE_CLIENT = None
        client.close()
        stop_process()
        log_file.close()

    global _ACTIVE_CLIENT
    _ACTIVE_CLIENT = client
    request.addfinalizer(cleanup)
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        if process.poll() is not None:
            raise RuntimeError(f"Rust process exited during startup; inspect {log_path}")
        try:
            if client.get("/healthz").status_code == 200:
                break
        except httpx.TransportError:
            pass
        time.sleep(.05)
    else:
        raise RuntimeError(f"Rust process not ready; inspect {log_path}")
    fixturedef.cached_result = (client, fixturedef.cache_key(request), None)
    return client
