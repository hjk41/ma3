"""First-login/display-name invariants through a real mocked OIDC wire flow."""
import sqlite3
from urllib.parse import parse_qs,urlparse

from test_oidc_wire import oidc_provider,rust_oidc,start_login


def authenticate(fixture):
    state=start_login(fixture)
    response=fixture['client'].get('/auth/callback',params={'state':state,'code':'wire-code'})
    assert response.status_code==302
    return response


def test_new_oidc_identity_is_sent_to_one_time_display_name_setup(rust_oidc):
    response=authenticate(rust_oidc)
    assert response.headers['location'].startswith('/ui/me/setup/?next=')
    for path in ['/ui/me/','/ui/keys/']:
        response=rust_oidc['client'].get(path)
        assert response.status_code==302
        assert response.headers['location'].startswith('/ui/me/setup/')
    response=rust_oidc['client'].get('/api/keys')
    assert response.status_code==403
    assert 'setup' in response.json()['detail'].lower()


def test_display_name_is_once_only_and_survives_provider_nickname_cache(rust_oidc):
    authenticate(rust_oidc)
    response=rust_oidc['client'].post('/ui/me/setup/',data={'display_name':'Chosen Wire Name','next':'/ui/me/'},
                                     headers={'Origin':rust_oidc['base']})
    assert response.status_code==303,response.text
    assert response.headers['location']=='/ui/me/'
    with sqlite3.connect(rust_oidc['database_path']) as db:
        assert db.execute("SELECT display_name,display_name_locked FROM principals WHERE id='user:wire-user'").fetchone()==('Chosen Wire Name',1)
    response=rust_oidc['client'].get('/auth/whoami')
    assert response.status_code==200
    assert response.json()['display_name']=='Chosen Wire Name'
    for path in ['/ui/me/setup/','/ui/me/settings/']:
        response=rust_oidc['client'].post(path,data={'display_name':'Changed Again','next':'/ui/me/'},
                                         headers={'Origin':rust_oidc['base']})
        assert response.status_code==400
    with sqlite3.connect(rust_oidc['database_path']) as db:
        assert db.execute("SELECT display_name FROM principals WHERE id='user:wire-user'").fetchone()[0]=='Chosen Wire Name'


def test_display_name_uniqueness_is_case_insensitive_without_locking_failed_attempt(rust_oidc):
    authenticate(rust_oidc)
    with sqlite3.connect(rust_oidc['database_path']) as db:
        db.execute("INSERT INTO principals(id,kind,display_name,sso_user,display_name_locked,plan_code,created_at) VALUES ('user:other-wire','user','Existing Wire Name','other-wire',1,'free','2026-11-04T00:00:00Z')")
        db.commit()
    response=rust_oidc['client'].post('/ui/me/setup/',data={'display_name':'existing wire name','next':'/ui/me/'},
                                     headers={'Origin':rust_oidc['base']})
    assert response.status_code==303
    assert parse_qs(urlparse(response.headers['location']).query).get('error')
    with sqlite3.connect(rust_oidc['database_path']) as db:
        assert db.execute("SELECT display_name_locked FROM principals WHERE id='user:wire-user'").fetchone()[0]==0
