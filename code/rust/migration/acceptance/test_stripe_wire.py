"""Actual Rust HTTP -> mock Stripe HTTP and signed webhook lifecycle contracts."""
import concurrent.futures
import hashlib
import hmac
import http.server
import json
import os
import socket
import sqlite3
import subprocess
import threading
import time
import uuid
from pathlib import Path
from urllib.parse import parse_qs

import httpx
import pytest

ROOT = Path(__file__).resolve().parents[4]
SECRET = 'whsec_supervisor_synthetic'


@pytest.fixture
def webhook_secret(request):
    return getattr(request, 'param', SECRET)


@pytest.fixture(params=['sqlite', 'postgres'])
def stripe_wire(tmp_path, request, webhook_secret):
    calls = []

    class Handler(http.server.BaseHTTPRequestHandler):
        def do_POST(self):
            form = parse_qs(self.rfile.read(int(self.headers['content-length'])).decode())
            calls.append({'path': self.path, 'form': form, 'authorization': self.headers.get('authorization')})
            values = {'/v1/customers': {'id': 'cus_supervisor'},
                      '/v1/checkout/sessions': {'id': 'cs_supervisor', 'url': 'https://checkout.example.invalid/session'},
                      '/v1/billing_portal/sessions': {'url': 'https://billing.example.invalid/portal'}}
            body = json.dumps(values.get(self.path, {'error': 'unexpected path'})).encode()
            self.send_response(200 if self.path in values else 404)
            self.send_header('content-type', 'application/json')
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, *_args):
            pass

    provider = http.server.ThreadingHTTPServer(('127.0.0.1', 0), Handler)
    thread = threading.Thread(target=provider.serve_forever, daemon=True)
    thread.start()
    pg_admin = None
    if request.param == 'postgres':
        import psycopg
        from psycopg import sql
        database = 'ma3_stripe_' + uuid.uuid4().hex
        pg_admin = psycopg.connect('postgresql://ma3_contract@127.0.0.1:15439/ma3_contract', autocommit=True)
        pg_admin.execute(sql.SQL('CREATE DATABASE {}').format(sql.Identifier(database)))
        database_url = 'postgresql://ma3_contract@127.0.0.1:15439/' + database
    else:
        database_url = 'sqlite:///' + str(tmp_path / 'stripe.db')

    def query(statement, parameters=(), *, one=True):
        if request.param == 'postgres':
            import psycopg
            connection = psycopg.connect(database_url)
            statement = statement.replace('?', '%s')
        else:
            connection = sqlite3.connect(tmp_path / 'stripe.db')
        try:
            result = connection.execute(statement, parameters)
            row = result.fetchone() if result.description and one else None
            connection.commit()
            return row
        finally:
            connection.close()

    with socket.socket() as sock:
        sock.bind(('127.0.0.1', 0))
        port = sock.getsockname()[1]
    base = f'http://127.0.0.1:{port}'
    env = {k: v for k, v in os.environ.items() if not k.startswith(('MA3_', 'DASHSCOPE_', 'DEEPSEEK_'))}
    env.update({'MA3_LISTEN': f'127.0.0.1:{port}', 'MA3_DATABASE_URL': database_url,
                'MA3_DISABLE_EMBEDDINGS': '1', 'MA3_BOOTSTRAP_SELFHOST': '0', 'MA3_DEV_AUTH': '0',
                'MA3_LOCAL_AUTH': '1', 'MA3_LOCAL_AUTH_OPEN_REGISTRATION': '1', 'MA3_RATE_LIMIT_ENABLED': '0',
                'MA3_API_KEY_ENCRYPTION_SECRET': 'supervisor-stripe-fixture-only', 'MA3_PUBLIC_BASE_URL': base,
                'MA3_BILLING_PROVIDER': 'stripe', 'MA3_STRIPE_SECRET_KEY': 'sk_test_supervisor_fake',
                'MA3_STRIPE_WEBHOOK_SECRET': webhook_secret, 'MA3_STRIPE_PRICE_PRO': 'price_supervisor_pro',
                'MA3_STRIPE_PRICE_TEAM': 'price_supervisor_team',
                'MA3_STRIPE_API_BASE_URL': f'http://127.0.0.1:{provider.server_port}/v1',
                'MA3_CLIENT_DIR': str(ROOT / 'code/client')})
    binary = Path(os.environ.get('MA3_ACCEPTANCE_BINARY', str(ROOT / 'target/debug/ma3')))
    log = (tmp_path / 'rust-stripe.log').open('w')
    process = subprocess.Popen([str(binary), 'serve'], env=env, cwd=ROOT, stdout=log, stderr=log)
    client = httpx.Client(base_url=base, trust_env=False, follow_redirects=False, timeout=10)
    try:
        for _ in range(100):
            try:
                if client.get('/healthz').status_code == 200:
                    break
            except httpx.TransportError:
                pass
            assert process.poll() is None, 'inspect rust-stripe.log'
            time.sleep(.03)
        else:
            raise RuntimeError('Rust fixture startup timed out')
        registration = client.post('/api/auth/register', json={
            'username': 'stripeqa', 'password': 'supervisor-password-123', 'display_name': 'Stripe QA',
            'api_key': {'label': 'fixture'}})
        assert registration.status_code == 201, registration.text
        login = client.post('/auth/login', data={'username': 'stripeqa', 'password': 'supervisor-password-123'})
        assert login.status_code in (302, 303) and client.cookies.get('ma3_session')
        account = query('SELECT billing_account_id FROM api_keys WHERE principal_id=? LIMIT 1', ('user:local:stripeqa',))[0]
        yield {'client': client, 'base': base, 'calls': calls, 'query': query, 'account': account}
    finally:
        client.close()
        process.terminate()
        try:
            process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait(timeout=5)
        log.close()
        provider.shutdown()
        provider.server_close()
        thread.join(timeout=2)
        if pg_admin:
            from psycopg import sql
            pg_admin.execute(sql.SQL('DROP DATABASE {} WITH (FORCE)').format(sql.Identifier(database)))
            pg_admin.close()


