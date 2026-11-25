"""Read-only Homestead client batch smoke, on the MCS host. Never applies a plan.

Default: require a successful preview. --expect-blocked: reproduce the original
incomplete-dependencies conflict. A missing/stale report is not a pass. This
smoke does not refresh it: use an already-published report for the new build.
"""
import argparse
from collections import Counter
import http.client
import json
from pathlib import Path
import re
import socket
import ssl

HOST = 'mc.kczhang.x'
BASE = '/api/instances/homestead-2-0-1-07c545c50f774eb76167d36c/mods'
REPORT = BASE + '/diagnostics'
PREVIEW = BASE + '/disable-clients/preview'
LOGIN, LOGOUT = '/api/auth/login', '/api/auth/logout'


def require(ok, message):
    if not ok:
        raise SystemExit(message)


def credentials():
    raw = Path('/data/srv/mcs/.local-admin-initial').read_text()
    try:
        fields = json.loads(raw)
    except ValueError:
        fields = dict(re.findall(r'(?im)^\s*([\w.-]+)\s*[:=]\s*(.+)$', raw))
    def lookup(*suffix):
        return next((v.strip().strip('\"\'') for k, v in fields.items() if k.lower().endswith(suffix)), None)
    data = dict(username=lookup('username', 'user', '用户名', '账号'), password=lookup('password', '密码'))
    require(all(data.values()), 'Unsupported local credential format')
    return data


class Session:
    def __init__(self):
        self.cookie = ''
        self.ctx = ssl.create_default_context(cafile='/data/srv/nginx/cert/1286-kczhang.x.crt')
        self.ctx.verify_flags |= ssl.VERIFY_X509_PARTIAL_CHAIN

    def request(self, path, payload=None):
        method = 'GET' if payload is None else 'POST'
        require(path in ({BASE, REPORT, PREVIEW} if method == 'GET' else {LOGIN, LOGOUT}), 'Route disallowed')
        conn = http.client.HTTPSConnection(HOST, timeout=90, context=self.ctx)
        try:
            conn.sock = self.ctx.wrap_socket(socket.create_connection(('127.0.0.1', 443), 90), server_hostname=HOST)
            conn.request(method, path, json.dumps(payload) if payload is not None else None, {
                'Origin': 'https://' + HOST, 'X-MCS-Request': '1', 'Content-Type': 'application/json', 'Cookie': self.cookie})
            res = conn.getresponse()
            if path == LOGIN:
                self.cookie = (res.getheader('Set-Cookie') or '').partition(';')[0]
                require(self.cookie and res.status == 200, 'Login failed')
            data = res.read()
            if path != PREVIEW:
                require(200 <= res.status < 300, f'{path}: HTTP {res.status}')
            return res.status, json.loads(data) if method == 'GET' else None
        finally:
            conn.close()


