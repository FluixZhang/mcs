#!/usr/bin/env python3
"""Disposable installed NeoForge 20.4.237 runtime only; never use a production world."""
import json, os, pathlib, uuid, shutil, socket, subprocess, sys, time

ROOT = pathlib.Path(__file__).resolve().parents[1]
runtime = pathlib.Path(sys.argv[1]).resolve()
manifest = json.loads((ROOT / 'manifest.json').read_text())
assert manifest['bridge_version'] == '0.1.1', 'Build no-auth 0.1.1 before launching the test runtime'
jar = ROOT / 'build/libs' / manifest['file']
assert (runtime / 'libraries/net/neoforged/neoforge/20.4.237/unix_args.txt').is_file()
assert (runtime / 'eula.txt').is_file() and 'eula=true' in (runtime / 'eula.txt').read_text(), 'Accept EULA in disposable runtime first'
(runtime / 'mods').mkdir(exist_ok=True)
for previous in (runtime / 'mods').glob('mc-bridge-neoforge-*.jar'):
    previous.unlink()
shutil.copy2(jar, runtime / 'mods' / jar.name)
(runtime / 'server.properties').write_text('server-ip=127.0.0.1\nserver-port=25587\nonline-mode=false\nview-distance=2\nsimulation-distance=2\nspawn-protection=0\nlevel-name=bridge-test-world\nmax-tick-time=60000\n')
path = runtime / 'bridge.sock'
path.unlink(missing_ok=True)
listener = socket.socket(socket.AF_UNIX)
listener.bind(str(path)); os.chmod(path, 0o600); listener.listen(); listener.settimeout(150)
run = uuid.uuid4().hex
env = {key:value for key,value in os.environ.items() if not key.startswith('MCS_BRIDGE_')}
env.update(MCS_BRIDGE_SOCKET=str(path), MCS_BRIDGE_RUN_ID=run)
log = open(runtime / 'bridge-integration-server.log', 'w')
proc = subprocess.Popen(['/usr/lib/jvm/java-17-openjdk-amd64/bin/java', '-Xms256M', '-Xmx1G', '@libraries/net/neoforged/neoforge/20.4.237/unix_args.txt', 'nogui'], cwd=runtime, env=env, stdin=subprocess.PIPE, stdout=log, stderr=subprocess.STDOUT, text=True)
observations = []
next_id = 0

def send(conn, obj): conn.sendall(json.dumps(obj, ensure_ascii=False).encode() + b'\n')
def recv(file):
    line = file.readline(1048578)
    assert line and len(line) <= 1048577, 'EOF/oversized frame'
    value = json.loads(line)
    observations.append(value)
    return value

def request(conn, file, obj):
    global next_id
    next_id += 1
    obj['id'] = next_id
    send(conn, obj)
    while True:
        response = recv(file)
        if response.get('id') == obj['id']: return response

