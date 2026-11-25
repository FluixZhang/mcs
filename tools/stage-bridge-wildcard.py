#!/usr/bin/env python3
"""Stage the complete wildcard 0.3.1 build in a fresh verification-only schema-4 store."""
import argparse
import io
import json
import os
import re
import runpy
import subprocess
import tempfile
import tomllib
import zipfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
common = runpy.run_path(str(HERE / 'stage-bridge-0.3.0.py'))
check, digest, read, dump = (common[k] for k in ('check', 'digest', 'read', 'dump'))
LIMIT = common['LIMIT']
RELEASE = '0.3.1'
# Maven artifact 3.8.5 rejects '(,)' as identical boundaries. The union is gap-free.
ALL_MAVEN = '(,1),[1,)'
REJECTED_SUMS = 'ff8ae0493f496fb91578e2ccea932f592e63b2f8b3f3e4af69eb276108daa178'
# These five exact files did not use the withdrawn TOML syntax. No other bytes may
# reuse an immutable artifact ID from the first batch, even under the same basename.
RETAINED_IDS = {
    'mc-bridge-fabric-java17-0.3.1.jar': 'ee7dfee6341c5a6c8fa1f84fcc3c7963295232f7a5415cc7f391a29a76e2ddf3',
    'mc-bridge-fabric-java21-0.3.1.jar': '20b9ec4369a9fd5a912c3d00d62b8d7190441d8fad2479351a61b665aaeac4d7',
    'mc-bridge-fabric-java25-0.3.1.jar': 'e1b66019416dad02ad074725fe49db5901b498f9c2ba163117708b4cea0b12b3',
    'mc-bridge-forge-1.12.2-0.3.1.jar': 'c83ea4fa45fe9adc766c8132389d35de97636b58cf1f90f0fa49f46a12921b57',
    'mc-bridge-forge-1.7.10-0.3.1.jar': '26dff7a69534f16719b3b083116abcdef4759000abba17398e8ba52b47f73166',
}
RECIPE = HERE.parent / 'mc-bridge/release/build-0.3.1.py'
FABRIC = {17: ['1.20', *[f'1.20.{i}' for i in range(1, 5)]],
          21: ['1.20.5', '1.20.6', '1.21', *[f'1.21.{i}' for i in range(1, 12)]],
          25: ['26.1', '26.1.1', '26.1.2', '26.2', '26.3']}


def profiles():
    """Trusted build/source targets, never dependent on JAR-provided version strings."""
    recipe = runpy.run_path(str(RECIPE))
    check(recipe['VERSION'] == RELEASE, 'unexpected recipe version')
    java_profiles = {'1.7.10': 8, '1.12.2': 8, **{mc: j for j, games in FABRIC.items() for mc in games}}
    plan = {}

    def add(family, variant, games, major=None):
        name = f'mc-bridge-{family}-{variant}-{RELEASE}.jar'
        check(name not in plan, f'duplicate build output: {name}')
        j = major or java_profiles.get(games[0])
        check(j and all(java_profiles.get(mc) == j for mc in games), f'unplanned MC/Java profile: {name}')
        plan[name] = (family, games, j)

    for major, games in FABRIC.items():
        add('fabric', f'java{major}', games, major)
    for mc in ('1.7.10', '1.12.2'):
        add('forge', mc, [mc])
    for mc, row in recipe['FORGE'].items():
        add('forge', mc if mc == '1.20.1' else mc + '-' + row['pin'], [mc])
    add('neoforge', '1.20.1-47.1.106', ['1.20.1'])
    for mc in recipe['FIXED']:
        add('neoforge', mc, [mc])
    for mc, pin in recipe['NEO'].items():
        add('neoforge', mc + '-' + pin, [mc])
    check(len(plan) == 50 and set(plan) == {p.name for p in recipe['paths']()}, 'incomplete build plan')
    targets = [(f, mc, j) for f, games, j in plan.values() for mc in games]
    check(len(targets) == len(set(targets)), 'ambiguous build plan')
    return plan


