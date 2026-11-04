"""Supervisor OAuth authorization server contracts using real Rust HTTP and OIDC."""
import base64
from concurrent.futures import ThreadPoolExecutor
import hashlib
import sqlite3
import threading
from urllib.parse import parse_qs, urlparse

import pytest

from test_oidc_wire import oidc_provider, rust_oidc, start_login

VERIFIER = "supervisor-oauth-verifier-" + "a"*48
CHALLENGE = base64.urlsafe_b64encode(hashlib.sha256(VERIFIER.encode()).digest()).rstrip(b"=").decode()
REDIRECT = "http://127.0.0.1:54321/callback"


def params(fixture, **extra):
    values = {"response_type":"code","client_id":"cursor-local","redirect_uri":REDIRECT,
              "code_challenge":CHALLENGE,"code_challenge_method":"S256",
              "state":"state-kept-across-login","resource":fixture["base"]+"/mcp","scope":"mcp"}
    values.update(extra)
    return values


def login(fixture):
    state = start_login(fixture)
    response = fixture["client"].get("/auth/callback", params={"state":state,"code":"wire-code"})
    assert response.status_code == 302
    with sqlite3.connect(fixture["database_path"]) as db:
        db.execute("UPDATE principals SET display_name_locked=1 WHERE id='user:wire-user'")


def issue_code(fixture):
    login(fixture)
    response = fixture["client"].get("/oauth/authorize",params=params(fixture))
    assert response.status_code in (302,303), response.text
    target = urlparse(response.headers["location"])
    assert target.netloc == "127.0.0.1:54321"
    return parse_qs(target.query)["code"][0]


def test_oauth_login_resume_preserves_state_resource_and_scope(rust_oidc):
    incoming = params(rust_oidc)
    response = rust_oidc["client"].get("/oauth/authorize",params=incoming)
    assert response.status_code in (302,303)
    target = parse_qs(urlparse(response.headers["location"]).query)["next"][0]
    resumed = parse_qs(urlparse(target).query)
    for name in ("state","resource","scope","client_id","redirect_uri","code_challenge"):
        assert resumed.get(name) == [incoming[name]], f"OAuth login must preserve {name}"


@pytest.mark.parametrize("unsafe", ["https://attacker.invalid/callback", "javascript://localhost/callback"])
def test_undeclared_redirects_do_not_receive_authorization_codes(rust_oidc, unsafe):
    login(rust_oidc)
    response = rust_oidc["client"].get("/oauth/authorize",params=params(rust_oidc,redirect_uri=unsafe))
    assert response.status_code == 400
    assert "location" not in response.headers


def test_invalid_pkce_never_redirects_to_an_unvalidated_destination(rust_oidc):
    response = rust_oidc["client"].get("/oauth/authorize",params=params(
        rust_oidc,redirect_uri="https://attacker.invalid/callback",code_challenge="short"))
    assert response.status_code == 400
    assert "location" not in response.headers


def test_untrusted_https_client_metadata_is_not_treated_as_a_registered_client(rust_oidc):
    login(rust_oidc)
    response = rust_oidc["client"].get("/oauth/authorize",params=params(
        rust_oidc,client_id="https://attacker.invalid/client.json"))
    assert response.status_code == 400
    assert "location" not in response.headers


def test_authorization_code_is_redeemable_exactly_once_under_concurrency(rust_oidc):
    code = issue_code(rust_oidc)
    body = {"grant_type":"authorization_code","code":code,"client_id":"cursor-local",
            "redirect_uri":REDIRECT,"code_verifier":VERIFIER,"resource":rust_oidc["base"]+"/mcp"}
    barrier = threading.Barrier(12)
    def redeem(_):
        barrier.wait(timeout=5)
        return rust_oidc["client"].post("/oauth/token",data=body)
    with ThreadPoolExecutor(max_workers=12) as pool:
        responses = list(pool.map(redeem,range(12)))
    successes = [r for r in responses if r.status_code == 200]
    assert len(successes) == 1, "concurrent replay minted multiple bearer tokens from one code"
    assert all(r.status_code == 400 and r.json()["error"] == "invalid_grant"
               for r in responses if r.status_code != 200), [
                   (r.status_code,r.text[:200]) for r in responses]
