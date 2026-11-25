#!/usr/bin/env python3
"""End-to-end import of real bytes into a disposable offline fixture. Never accepts a service root."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import sqlite3
import subprocess
import tempfile


def run(cli, bundle, tmp):
    data = tmp / 'data'
    store = data / 'bridge-artifacts'
    for p in (store / 'manifests', store / 'objects', data / 'instances', data / 'state'):
        p.mkdir(parents=True)
    (data / 'instances/.mcs-supervisor.lock').touch()
    (data / 'state/mcs.supervisor.lock').touch()
    with sqlite3.connect(data / 'state/mcs.sqlite3') as db:
        db.executescript('CREATE TABLE instances(id,canonical_dir,recovery_required); CREATE TABLE runs(ended_at); CREATE TABLE operations(status,cleanup);')
    src = tmp / 'bundle'
    shutil.copytree(bundle, src)
    index = src / 'batch.json'
    original = index.read_bytes()
    rows = json.loads(original)
    pin = hashlib.sha256(original).hexdigest()
    env = dict(os.environ, MCS_DATA_PATH=str(data), TMPDIR=str(tmp))

    def call(*args, error=None):
        result = subprocess.run([cli, *args], capture_output=True, text=True, env=env)
        if error is None and result.returncode or error is not None and (not result.returncode or error not in result.stderr):
            raise RuntimeError((args, result.stdout, result.stderr))
        return result.stdout

    def batch(mode, checksum=pin, **kw):
        return call('candidate-batch-offline', mode, data, index, checksum, **kw)

    batch('check', 'f' * 64, error='digest mismatch')
    mutated = json.loads(original)
    mutated[-1]['schema'] = 1
    index.write_text(json.dumps(mutated))
    batch('apply', hashlib.sha256(index.read_bytes()).hexdigest(), error='not a unique validation-only batch')
    index.write_bytes(original)
    jar = src / 'jars' / rows[-1]['file']
    content = jar.read_bytes()
    jar.write_bytes(content[:-1] + bytes([content[-1] ^ 1]))
    batch('apply', error='digest or size mismatch')
    jar.write_bytes(content)
    lab = data / 'bridge-validation/candidates'
    (lab / 'objects').mkdir(parents=True)
    (lab / 'manifests').mkdir()
    collision = lab / 'manifests' / (rows[-1]['artifact_id'] + '.json')
    collision.write_text(json.dumps(rows[-1]))
    batch('check', error='existing inventory conflict')
    collision.unlink()
    batch('check')
    assert not list((store / 'manifests').iterdir()) and not list((store / 'objects').iterdir())
    batch('apply')
    batch('apply')
    assert len(list((store / 'manifests').iterdir())) == len(rows) == len(list((store / 'objects').iterdir())) == 22
    for row in rows:
        assert row == json.loads((store / 'manifests' / (row['artifact_id']+'.json')).read_text())
        assert hashlib.sha256((store / 'objects' / (row['sha256']+'.jar')).read_bytes()).hexdigest() == row['sha256']
        args = row['loader'], row['mc_versions'][0], row['loader_versions'][0].split()[0].lstrip('>='), str(row['java_major'])
        for verb in ('select-preferred', 'select-loader'):
            call('--store', store, verb, *args, error='Incompatible')
    assert json.loads(call('--store', store, 'install-source')) == []
    assert not (store / 'compatibility.sqlite3').exists()
    assert [p.name for p in (data / 'instances').iterdir()] == ['.mcs-supervisor.lock']
    print('22 real JARs: full preflight, idempotence, corruption/role/pin/collision rejection, no selection, export, evidence or instance writes: PASS')


if __name__ == '__main__':
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('cli', type=Path)
    p.add_argument('bundle', type=Path)
    a = p.parse_args()
    with tempfile.TemporaryDirectory(dir=a.bundle.resolve().parent) as tmp:
        run(a.cli.resolve(), a.bundle.resolve(), Path(tmp))
