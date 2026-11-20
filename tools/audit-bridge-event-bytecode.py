#!/usr/bin/env python3
"""Read-only audit of protocol-1 bridge JARs (no execution of inspected code).
Missing or unexpected patterns are 'review', not proof of obsolescence by version.
"""
import hashlib
import json
from pathlib import Path
import re
import subprocess
import sys
import zipfile

store = Path(sys.argv[1])
for path in sorted((store / 'manifests').glob('*.json')):
    m = json.loads(path.read_text())
    sha = m['sha256']
    if not re.fullmatch('[0-9a-f]{64}', sha):
        sys.exit('invalid digest')
    jar = store / 'objects' / (sha + '.jar')
    if hashlib.sha256(jar.read_bytes()).hexdigest() != sha:
        sys.exit('CAS digest mismatch')
    with zipfile.ZipFile(jar) as z:
        classes = [n[:-6].replace('/', '.') for n in z.namelist() if n.endswith('.class')]
        if any(n.endswith('.jar') for n in z.namelist()) or not classes or any(
            not re.fullmatch(r'[A-Za-z0-9_$][A-Za-z0-9_.$-]*', n) for n in classes
        ):
            sys.exit('nested or nonstandard archive: inspect separately')
    code = subprocess.check_output(['javap', '-classpath', str(jar), '-c', '-p', *classes], text=True)
    literals = set(re.findall(r'// String (\S+)\s*$', code, re.M))
    calls = len(re.findall(r'invoke\w+\s+.*// .*\.emitEvent:', code))
    caps = sorted(x for x in literals if x.startswith('event_'))
    if calls and caps and {'events', 'event'} <= literals:
        result = 'event-capable bytecode'
    elif not (calls or caps or {'events', 'event'} & literals or 'eventCapabilities' in code) and 'telemetry' in literals:
        result = 'no protocol-1 event emission'
    else:
        result = 'review manually'
    print(m['artifact_id'], sha, result, 'loader_emit_calls=' + str(calls))
