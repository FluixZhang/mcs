#!/usr/bin/env python3
"""Build a new validation-only batch from the audited local quarantine (no service access)."""
import argparse
import hashlib
import io
import json
import re
import tempfile
import tomllib
import zipfile
from pathlib import Path


def digest(data):
    return hashlib.sha256(data).hexdigest()


def dump(path, value):
    path.write_text(json.dumps(value, indent=2) + '\n')


def stage(quarantine, output):
    if output.exists() or output.is_symlink():
        raise FileExistsError(output)
    inventory = json.loads((quarantine / 'inventory.json').read_bytes())
    root = Path(__file__).resolve().parents[1] / 'mc-bridge/bridge-forge-ranges'
    endpoints = json.loads((root / 'matrix.json').read_bytes())
    endpoints.update({k: v['endpoints'] for k, v in json.loads((root / 'named.json').read_bytes()).items()})
    rows = []
    hashes = set()
    with tempfile.TemporaryDirectory(dir=output.parent) as work:
        bundle = Path(work) / 'bundle'
        (bundle / 'jars').mkdir(parents=True)
        (bundle / 'manifests').mkdir()
        for a in inventory['candidates']:
            name = Path(a['jar']).name
            if a['jar'] != 'jars/' + name or not name.endswith('-0.1.21.jar'):
                raise ValueError(name)
            data = (quarantine / 'jars' / name).read_bytes()
            sha = digest(data)
            if (sha, len(data)) != (a['sha256'], a['size']):
                raise ValueError('Changed quarantine input: ' + name)
            if sha in hashes:
                # Exactly one known alias, not a general license to discard metadata.
                if name != 'mc-bridge-neoforge-26.2-26.2.0.95-0.1.21.jar' or a['release_manifest']:
                    raise ValueError('Unexpected duplicate bytes: ' + name)
                continue
            family = a['loader']
            with zipfile.ZipFile(io.BytesIO(data)) as jar:
                if jar.testzip() is not None:
                    raise ValueError('Corrupt JAR: ' + name)
                major = max(int.from_bytes(jar.read(p)[6:8], 'big') - 44 for p in jar.namelist() if p.endswith('.class'))
                if (m := a['release_manifest']) is not None:
                    if (m['schema'], m['file'], m['sha256'], m['size'], m['loader'], m['bridge_version']) != (1, name, sha, len(data), family, '0.1.21') or m['java_major'] < major:
                        raise ValueError('Release manifest mismatch: ' + name)
                    mc, loaders, major = m['mc_versions'], m['loader_versions'], m['java_major']
                else:
                    path = {'forge': 'META-INF/mods.toml', 'neoforge': 'META-INF/neoforge.mods.toml'}[family]
                    desc = tomllib.loads(jar.read(path).decode())
                    deps = {d['modId']: d['versionRange'] for d in desc['dependencies']['mcs_bridge']}
                    mc = [re.fullmatch(r'\[([\d.]+)\]', deps['minecraft'])[1]]
                    bounds = re.fullmatch(r'\[([\d.]+),([\d.]+)(\]|\))', deps[family])
                    if not bounds:
                        raise ValueError('Unexpected loader predicate: ' + name)
                    if family == 'forge':
                        low, high = endpoints[mc[0]]
                        if name != f'mc-bridge-forge-{mc[0]}-{low}-{high}-0.1.21.jar' or low != bounds[1]:
                            raise ValueError('Forge endpoints mismatch: ' + name)
                        numeric = lambda v: tuple(map(int, v.split('.')))
                        if not (numeric(high) < numeric(bounds[2]) or high == bounds[2] and bounds[3] == ']'):
                            raise ValueError('Outside descriptor: ' + name)
                        loaders = [f'>={low} <={high}']
                    else:
                        # No release manifest: exact compile pin only, not the open next-minor bound.
                        loaders = [bounds[1]]
            row = dict(schema=2, artifact_id='candidate-' + name[:-4], bridge_version='0.1.21', protocol=1,
                       loader=family, mc_versions=mc, loader_versions=loaders, java_major=major,
                       sha256=sha, size=len(data), file=name)
            hashes.add(sha)
            rows.append(row)
            (bundle / 'jars' / name).write_bytes(data)
            dump(bundle / 'manifests' / (row['artifact_id'] + '.json'), row)
        counts = {f: sum(r['loader'] == f for r in rows) for f in ('fabric', 'forge', 'neoforge')}
        if counts != {'fabric': 3, 'forge': 12, 'neoforge': 7}:
            raise ValueError(f'Incomplete inventory: {counts}')
        rows.sort(key=lambda m: m['artifact_id'])
        dump(bundle / 'batch.json', rows)
        schema = json.loads((quarantine / 'manifest-v1.shape.schema.json').read_bytes())
        schema['properties']['schema'] = {'const': 2}
        schema['description'] = 'Validation-only hints, never compatibility evidence. Backend version grammar and import checks also apply.'
        dump(bundle / 'manifest-v2.shape.schema.json', schema)
        bundle.rename(output)
    print(digest((output / 'batch.json').read_bytes()), output / 'batch.json')


if __name__ == '__main__':
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('quarantine', type=Path)
    p.add_argument('new_output', type=Path)
    args = p.parse_args()
    stage(args.quarantine, args.new_output)