def smoke(s, expect_blocked):
    report = s.request(REPORT)[1]['report']
    require(report, 'No published diagnosis; no task started')
    inv = s.request(BASE)[1]
    require(not inv['syncing_mod_info'] and inv['counts']['pending'] == 0, 'Inventory not settled')
    enabled = {m['file'] for m in inv['mods'] if m['enabled'] and not m['is_bridge']}
    roots = {m['file'] for m in inv['mods'] if m['file'] in enabled and m['verified_client_only']}
    rows = report['mods']
    require(roots and roots == {m['file'] for m in rows if m['enabled'] and not m['is_bridge'] and m['environment'] == 'client'}, 'Inventory/report root mismatch')
    graph = {r['file']: r['dependencies'] for r in report['disable_graph']}
    incomplete = [m for m in rows if m['enabled'] and not m['metadata_assessment']['platform']['dependencies_complete']]
    print('report:', report['operation_id'], 'revision:', report['revision'], 'graph schema:', report['graph_schema'])
    print('inventory:', inv['counts'], 'explicit roots:', len(roots), 'auto candidates:', len(report['candidates']))
    print('platform_dependencies_complete:', report['platform_dependencies_complete'], 'incomplete by verified provider:',
          dict(Counter(','.join(m['metadata_assessment']['platform']['verified_providers']) or 'none' for m in incomplete)))
    # This is a lower bound over published, known required edges, not a claim
    # that a missing dependency list is empty or that the plan is safe to apply.
    closure = set(roots)
    while True:
        more = {file for file, deps in graph.items() if any(d['providers'] and set(d['providers']) <= closure and not d.get('uncertain_providers') for d in deps)} - closure
        if not more:
            break
        closure.update(more)
    print('known graph cascades:', sorted(closure - roots))
    # Coverage is about files that stay enabled, including the protected bridge.
    survivors = [m for m in rows if m['enabled'] and m['file'] not in closure]
    uncovered = {m['file'] for m in survivors if m['metadata_assessment']['platform']['dependencies_complete'] is False}
    unresolved = {(m['file'], d['mod_id']) for m in survivors for d in m['dependencies']
                  if d['kind'] == 'depends' and d['status'] == 'unknown'}
    print(f'expected uncovered survivors ({len(uncovered)}):', ', '.join(sorted(uncovered)))
    print('additional unresolved survivor dependency warnings:', len(unresolved))
    status, p = s.request(PREVIEW)
    print('preview: HTTP', status)
    if expect_blocked:
        require(status == 409 and p.get('error') == 'state_conflict' and '平台依赖信息不完整' in p.get('message', '')
                and report['platform_dependencies_complete'] is False and incomplete and not p.get('confirmation_token'),
                'Did not reproduce the original incomplete-report refusal')
        print(p['message'])
        return
    require(status == 200, f"No plan ({p.get('message', status)}); no task started")
    require(p.get('confirmation_token') and p['report_id'] == report['operation_id'] and p['revision'] == report['revision'], 'Stale or unbound preview')
    files = p['files']
    planned = {r['file'] for r in files}
    require(len(files) == len(planned) == p['total_count'] and planned <= enabled and closure <= planned, 'Duplicate, protected, disabled or omitted targets')
    require({r['file'] for r in files if r['reason'] == 'client_candidate'} == roots and p['candidate_count'] == len(roots)
            and p['cascade_count'] == len(planned - roots), 'Incorrect preview scope/counts')
    for r in files:
        if r['file'] not in roots:
            require(r['reason'] == 'mandatory_dependency' and r['causes'], 'Unexplained cascade: ' + r['file'])
            for cause in r['causes']:
                require(cause['file'] in planned and any(d['dependency'] == cause['dependency'] and cause['file'] in d['providers'] and set(d['providers']) <= planned for d in graph[r['file']]), 'Unsupported cascade cause: ' + r['file'])
    require(planned == closure, 'Additional targets outside known graph closure; review before acceptance')
    print('preview verified:', p['candidate_count'], 'roots +', p['cascade_count'], 'cascades. No token printed or used.')
    require(uncovered and p.get('requires_ack') is True, 'Homestead residual risk must require explicit acknowledgement')
    warnings = p.get('unknown')
    require(isinstance(warnings, list) and all(isinstance(w, str) for w in warnings), 'Malformed unknown risks')
    # Backend contract: one distinct message per uncovered surviving filename,
    # plus one per unresolved required (survivor, dependency) pair.
    expected_counts = Counter(uncovered)
    expected_counts.update(file for file, dep in unresolved)
    grouped = [w.partition('：') for w in warnings]
    require(all(sep and detail.strip() for _, sep, detail in grouped) and len(warnings) == len(set(warnings)), 'Malformed or duplicate warning')
    require(Counter(file for file, _, _ in grouped) == expected_counts, 'Unknown risks do not match expected survivor filenames/counts')
    for file, dep in unresolved:
        require(any(name == file and dep in detail for name, _, detail in grouped), 'Undisclosed unknown required dependency: ' + file + ': ' + dep)
    print(f'acknowledgement required; {len(warnings)} file-scoped unknown risks verified.')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--expect-blocked', action='store_true')
    args = parser.parse_args()
    session = Session()
    session.request(LOGIN, credentials())
    try:
        smoke(session, args.expect_blocked)
    finally:
        session.request(LOGOUT, {})