def event(event_id, event_type, obj):
    return {'id': event_id, 'type': event_type, 'data': {'object': obj}}


def deliver(fixture, value, *, timestamp=None, secret=SECRET):
    body = json.dumps(value, separators=(',', ':')).encode()
    timestamp = int(time.time()) if timestamp is None else timestamp
    signature = hmac.new(secret.encode(), str(timestamp).encode() + b'.' + body, hashlib.sha256).hexdigest()
    return fixture['client'].post('/webhooks/stripe', content=body, headers={
        'content-type': 'application/json', 'stripe-signature': f't={timestamp},v1={signature}'})


def checkout(fixture, event_id='evt_checkout'):
    return event(event_id, 'checkout.session.completed', {
        'metadata': {'billing_account_id': fixture['account'], 'plan_code': 'pro'},
        'client_reference_id': fixture['account'], 'customer': 'cus_supervisor', 'subscription': 'sub_supervisor'})


def state(fixture):
    return fixture['query']('SELECT plan_code,status,provider_customer_id,provider_subscription_id FROM billing_accounts WHERE id=?',
                            (fixture['account'],))


def test_checkout_uses_real_http_price_metadata_and_origin_guard_without_granting_plan(stripe_wire):
    f = stripe_wire
    assert f['client'].get('/ui/billing/?checkout=success').status_code == 200
    assert state(f)[0] == 'free'
    bad = f['client'].post('/ui/billing/upgrade', headers={'origin': 'https://evil.example.invalid'}, data={'plan_code': 'pro'})
    assert bad.status_code == 403 and not f['calls']
    response = f['client'].post('/ui/billing/upgrade', headers={'origin': f['base']}, data={'plan_code': 'pro'})
    assert response.status_code in (302, 303), response.text
    assert response.headers['location'] == 'https://checkout.example.invalid/session'
    call = next(c for c in f['calls'] if c['path'] == '/v1/checkout/sessions')
    form = call['form']
    assert form['mode'] == ['subscription']
    assert form['client_reference_id'] == [f['account']]
    assert form['metadata[billing_account_id]'] == [f['account']]
    assert form['metadata[plan_code]'] == ['pro']
    assert form['line_items[0][price]'] == ['price_supervisor_pro']
    assert form['line_items[0][quantity]'] == ['1']
    assert form['success_url'] == [f['base'] + '/ui/billing/?checkout=success']
    assert form['cancel_url'] == [f['base'] + '/ui/billing/?checkout=cancel']
    assert call['authorization'] and state(f)[0] == 'free'


