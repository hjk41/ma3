"""Local-auth must resume an actual MCP authorization request after login/signup."""
import base64
import hashlib
from html.parser import HTMLParser
from urllib.parse import parse_qs, urlparse

from test_stripe_wire import stripe_wire, webhook_secret


class Inputs(HTMLParser):
    def __init__(self, html):
        super().__init__()
        self.values = {}
        self.feed(html)

    def handle_starttag(self, tag, attributes):
        row = dict(attributes)
        if tag == 'input' and row.get('name'):
            self.values[row['name']] = row.get('value', '')


def authorization(fixture):
    verifier = 'supervisor-local-oauth-verifier-' + 'a'*45
    challenge = base64.urlsafe_b64encode(hashlib.sha256(verifier.encode()).digest()).rstrip(b'=').decode()
    values = {'response_type': 'code', 'client_id': 'cursor-local',
              'redirect_uri': 'http://127.0.0.1:54321/callback', 'code_challenge': challenge,
              'code_challenge_method': 'S256', 'state': 'local-login-state-must-survive',
              'resource': fixture['base'] + '/mcp', 'scope': 'mcp'}
    fixture['client'].cookies.clear()
    response = fixture['client'].get('/oauth/authorize', params=values)
    assert response.status_code in (302, 303), response.text
    login_url = response.headers['location']
    next_path = parse_qs(urlparse(login_url).query)['next'][0]
    for key, value in values.items():
        assert parse_qs(urlparse(next_path).query)[key] == [value]
    return login_url, next_path


def assert_resumed(fixture, next_path):
    response = fixture['client'].get(next_path)
    assert response.status_code in (302, 303), response.text
    destination = urlparse(response.headers['location'])
    assert destination.netloc == '127.0.0.1:54321'
    query = parse_qs(destination.query)
    assert query['state'] == ['local-login-state-must-survive']
    assert query['code'][0]


def test_local_login_preserves_oauth_next_in_real_form_and_english_locale(stripe_wire):
    fixture = stripe_wire
    login_url, next_path = authorization(fixture)
    fixture['client'].cookies.set('ma3_locale', 'en-US')
    page = fixture['client'].get(login_url)
    assert page.status_code == 200
    assert '<html lang="en-US">' in page.text
    form = Inputs(page.text).values
    assert form.get('next') == next_path, 'local login must retain the authorization request in the submitted form'
    response = fixture['client'].post('/auth/login', data=dict(form, username='stripeqa', password='supervisor-password-123'))
    assert response.status_code in (302, 303)
    assert response.headers['location'] == next_path
    assert_resumed(fixture, next_path)


def test_local_signup_preserves_the_authorization_return_path(stripe_wire):
    fixture = stripe_wire
    _, next_path = authorization(fixture)
    page = fixture['client'].get('/auth/register', params={'next': next_path, 'lang': 'en-US'})
    assert page.status_code == 200
    assert '<html lang="en-US">' in page.text
    form = Inputs(page.text).values
    assert form.get('next') == next_path
    response = fixture['client'].post('/auth/register', data=dict(
        form, username='newlocalqa', display_name='New Local QA', password='supervisor-password-123',
        password_confirm='supervisor-password-123'))
    assert response.status_code in (302, 303), response.text
    assert response.headers['location'] == next_path
    assert_resumed(fixture, next_path)


def test_local_login_rejects_an_external_return_destination(stripe_wire):
    fixture = stripe_wire
    for unsafe in ['https://evil.example.invalid/callback', '//evil.example.invalid/callback']:
        fixture['client'].cookies.clear()
        response = fixture['client'].post('/auth/login', data={
            'username': 'stripeqa', 'password': 'supervisor-password-123', 'next': unsafe})
        assert response.status_code in (302, 303)
        target = response.headers['location']
        assert target.startswith('/') and not target.startswith('//'), target
