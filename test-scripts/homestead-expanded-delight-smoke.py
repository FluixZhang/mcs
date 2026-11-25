"""Read-only Homestead API smoke. Only login/logout issue POST; no sync or plan."""
import argparse
import http.client
import json
import re
import socket
import ssl
from pathlib import Path
from urllib.parse import quote, urlencode

HOST = 'mc.kczhang.x'
BASE = '/api/instances/homestead-2-0-1-07c545c50f774eb76167d36c/mods'
FILE = 'expandeddelight-0.3.2.jar'
PROJECTS = {'curseforge': '620770', 'modrinth': 'e9V6wFcR'}
CTX = ssl.create_default_context(cafile='/data/srv/nginx/cert/1286-kczhang.x.crt')
CTX.verify_flags |= ssl.VERIFY_X509_PARTIAL_CHAIN


class LocalTLS(http.client.HTTPSConnection):
    def connect(self):
        self.sock = CTX.wrap_socket(socket.create_connection(('127.0.0.1', 443), 60), server_hostname=HOST)


def check(ok, message):
    if not ok:
        raise SystemExit(message)


def credentials():
    raw = Path('/data/srv/mcs/.local-admin-initial').read_text()
    try:
        fields = json.loads(raw)
    except ValueError:
        fields = {k.lower(): v.strip().strip('\"\'') for k, v in re.findall(r'(?im)^\s*([\w.-]+)\s*[:=]\s*(.+)$', raw)}
    def lookup(*suffix):
        return next((v for k, v in fields.items() if k.lower().endswith(suffix)), None)
    creds = dict(username=lookup('user', 'username', '用户名', '账号'), password=lookup('password', '密码'))
    check(all(creds.values()), 'Unsupported credentials format; nothing sent')
    return creds


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--require-provider', choices=PROJECTS, action='append', default=[], help='require a displayed association and readable local description for this provider')
    parser.add_argument('--require-catalog-project', choices=PROJECTS, help='require this project-only match without claiming an exact release')
    args = parser.parse_args()
    session = None

    def request(path, payload=None, allow404=False):
        nonlocal session
        headers = {'Origin': 'https://' + HOST, 'X-MCS-Request': '1', 'Content-Type': 'application/json'}
        if session:
            headers['Cookie'] = session
        check(payload is None or path in ('/api/auth/login', '/api/auth/logout'), 'Write disallowed')
        c = LocalTLS(HOST, timeout=60)
        try:
            c.request('GET' if payload is None else 'POST', path, None if payload is None else json.dumps(payload), headers)
            r = c.getresponse()
            body = r.read()
            if allow404 and r.status == 404:
                return None
            check(200 <= r.status < 300, f'{path}: HTTP {r.status}')
            if path == '/api/auth/login':
                session = (r.getheader('Set-Cookie') or '').partition(';')[0]
                check(session, 'Missing login cookie')
            return json.loads(body) if body and payload is None else None
        finally:
            c.close()

    request('/api/auth/login', credentials())
    try:
        inventory = request(BASE)
        rows = [m for m in inventory['mods'] if m['file'] == FILE]
        check(len(rows) == 1 and rows[0]['mod_id'] == 'expandeddelight', 'Target missing or ambiguous')
        mod = rows[0]
        print('inventory:', inventory['counts'], inventory['mc_version'], inventory['loader'])
        print('local:', FILE, mod['version'], 'enabled:', mod['enabled'], 'preferred_provider:', mod['preferred_provider'])
        for key in ('platforms', 'upgrade_projects'):
            print(key, [{k: a.get(k) for k in ('provider', 'project_id', 'file_id', 'version_id')} for a in mod[key]])
        catalog = [(p.get('provider'), str(p.get('project_id'))) for p in mod.get('catalog_projects', [])]
        print('catalog_projects:', catalog)
        if args.require_catalog_project:
            source = args.require_catalog_project
            check((source, PROJECTS[source]) in catalog, source + ': project-only match missing')
            check(not mod.get('verified_modrinth_release') and not mod['upgrade_projects'], 'Project-only match unexpectedly promoted to an exact release')
        problems = []
        for provider, project in PROJECTS.items():
            associated = any(p['provider'] == provider and str(p['project_id']) == project for p in mod['platforms']) or (provider, project) in catalog
            desc = request(f'{BASE}/{FILE}/description?provider={provider}', allow404=True)
            fmt = 'html' if provider == 'curseforge' else 'markdown'
            valid = desc and desc.get('format') == fmt and (desc.get('body') or '').strip()
            print(provider, 'local description:', '404' if desc is None else (desc.get('format'), len(desc.get('body') or '')))
            if (associated or desc is not None or provider in args.require_provider) and not (associated and valid):
                problems.append(provider + ': missing/mismatched local association or description')
            root = f'/api/catalog/mods/{provider}/{project}'
            detail = request(root)
            check(detail.get('name') == 'Expanded Delight' and (detail.get('description') or '').strip(), provider + ': wrong/empty catalog project')
            filters = urlencode(dict(game_version=inventory['mc_version'], loader=inventory['loader'], limit=16, offset=0))
            listing = request(root + '/versions?' + filters)
            releases = listing['versions']
            check(str(listing['project_id']) == project and releases, provider + ': no compatible versions')
            vid = releases[0]['version_id']
            version = request(root + '/versions/' + quote(vid, safe=''))
            check(version['version_id'] == vid and inventory['mc_version'] in version['game_versions'] and inventory['loader'].lower() in [s.lower() for s in version['loaders']], provider + ': incompatible version detail')
            print(provider, project, 'catalog description:', detail['description_format'], len(detail['description']), 'versions on page:', len(releases), 'first:', vid, version.get('name'))
        check(not problems, '; '.join(problems))
    finally:
        request('/api/auth/logout', {})


if __name__ == '__main__':
    main()
