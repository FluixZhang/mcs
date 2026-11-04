#!/usr/bin/env python3
"""Isolated Java 17 UDS blocked-write test. No Minecraft runtime or launch configuration needed."""
import json, pathlib, socket, subprocess, tempfile, time
root = pathlib.Path(__file__).resolve().parents[1]
manifest = json.loads((root / 'manifest.json').read_text())
jar = root / 'build/libs' / manifest['file']
gson = next(pathlib.Path.home().glob('.gradle/caches/modules-2/files-2.1/com.google.code.gson/gson/2.10.1/*/*.jar'))
java = '/usr/lib/jvm/java-17-openjdk-amd64/bin/'
with tempfile.TemporaryDirectory(prefix='mcs-transport-') as temp:
    classes = pathlib.Path(temp)
    cp = f'{jar}:{gson}'
    subprocess.run([java+'javac', '--release', '17', '-cp', cp, '-d', temp, str(root/'tests/TransportProbe.java')], check=True)
    with socket.socket(socket.AF_UNIX) as listener:
        path = str(classes/'probe.sock'); listener.bind(path); listener.listen(); listener.settimeout(10)
        proc = subprocess.Popen([java+'java', '-cp', f'{cp}:{temp}', 'TransportProbe', path])
        try:
            conn, _ = listener.accept(); conn.settimeout(3)
            with conn, conn.makefile('rb') as file:
                assert json.loads(file.readline())['type'] == 'hello'
                conn.sendall(json.dumps({'type':'hello_ack','protocol':1,'run_id':'transport-probe','telemetry_interval_ms':60000}).encode()+b'\n')
                began = time.monotonic()
                # Do not drain the large telemetry frame: force a partially written frame.
                time.sleep(5.8)
                data = bytearray()
                while True:
                    chunk = file.read1(65536)
                    if not chunk: break
                    data.extend(chunk)
                assert 0 < len(data) < 1048448, 'Did not observe a genuinely blocked, interrupted frame'
                assert time.monotonic()-began < 9, 'Writer did not enforce the fixed 5 s budget'
            print('PASS: blocked negotiated write disconnected after fixed 5 s budget')
        finally:
            proc.terminate(); proc.wait(timeout=5)
