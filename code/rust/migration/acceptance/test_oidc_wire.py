"""Real HTTP OIDC code/userinfo/session checks; no Python session monkeypatches."""
import http.server
import json
import os
import socket
import subprocess
import threading
import time
from pathlib import Path
from urllib.parse import parse_qs, urlparse

import httpx
import pytest

ROOT = Path(__file__).resolve().parents[4]


@pytest.fixture
def oidc_provider():
    calls = []
    class Handler(http.server.BaseHTTPRequestHandler):
        def respond(self, status, body):
            data = json.dumps(body).encode()
            self.send_response(status); self.send_header("Content-Type", "application/json")
            self.end_headers(); self.wfile.write(data)
        def do_GET(self):
            calls.append(("GET", self.path))
            if self.path.endswith("/.well-known/openid-configuration"):
                prefix = "/oidc" if self.path.startswith("/oidc/") else ""
                base = f"http://127.0.0.1:{self.server.server_port}{prefix}"
                self.respond(200, {"issuer":base, "authorization_endpoint":base+"/authorize",
                    "token_endpoint":base+"/token", "userinfo_endpoint":base+"/userinfo",
                    "end_session_endpoint":base+"/logout"})
            elif self.path.endswith("/userinfo") and self.headers.get("Authorization") == "Bearer wire-access-token":
                self.respond(200, {"sub":"wire-user", "nickname":"Wire User", "username":"wire-user",
                    "email":"wire@example.invalid", "phone_number":"00000000000"})
            else: self.respond(401, {"error":"invalid_token"})
        def do_POST(self):
            body = parse_qs(self.rfile.read(int(self.headers.get("Content-Length", "0"))).decode())
            calls.append(("POST", self.path, body))
            if body.get("code") == ["wire-code"] and body.get("grant_type") == ["authorization_code"] and body.get("client_id") == ["wire-client"] and body.get("client_secret") == ["wire-test-secret"]:
                self.respond(200, {"access_token":"wire-access-token", "token_type":"Bearer", "expires_in":3600})
            else: self.respond(400, {"error":"invalid_grant"})
        def log_message(self, *args): pass
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    thread = threading.Thread(target=server.serve_forever, daemon=True); thread.start()
    yield {"base":f"http://127.0.0.1:{server.server_port}", "calls":calls}
    server.shutdown(); server.server_close(); thread.join(timeout=2)


@pytest.fixture(params=["oidc", "authing"])
def rust_oidc(tmp_path, oidc_provider, request):
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0)); port = sock.getsockname()[1]
    env = {k:v for k,v in os.environ.items() if not k.startswith(("MA3_", "DASHSCOPE_", "DEEPSEEK_"))}
    base = f"http://127.0.0.1:{port}"
    env.update({"MA3_LISTEN":f"127.0.0.1:{port}", "MA3_DATABASE_URL":"sqlite:///"+str(tmp_path/"oidc.db"),
                "MA3_DISABLE_EMBEDDINGS":"1", "MA3_BOOTSTRAP_SELFHOST":"0", "MA3_DEV_AUTH":"0",
                "MA3_RATE_LIMIT_ENABLED":"0", "MA3_PUBLIC_BASE_URL":base,
                "MA3_CLIENT_DIR":str(ROOT/"code/client"), "MA3_AUTH_ADMIN_USERS":"wire-user"})
    if request.param == "oidc":
        env.update({"MA3_OIDC_ENABLED":"1", "MA3_OIDC_ISSUER":oidc_provider["base"],
                    "MA3_OIDC_CLIENT_ID":"wire-client", "MA3_OIDC_CLIENT_SECRET":"wire-test-secret"})
    else:
        env.update({"MA3_AUTHING_ENABLED":"1", "MA3_AUTHING_ISSUER":oidc_provider["base"],
                    "MA3_AUTHING_APP_ID":"wire-client", "MA3_AUTHING_APP_SECRET":"wire-test-secret"})
    log = (tmp_path/"rust-oidc.log").open("w")
    binary=Path(os.environ.get("MA3_ACCEPTANCE_BINARY",str(ROOT/"target/debug/ma3")))
    process = subprocess.Popen([str(binary), "serve"], cwd=ROOT, env=env,
                               stdout=log, stderr=subprocess.STDOUT)
    client = httpx.Client(base_url=base, follow_redirects=False, trust_env=False, timeout=5)
    for _ in range(100):
        if process.poll() is not None: raise RuntimeError(f"Rust failed startup: {tmp_path/'rust-oidc.log'}")
        try:
            if client.get("/healthz").status_code == 200: break
        except httpx.TransportError: pass
        time.sleep(.03)
    else: raise RuntimeError("Rust OIDC fixture did not start")
    yield {"client":client, "base":base, "provider":oidc_provider, "profile":request.param,
           "database_path":tmp_path/"oidc.db"}
    client.close(); process.terminate()
    try: process.wait(timeout=5)
    except subprocess.TimeoutExpired: process.kill(); process.wait(timeout=5)
    log.close()


