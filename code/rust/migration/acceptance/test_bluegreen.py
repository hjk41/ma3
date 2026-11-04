"""Failure injection for deployment plumbing; all servers and files are fixtures."""
import json
import os
import shlex
import signal
import socket
import subprocess
import sys
import time
import urllib.error
import urllib.request
import uuid
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[4]
SCRIPT = ROOT / "deploy/rust/bluegreen.sh"


def get_identity(port):
    try:
        with urllib.request.urlopen(f"http://127.0.0.1:{port}/identity", timeout=.3) as response:
            return json.load(response)
    except (OSError, ValueError):
        return None


@pytest.fixture
def slots(tmp_path):
    identity = uuid.uuid4().hex
    with socket.socket() as a, socket.socket() as b:
        a.bind(("127.0.0.1", 0)); b.bind(("127.0.0.1", 0))
        blue, green = a.getsockname()[1], b.getsockname()[1]
    state = tmp_path / "data/bluegreen"; state.mkdir(parents=True)
    (tmp_path / "logs").mkdir()
    binary = tmp_path / "fixture-ma3"
    binary.write_text(f"#!{sys.executable}\n" + '''
import http.server,json,os
from pathlib import Path
port=int(os.environ['MA3_LISTEN'].rsplit(':',1)[1])
Path(os.environ['RUN_DIR'],'fixture-pid-'+str(port)).write_text(str(os.getpid()))
class Handler(http.server.BaseHTTPRequestHandler):
 def do_GET(self):
  code=503 if self.path=='/healthz' and os.environ.get('FIXTURE_FAIL_HEALTH')=='1' else 200
  data=json.dumps({'status':'ok','fixture':os.environ['FIXTURE_ID'],'pid':os.getpid()}).encode()
  self.send_response(code);self.send_header('Content-Type','application/json');self.end_headers();self.wfile.write(data)
 def log_message(self,*args):pass
http.server.HTTPServer(('127.0.0.1',port),Handler).serve_forever()
''')
    binary.chmod(0o700)
    upstream = tmp_path / "upstream.caddy"
    original = f"# previous production slot\nreverse_proxy 127.0.0.1:{blue}\n"
    upstream.write_text(original)
    reload_command = tmp_path / "reload-fixture"
    reload_command.write_text('#!/bin/sh\n: > "$RUN_DIR/reload-called"\nexit 17\n'); reload_command.chmod(0o700)
    env = dict(os.environ)
    env.update({"RUN_DIR":str(tmp_path), "PORT_A":str(blue), "PORT_B":str(green),
                "BINARY":str(binary), "RELEASE_ID":"fixture-green", "FIXTURE_ID":identity,
                "CADDY_UPSTREAM_FILE":str(upstream), "CADDY_RELOAD_CMD":shlex.quote(str(reload_command)),
                "HEALTH_TIMEOUT_SEC":"3", "DRAIN_SEC":"0", "MA3_LISTEN":f"127.0.0.1:{blue}"})
    old = subprocess.Popen([str(binary), "serve"], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    for _ in range(100):
        if get_identity(blue): break
        time.sleep(.02)
    else: raise RuntimeError("old fixture server did not start")
    for name, value in {"active_port":blue, "active_pid":old.pid, "active_binary":binary,
                        "active_release":"fixture-blue", "previous_binary":binary,
                        "previous_release":"fixture-previous"}.items():
        (state / name).write_text(str(value)+"\n")
    yield {"env":env,"old":old,"blue":blue,"green":green,"state":state,
           "upstream":upstream,"original":original,"reload":reload_command,"identity":identity}
    for port in [blue, green]:
        data = get_identity(port)
        if data and data.get("fixture") == identity:
            try: os.kill(data["pid"], signal.SIGTERM)
            except ProcessLookupError: pass
    if old.poll() is None: old.terminate()
    old.wait(timeout=5)


@pytest.mark.parametrize("operation", ["deploy", "rollback"])
def test_reload_failure_restores_the_previous_upstream_file_and_live_slot(slots, operation):
    result = subprocess.run(["bash", str(SCRIPT), operation], env=slots["env"],
                            capture_output=True, text=True, timeout=10)
    assert result.returncode != 0, "fixture reload is deliberately failing"
    assert (slots["state"].parents[1] / "reload-called").exists(), "test must reach the injected reload failure"
    assert slots["old"].poll() is None, "old service must keep running"
    assert get_identity(slots["blue"])["fixture"] == slots["identity"]
    assert slots["upstream"].read_text() == slots["original"], (
        "failed reload must restore the previous on-disk upstream; a restart must not route to a killed green slot")
    assert (slots["state"] / "active_port").read_text().strip() == str(slots["blue"])


def test_failed_green_health_keeps_the_existing_upstream_and_process(slots):
    slots["env"]["FIXTURE_FAIL_HEALTH"] = "1"
    slots["reload"].write_text("#!/bin/sh\nexit 0\n")
    result = subprocess.run(["bash", str(SCRIPT), "deploy"], env=slots["env"],
                            capture_output=True, text=True, timeout=10)
    assert result.returncode != 0
    assert slots["old"].poll() is None
    assert slots["upstream"].read_text() == slots["original"]
    assert (slots["state"] / "active_port").read_text().strip() == str(slots["blue"])


def test_reload_that_applied_before_error_also_restores_live_proxy(slots):
    """A reload wrapper can fail after Caddy already accepted its new config."""
    run_dir = slots["state"].parents[1]
    live = run_dir / "live-upstream"
    live.write_text(slots["original"])
    slots["reload"].write_text(
        '#!/bin/sh\ncp "$CADDY_UPSTREAM_FILE" "$RUN_DIR/live-upstream"\n'
        'if [ ! -e "$RUN_DIR/first-reload-applied" ]; then\n'
        '  : > "$RUN_DIR/first-reload-applied"\n  exit 17\nfi\nexit 0\n'
    )
    result = subprocess.run(["bash", str(SCRIPT), "deploy"], env=slots["env"],
                            capture_output=True, text=True, timeout=10)
    assert result.returncode != 0
    assert (run_dir / "first-reload-applied").exists()
    assert slots["old"].poll() is None
    assert slots["upstream"].read_text() == slots["original"]
    assert live.read_text() == slots["original"], "restoring a file alone does not restore the live reverse proxy"


def test_public_smoke_runs_after_switch_and_before_old_process_stops(slots):
    run_dir = slots["state"].parents[1]
    slots["reload"].write_text('#!/bin/sh\ncp "$CADDY_UPSTREAM_FILE" "$RUN_DIR/live-upstream"\nexit 0\n')
    gate = run_dir / "public-gate.py"
    gate.write_text(
        "from pathlib import Path\nimport os\n"
        f"p=Path({str(run_dir)!r})\n"
        f"assert '127.0.0.1:{slots['green']}' in (p/'live-upstream').read_text()\n"
        f"os.kill({slots['old'].pid},0)\n"
        "(p/'public-smoke-ran').write_text('ok')\n"
    )
    slots["env"].update({"PUBLIC_SMOKE_CMD": shlex.join([sys.executable, str(gate)]),
                          "COVERAGE_CHECK_CMD":"true", "MCP_SMOKE_CMD":"true"})
    result = subprocess.run(["bash", str(SCRIPT), "deploy"], env=slots["env"],
                            capture_output=True, text=True, timeout=10)
    assert result.returncode == 0, result.stderr
    assert (run_dir / "public-smoke-ran").exists()
    assert (slots["state"] / "active_port").read_text().strip() == str(slots["green"])


def test_public_smoke_failure_restores_live_proxy_and_old_state(slots):
    run_dir = slots["state"].parents[1]
    (run_dir / "live-upstream").write_text(slots["original"])
    slots["reload"].write_text('#!/bin/sh\ncp "$CADDY_UPSTREAM_FILE" "$RUN_DIR/live-upstream"\nexit 0\n')
    gate = run_dir / "public-gate.py"
    gate.write_text(
        "from pathlib import Path\n"
        f"p=Path({str(run_dir)!r})\n"
        f"assert '127.0.0.1:{slots['green']}' in (p/'live-upstream').read_text()\n"
        "(p/'public-smoke-reached-green').write_text('ok')\nraise SystemExit(23)\n"
    )
    slots["env"].update({"PUBLIC_SMOKE_CMD":shlex.join([sys.executable,str(gate)]),
                          "COVERAGE_CHECK_CMD":"true", "MCP_SMOKE_CMD":"true"})
    result = subprocess.run(["bash", str(SCRIPT), "deploy"], env=slots["env"],
                            capture_output=True, text=True, timeout=10)
    assert result.returncode != 0
    assert (run_dir / "public-smoke-reached-green").exists(), "public smoke must inspect the switched route"
    assert slots["old"].poll() is None
    assert (run_dir / "live-upstream").read_text() == slots["original"]
    assert slots["upstream"].read_text() == slots["original"]
    assert (slots["state"] / "active_port").read_text().strip() == str(slots["blue"])


def test_stale_pid_file_never_terminates_an_unrelated_process(slots):
    decoy = subprocess.Popen([sys.executable,"-c","import time; time.sleep(30)"],
                             stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
    try:
        (slots["state"] / "active_pid").write_text(str(decoy.pid))
        slots["reload"].write_text('#!/bin/sh\nexit 0\n')
        slots["env"].update({"COVERAGE_CHECK_CMD":"true","MCP_SMOKE_CMD":"true","PUBLIC_SMOKE_CMD":"true"})
        subprocess.run(["bash",str(SCRIPT),"deploy"],env=slots["env"],
                       capture_output=True,text=True,timeout=10)
        time.sleep(.05)
        assert decoy.poll() is None, "a stale/reused PID must not cause an unrelated process to be killed"
    finally:
        if decoy.poll() is None: decoy.terminate()
        decoy.wait(timeout=5)