def test_signed_webhook_plan_invoice_cancel_and_late_event_lifecycle(stripe_wire):
    f = stripe_wire
    response = deliver(f, checkout(f))
    assert response.status_code == 200, response.text
    assert state(f) == ('pro', 'active', 'cus_supervisor', 'sub_supervisor')
    altered_duplicate = checkout(f)
    altered_duplicate['data']['object']['metadata']['plan_code'] = 'team'
    assert deliver(f, altered_duplicate).status_code == 200
    assert state(f)[0] == 'pro', 'duplicate IDs must not apply a second plan mutation'
    assert deliver(f, event('evt_failed', 'invoice.payment_failed', {'subscription': 'sub_supervisor'})).status_code == 200
    assert state(f)[1] == 'past_due'
    assert deliver(f, event('evt_paid', 'invoice.paid', {'subscription': 'sub_supervisor'})).status_code == 200
    assert state(f)[1] == 'active'
    assert deliver(f, event('evt_cancel', 'customer.subscription.deleted', {'id': 'sub_supervisor'})).status_code == 200
    assert state(f) == ('free', 'active', 'cus_supervisor', None)
    assert deliver(f, event('evt_late', 'invoice.payment_failed', {'subscription': 'sub_supervisor'})).status_code == 200
    assert state(f)[1] == 'active'
    assert f['query']("SELECT COUNT(*) FROM billing_events WHERE provider='stripe'")[0] == 5


def test_missing_bad_and_stale_signatures_never_change_billing(stripe_wire):
    f = stripe_wire
    assert deliver(f, checkout(f), timestamp=int(time.time())-301).status_code == 400
    assert deliver(f, checkout(f), secret='wrong-secret').status_code == 400
    assert f['client'].post('/webhooks/stripe', json=checkout(f)).status_code == 400
    assert state(f)[0] == 'free'
    assert f['query']("SELECT COUNT(*) FROM billing_events WHERE provider='stripe'")[0] == 0


@pytest.mark.parametrize('webhook_secret', [''], indirect=True)
def test_unconfigured_webhook_secret_fails_closed(stripe_wire):
    response = deliver(stripe_wire, checkout(stripe_wire))
    assert response.status_code == 503, response.text
    assert state(stripe_wire)[0] == 'free'


def test_concurrent_duplicate_delivery_is_one_durable_event(stripe_wire):
    f = stripe_wire
    with concurrent.futures.ThreadPoolExecutor(max_workers=8) as pool:
        responses = list(pool.map(lambda _: deliver(f, checkout(f)), range(12)))
    assert all(r.status_code == 200 for r in responses), [(r.status_code, r.text) for r in responses]
    assert f['query']("SELECT COUNT(*) FROM billing_events WHERE provider='stripe'")[0] == 1
    assert state(f)[0] == 'pro'


def test_portal_requires_linked_customer_then_calls_real_http(stripe_wire):
    f = stripe_wire
    response = f['client'].get('/ui/billing/portal')
    assert response.status_code == 400 and not f['calls']
    assert deliver(f, checkout(f)).status_code == 200
    response = f['client'].get('/ui/billing/portal')
    assert response.status_code in (302, 303) and response.headers['location'] == 'https://billing.example.invalid/portal'
    call = next(c for c in f['calls'] if c['path'] == '/v1/billing_portal/sessions')
    assert call['form']['customer'] == ['cus_supervisor']
    assert call['form']['return_url'] == [f['base'] + '/ui/billing/']