def start_login(fixture):
    response = fixture["client"].get("/auth/login/start", params={"next":"/ui/me/"})
    assert response.status_code == 302
    target = urlparse(response.headers["location"])
    assert target.netloc == urlparse(fixture["provider"]["base"]).netloc
    if fixture["profile"] == "authing": assert target.path == "/oidc/authorize"
    params = parse_qs(target.query)
    assert params["client_id"] == ["wire-client"]
    assert params["response_type"] == ["code"]
    assert "openid" in params["scope"][0].split()
    assert params["redirect_uri"] == [fixture["base"]+"/auth/callback"]
    assert params["state"][0] == fixture["client"].cookies.get("ma3_oauth_state")
    return params["state"][0]


def test_oidc_flow_preserves_provider_identity_and_creates_a_real_browser_session(rust_oidc):
    state = start_login(rust_oidc)
    response = rust_oidc["client"].get("/auth/callback", params={"state":state,"code":"wire-code"})
    assert response.status_code == 302
    assert response.headers["location"].startswith("/ui/me/")
    assert rust_oidc["client"].cookies.get("ma3_session") == "wire-access-token"
    assert rust_oidc["client"].cookies.get("ma3_oauth_state") is None
    assert any("HttpOnly" in value for value in response.headers.get_list("set-cookie"))
    identity = rust_oidc["client"].get("/auth/whoami")
    assert identity.status_code == 200
    user = identity.json()
    assert user["principal_id"] == "user:wire-user"
    assert user["sub"] == "wire-user"
    assert user["display_name"] == "Wire User"
    assert user["email"] == "wire@example.invalid"
    assert user["phone"] == "00000000000"
    assert user["is_admin"] is True
    assert user["via"] == "authing"
    assert any(c[0] == "POST" and c[1].endswith("/token") for c in rust_oidc["provider"]["calls"])
    assert any(c[0] == "GET" and c[1].endswith("/userinfo") for c in rust_oidc["provider"]["calls"])


def test_wrong_oauth_state_is_a_400_and_never_exchanges_a_code(rust_oidc):
    start_login(rust_oidc)
    response = rust_oidc["client"].get("/auth/callback", params={"state":"wrong-state","code":"wire-code"})
    assert response.status_code == 400
    assert rust_oidc["client"].cookies.get("ma3_session") is None
    assert not any(c[0] == "POST" for c in rust_oidc["provider"]["calls"])


def test_failed_code_exchange_is_a_502_without_a_session(rust_oidc):
    state = start_login(rust_oidc)
    response = rust_oidc["client"].get("/auth/callback", params={"state":state,"code":"invalid-code"})
    assert response.status_code == 502
    assert rust_oidc["client"].cookies.get("ma3_session") is None
