"""Supervisor's actual wrapper/download/sync check against an owned Rust server."""
import hashlib
import json
import os
import platform
import shutil
import socket
import subprocess
import time
from pathlib import Path

import httpx

ROOT = Path(__file__).resolve().parents[4]


def main():
    run = Path(os.environ.get('MA3_ACCEPTANCE_RUN_DIR', str(ROOT / '.tools/acceptance/client-bootstrap-supervisor')))
    run.mkdir(exist_ok=False)
    assets = run / 'assets'
    shutil.copytree(ROOT / 'code/client', assets)
    artifact_root = ROOT / 'code/rust/dist'
    target = {'arm64': 'aarch64', 'x86_64': 'x86_64'}[platform.machine()] + '-apple-darwin'
    artifact = artifact_root / target / 'ma3'
    expected_binary = hashlib.sha256(artifact.read_bytes()).hexdigest()
    with socket.socket() as sock:
        sock.bind(('127.0.0.1', 0))
        port = sock.getsockname()[1]
    base = f'http://127.0.0.1:{port}'
    env = {k: v for k, v in os.environ.items()
           if not k.startswith(('MA3_', 'DASHSCOPE_', 'DEEPSEEK_'))}
    env.update({'MA3_LISTEN': f'127.0.0.1:{port}', 'MA3_DATABASE_URL': 'sqlite:///' + str(run / 'server.db'),
                'MA3_DISABLE_EMBEDDINGS': '1', 'MA3_BOOTSTRAP_SELFHOST': '0', 'MA3_RATE_LIMIT_ENABLED': '0',
                'MA3_CLIENT_DIR': str(assets), 'MA3_RUST_DIST_DIR': str(artifact_root)})
    binary = Path(os.environ.get('MA3_ACCEPTANCE_BINARY', str(ROOT / 'target/debug/ma3')))
    with (run / 'server.log').open('w') as log:
        server = subprocess.Popen([str(binary), 'serve'], env=env, cwd=ROOT, stdout=log, stderr=log)
        try:
            with httpx.Client(base_url=base, trust_env=False, timeout=5) as client:
                for _ in range(100):
                    try:
                        if client.get('/healthz').status_code == 200:
                            break
                    except httpx.TransportError:
                        pass
                    assert server.poll() is None
                    time.sleep(.03)
                else:
                    raise RuntimeError('owned Rust server not ready')
                mismatches = []
                manifest = client.get('/client/manifest.json').raise_for_status().json()
                for row in manifest['files']:
                    actual = hashlib.sha256(client.get(row['url']).raise_for_status().content).hexdigest()
                    if actual != row['sha256']:
                        mismatches.append(row['path'])
                assert not mismatches, mismatches
                install = run / 'agent'
                config = run / 'client.env'
                config.write_text(f'MA3_BASE_URL={base}\nMA3_CLIENT_INSTALL_DIR={install}\n'
                                  f'MA3_CLIENT_STATE={install}/ma3-client.json\nMA3_BIN_DIR={install}/bin\n'
                                  f'MA3_LIB_DIR={install}/lib\n')
                child = dict(env, MA3_CLIENT_CONFIG=str(config), MA3_HOOK_STATE_DIR=str(run / 'hook-state'),
                             MA3_HOOK_LOG=str(run / 'hooks.jsonl'))
                wrapper = assets / 'scripts/sync_ma3_client.sh'

                def call(command, expected):
                    result = subprocess.run(['bash', str(wrapper), command], env=child, cwd=ROOT,
                                            text=True, capture_output=True, timeout=30)
                    assert result.returncode == expected, (command, result.returncode, result.stderr)
                    return result.stdout

                call('sync', 0)
                installed_binary = hashlib.sha256((install / 'bin/ma3-client').read_bytes()).hexdigest()
                assert installed_binary == expected_binary
                call('check', 0)
                skill = assets / 'skills/ma3/SKILL.md'
                with skill.open('a') as changed:
                    changed.write('\nSupervisor isolated changed-content probe.\n')
                call('check', 2)
                call('sync', 0)
                call('check', 0)
                gate = subprocess.run(['bash', str(wrapper), 'gate'], env=child, cwd=ROOT,
                                      input=json.dumps({'hook_event_name': 'beforeShellExecution',
                                                        'session_id': 'supervisor-owned', 'command': 'touch fixture'}),
                                      text=True, capture_output=True, timeout=5)
                assert gate.returncode == 0 and json.loads(gate.stdout)['permission'] == 'deny'
                result = {'manifest_files': len(manifest['files']), 'manifest_sha_mismatches': mismatches,
                          'target': target, 'artifact_sha256': installed_binary,
                          'check_exit_codes': [0, 2, 0], 'actual_download': True, 'gate_deny_once': True,
                          'server_binary_sha256': hashlib.sha256(binary.read_bytes()).hexdigest()}
                (run / 'result.json').write_text(json.dumps(result, indent=2) + '\n')
                print(json.dumps(result))
        finally:
            server.terminate()
            try:
                server.wait(timeout=5)
            except subprocess.TimeoutExpired:
                server.kill()
                server.wait(timeout=5)


if __name__ == '__main__':
    main()