try:
    conn, _ = listener.accept(); conn.settimeout(20); file = conn.makefile('rb')
    hello = recv(file)
    assert hello['type'] == 'hello' and hello['run_id'] == run
    assert set(hello) == {'type','protocol','run_id','mc_version','loader','loader_version','bridge_version','capabilities'}, hello
    assert hello['protocol'] == 1 and hello['mc_version'] == '1.20.4' and hello['loader_version'] == '20.4.237'
    assert hello['bridge_version'] == manifest['bridge_version'] == '0.1.1'
    # Requests require completed hello negotiation, not authentication; a command instead of ACK must disconnect.
    send(conn, {'id':'before-ack','type':'command','command':'say MCS_BEFORE_ACK_MUST_NOT_EXECUTE'})
    assert not file.readline(), 'Request was served before hello negotiation completed'
    file.close(); conn.close()
    conn, _ = listener.accept(); conn.settimeout(20); file = conn.makefile('rb')
    second = recv(file); assert second == hello
    for invalid_ack in ({'type':'hello_ack','run_id':run},
                        {'type':'hello_ack','protocol':1},
                        {'type':'hello_ack','protocol':1,'run_id':'wrong-run'}):
        send(conn, invalid_ack)
        assert not file.readline(), 'Invalid ACK was accepted'
        file.close(); conn.close()
        conn, _ = listener.accept(); conn.settimeout(20); file = conn.makefile('rb')
        assert recv(file) == hello
    acknowledged = int(time.time() * 1000)
    ready_at = time.monotonic()
    send(conn, {'type':'hello_ack','protocol':1,'run_id':run,'telemetry_interval_ms':1000})
    result = request(conn, file, {'id':'list','type':'command','command':'list'})
    assert result['type'] == 'command_result' and result['success'] and result['output']
    result = request(conn, file, {'id':'world','type':'command','command':'time set day'})
    assert result['success'] and result['output']
    result = request(conn, file, {'id':'bad','type':'command','command':'/list'})
    assert not result['success']
    assert not request(conn, file, {'id':'nul','type':'command','command':'list\0'})['success']
    assert not request(conn, file, {'id':'nul-complete','type':'complete','buffer':'list\0','cursor':5})['success']
    result = request(conn, file, {'id':'unknown','type':'command','command':'mcs_nonexistent_command'})
    assert not result['success'] and result['output']
    result = request(conn, file, {'id':'tab','type':'complete','buffer':'time set d','cursor':10})
    assert result['type'] == 'complete_result' and result['success']
    day = next(s for s in result['suggestions'] if s['text'] == 'day')
    assert (day['start'], day['end']) == (9,10) and 'tooltip' in day, day
    result = request(conn, file, {'id':'utf16','type':'complete','buffer':'say 😀','cursor':5})
    assert not result['success'], 'Cursor splitting surrogate pair must fail'
    result = request(conn, file, {'id':'utf16-valid','type':'complete','buffer':'say 😀','cursor':6})
    assert result['success']
    sample = recv(file)
    while (sample.get('type') != 'telemetry' or sample.get('sample_ticks', 0) < 5 or sample.get('timestamp',0) < acknowledged or sample.get('sample_seconds',0) < 3 or time.monotonic() - ready_at < 3): sample = recv(file)
    assert 0 < sample['tps'] <= 20 and sample['mspt'] >= 0 and sample['dimensions'] and isinstance(sample['players'], list)
    assert {'id','loaded_chunks','entities','players','entities_truncated'} <= sample['dimensions'][0].keys()
    assert len(sample['players']) <= 256 and len(sample['dimensions']) <= 256
    assert {'players_truncated','dimensions_truncated','entity_scan_truncated'} <= sample.keys()
    previous = sample
    arrived = time.monotonic()
    sample = recv(file)
    while sample.get('type') != 'telemetry' or sample['timestamp'] <= previous['timestamp']: sample = recv(file)
    assert sample['timestamp'] - previous['timestamp'] < 2000, 'Negotiated 1 s snapshot sampling was ignored'
    assert time.monotonic() - arrived < 2, 'Negotiated 1 s transport cadence was ignored'
    # Oversized input must disconnect then reconnect with unchanged identity.
    conn.sendall(b'{' + b'x' * 1048576)
    assert not file.readline(), 'Oversized frame was accepted'
    file.close(); conn.close()
    conn, _ = listener.accept(); conn.settimeout(20); file = conn.makefile('rb')
    assert recv(file) == hello
    send(conn, {'type':'hello_ack','protocol':1,'run_id':run,'telemetry_interval_ms':1000})
    assert request(conn, file, {'id':'after','type':'command','command':'list'})['success']
    conn.sendall(b'{')
    began = time.monotonic()
    while file.readline():
        assert time.monotonic() - began < 15, 'Partial frame was not bounded'
    assert 9 <= time.monotonic() - began <= 15
    file.close(); conn.close()
    conn, _ = listener.accept(); conn.settimeout(20); file = conn.makefile('rb')
    assert recv(file) == hello
    send(conn, {'type':'hello_ack','protocol':1,'run_id':run,'telemetry_interval_ms':1000})
    assert request(conn, file, {'id':'after-timeout','type':'command','command':'list'})['success']
    proc.stdin.write('stop\n'); proc.stdin.flush()
    proc.wait(timeout=40)
    assert proc.returncode == 0
    assert 'MCS_BEFORE_ACK_MUST_NOT_EXECUTE' not in (runtime / 'bridge-integration-server.log').read_text()
    (runtime / 'bridge-integration-results.json').write_text(json.dumps(observations, ensure_ascii=False, indent=2))
    print('PASS: strict ACK/run identity, command feedback/errors, UTF-16 completion, >3 s measured telemetry, negotiated 1 s cadence/sampling, frame limits/deadlines, reconnect, shutdown')
finally:
    (runtime / 'bridge-integration-results.json').write_text(json.dumps(observations, ensure_ascii=False, indent=2))
    if proc.poll() is None:
        try: proc.stdin.write('stop\n'); proc.stdin.flush(); proc.wait(timeout=30)
        except Exception: proc.kill(); proc.wait()
    listener.close(); path.unlink(missing_ok=True); log.close()