def inventory(directory, pin, plan):
    check(pin != REJECTED_SUMS, 'withdrawn first 0.3.1 batch: Maven 3.8.5 rejects its descriptors')
    sums = read(directory / 'SHA256SUMS', 32 << 10)
    check(digest(sums) == pin, 'SHA256SUMS does not match reviewed build pin')
    hashes = {}
    for line in sums.decode('ascii').splitlines():
        match = re.fullmatch(r'([a-f0-9]{64})  ([a-zA-Z0-9._+-]+\.jar)', line)
        check(match and match[2] in plan and match[2] not in hashes and match[1] not in hashes.values(),
              f'unexpected or duplicate SHA256SUMS line: {line!r}')
        hashes[match[2]] = match[1]
    check(hashes.keys() == plan.keys() == {p.name for p in directory.glob('*.jar')}, 'incomplete/extra build inputs')
    return sums, hashes


def inspect(data, family, games, major, jar_name):
    """Verify identity and wildcard admission, NOT infer any selection profile."""
    with zipfile.ZipFile(io.BytesIO(data)) as z:
        entries = z.infolist()
        names = set(z.namelist())
        check(len(names) == len(entries) <= 16384 and sum(e.file_size for e in entries) <= LIMIT
              and not z.testzip(), 'bad archive')
        mf = z.read('META-INF/MANIFEST.MF').decode().splitlines()
        markers = [('Implementation-Version', RELEASE), ('MCS-Protocol', '1')]
        if family != 'fabric':
            markers.append(('MCS-Build-Profile', jar_name.removesuffix(f'-{RELEASE}.jar')))
        for key, val in markers:
            check([s for s in mf if s.startswith(key + ':')] == [key + ': ' + val], f'wrong {key}')
        classes = [n for n in names if n.endswith('.class')]
        check(any(n.startswith('dev/mcs/bridge/') for n in classes), 'missing bridge classes')
        for n in classes:
            with z.open(n) as f:
                h = f.read(8)
            check(len(h) == 8 and h[:4] == b'\xca\xfe\xba\xbe' and 45 <= int.from_bytes(h[6:], 'big') <= major + 44,
                  f'invalid bytecode for Java {major}: {n}')
        mods = 'META-INF/mods.toml'
        neo = 'META-INF/neoforge.mods.toml'
        descriptors = names & {mods, neo, 'fabric.mod.json', 'mcmod.info'}
        if family == 'fabric':
            check(descriptors == {'fabric.mod.json'} and
                  [s for s in mf if s.startswith('MCS-Target-Java:')] == [f'MCS-Target-Java: {major}'],
                  'wrong Fabric descriptor/profile')
            d = json.loads(z.read('fabric.mod.json'))
            entry = 'dev.mcs.bridge.fabric.McsBridgeFabric'
            check((d['id'], d['version'], d['environment']) == ('mcs_bridge', RELEASE, 'server') and
                  d['entrypoints']['server'] == [entry] and entry.replace('.', '/') + '.class' in names and
                  not d.get('breaks') and not d.get('conflicts') and
                  d['depends'] == dict(fabricloader='*', minecraft='*', java='*'), 'wrong Fabric admission/identity')
        elif major == 8:
            check(family == 'forge' and descriptors == {'mcmod.info'}, 'wrong legacy descriptor')
            d, = json.loads(z.read('mcmod.info'))
            entry, = [n for n in classes if n.startswith('dev/mcs/bridge/forge') and n.endswith('Mod.class')]
            check((d['modid'], d['version']) == ('mcs_bridge', RELEASE) and 'mcversion' not in d and
                  b'(,1),[1,)' in z.read(entry) and RELEASE.encode() in z.read(entry), 'wrong legacy admission/identity')
        else:
            fork = family == 'neoforge' and games == ['1.20.1']
            dep = 'forge' if fork else family
            check(('dev/mcs/bridge/forge/modern/ForkIdentity.class' in names) == fork and
                  (descriptors == {mods} if dep == 'forge' else descriptors in ({neo}, {mods, neo})),
                  'wrong Forge-family adapter')
            for name in descriptors:
                d = tomllib.loads(z.read(name).decode())
                mod, = d['mods']
                check(set(d['dependencies']) == {'mcs_bridge'}, 'unexpected TOML dependency table')
                deps = d['dependencies']['mcs_bridge']
                check((mod['modId'], mod['version'], d['modLoader'], d['loaderVersion']) ==
                      ('mcs_bridge', RELEASE, 'javafml', ALL_MAVEN) and len(deps) == 2 and
                      {e['modId']: e['versionRange'] for e in deps} == {dep: ALL_MAVEN, 'minecraft': ALL_MAVEN},
                      f'wrong Forge-family admission/identity: {name}')


def stage(directory, pin, output, cli):
    if output.exists() or output.is_symlink():
        raise FileExistsError(output)
    parent = output.parent.resolve(strict=True)
    check(not any((p / 'state/mcs.sqlite3').exists() or
                  ((p / 'objects').is_dir() and (p / 'manifests').is_dir())
                  for p in (parent, *parent.parents)), 'refusing managed data/store output')
    plan = profiles()
    sums, hashes = inventory(directory, pin, plan)
    with tempfile.TemporaryDirectory(dir=parent) as work:
        bundle = Path(work) / 'bundle'
        bundle.mkdir()
        store = bundle / 'verification-store'

        def command(*args):
            return json.loads(subprocess.check_output([cli, '--store', store, *args]))

        rows = []
        for name, (family, games, major) in sorted(plan.items()):
            data = read(directory / name, LIMIT)
            check(digest(data) == hashes[name], f'wrong build digest: {name}')
            try:
                inspect(data, family, games, major, name)
            except (ValueError, KeyError, TypeError, zipfile.BadZipFile) as e:
                raise ValueError(f'{name}: {e}') from e
            # Preserve IDs only for unchanged Fabric and legacy bytes from the withdrawn batch.
            suffix = '-wildcard' if RETAINED_IDS.get(name) == hashes[name] else '-wildcard-r2'
            row = dict(schema=4, artifact_id=name[:-4] + suffix, bridge_version=RELEASE, protocol=1,
                       loader=family, mc_versions=games, loader_versions=['*'], java_major=major,
                       sha256=hashes[name], size=len(data), file=name)
            # Import the same bytes we inspected, never a second read of mutable build output.
            jar = Path(work) / name
            jar.write_bytes(data)
            manifest = Path(work) / 'manifest.json'
            dump(manifest, row)
            check(command('import', manifest, jar) == row, f'import changed manifest: {name}')
            jar.unlink()
            rows.append(row)
        check(command('install-source') == [], 'verification-only catalog exposed to install-source')
        check(len(list((store / 'manifests').iterdir())) == len(list((store / 'objects').iterdir())) == len(rows),
              'unexpected verification store inventory')
        for row in rows:
            m = read(store / 'manifests' / (row['artifact_id'] + '.json'), 32 << 10)
            data = read(store / 'objects' / (row['sha256'] + '.jar'), LIMIT)
            check(json.loads(m) == row and digest(data) == row['sha256'] and len(data) == row['size'],
                  'stored manifest/object mismatch')
            # Keep reviewed basename/manifest pairs for independent re-import by the offline CLI.
            # Do not hardlink these review copies to the private CAS.
            pair = bundle / 'packages' / row['artifact_id']
            pair.mkdir(parents=True)
            dump(pair / 'manifest.json', row)
            (pair / row['file']).write_bytes(data)
        (bundle / 'SHA256SUMS').write_bytes(sums)
        dump(bundle / 'batch.json', rows)
        batch_pin = digest((bundle / 'batch.json').read_bytes())
        output.mkdir(mode=0o700)
        os.replace(bundle, output)
    return batch_pin


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--cli', required=True, type=Path, help='schema-4 bridge-artifact executable')
    parser.add_argument('--sums-sha256', required=True, help='reviewed SHA256SUMS digest from wildcard build')
    parser.add_argument('artifact_directory', type=Path)
    parser.add_argument('new_output', type=Path)
    a = parser.parse_args()
    try:
        print(stage(a.artifact_directory, a.sums_sha256, a.new_output, a.cli.resolve()), a.new_output / 'batch.json')
    except (ValueError, OSError, subprocess.CalledProcessError) as e:
        parser.exit(1, f'Staging failed: {e}\n')
