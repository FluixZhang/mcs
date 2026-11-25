#!/usr/bin/env python3
"""Stage an installable schema-3 catalog from final 0.3.0 runtime JARs (offline)."""
import argparse
import hashlib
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

RELEASE = '0.3.0'
FAMILIES = {'fabric', 'forge', 'neoforge'}
NUMBER = r'[0-9]+(?:\.[0-9]+)*'
VERSION = rf'{NUMBER}(?:-(?:alpha|beta|rc)(?:\.[0-9]+)?)?'
LIMIT = 32 << 20
# No loader predicate exists in mcmod.info. Keep the two previously reviewed
# legacy Java-8 family envelopes; do not synthesize any other legacy target.
LEGACY = {'1.7.10': '>=10.13.0.1150 <=10.13.4.1614',
          '1.12.2': '>=14.23.5.2768 <=14.23.5.2864'}
CANON = r'(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*))*'
QUALIFIED = rf'{CANON}-(?:alpha|beta|rc)(?:\.(?:0|[1-9][0-9]*))?'


def check(condition, message):
    if not condition:
        raise ValueError(message)


def digest(data):
    return hashlib.sha256(data).hexdigest()


def read(path, limit):
    check(path.is_file() and not path.is_symlink(), f'not a regular input: {path}')
    with path.open('rb') as f:
        data = f.read(limit + 1)
    check(len(data) <= limit, f'oversize input: {path}')
    return data


def key(version):
    check(re.fullmatch(VERSION, version), f'unsupported version: {version}')
    core, _, suffix = version.partition('-')
    numbers = list(map(int, core.split('.')))
    while numbers and not numbers[-1]:
        numbers.pop()
    tag, _, revision = suffix.partition('.')
    return (numbers, ['alpha', 'beta', 'rc', ''].index(tag), int(revision or 0))


def java(mc):
    if mc in LEGACY:
        return 8
    return 25 if key(mc) >= key('26') else 21 if key(mc) >= key('1.20.5') else 17


def maven(predicate):
    exact = re.fullmatch(rf'\[({VERSION})\]', predicate)
    if exact:
        return exact[1]
    bounds = re.fullmatch(rf'\[({VERSION}),({VERSION})?(\]|\))', predicate)
    check(bounds, f'unsupported Maven range: {predicate}')
    if not bounds[2]:
        check(bounds[3] == ')', f'invalid range: {predicate}')
        return '>=' + bounds[1]
    return f'>={bounds[1]} {"<=" if bounds[3] == "]" else "<"}{bounds[2]}'


def matches(spec, version):
    if re.fullmatch(QUALIFIED, spec):
        return spec == version
    if not re.fullmatch(CANON, version) or version.count('.') != spec.split()[0].count('.'):
        return False
    for term in spec.split():
        op, bound = re.fullmatch(rf'(>=|<=|>|<|=|)({VERSION})', term).groups()
        a, b = key(version), key(bound)
        if not {'>=': a >= b, '<=': a <= b, '>': a > b, '<': a < b,
                '=': a == b, '': a == b}[op]:
            return False
    return True


def forge_descriptor(text):
    d = tomllib.loads(text.decode())
    check([(m['modId'], m['version']) for m in d['mods']] == [('mcs_bridge', RELEASE)], 'wrong mod/version')
    check(d.get('modLoader') == 'javafml', 'unsupported FML loader')
    entries = d['dependencies']['mcs_bridge']
    for dep in entries:
        check(dep.get('side', 'BOTH') in ('BOTH', 'SERVER') and
              (dep.get('mandatory') is True or dep.get('type') == 'required'),
              'dependency is not a required server constraint')
    deps = {e['modId']: e['versionRange'] for e in entries}
    check(len(deps) == len(entries) == 2 and 'minecraft' in deps, 'unexpected dependencies')
    mc = re.fullmatch(rf'\[({NUMBER})\]', deps.pop('minecraft'))
    check(mc, 'Forge/NeoForge must declare one exact MC')
    family, predicate = deps.popitem()
    check(family in ('neoforge', 'forge'), 'unknown Forge-family dependency')
    return family, [mc[1]], java(mc[1]), maven(predicate)


def inspect(data):
    with zipfile.ZipFile(io.BytesIO(data)) as z:
        names = set(z.namelist())
        check(len(names) == len(z.infolist()) <= 16384 and
              sum(e.file_size for e in z.infolist()) <= LIMIT, 'invalid archive limits/duplicate entries')
        check(not z.testzip(), 'corrupt JAR')
        mf = z.read('META-INF/MANIFEST.MF').decode().splitlines()
        for field, value in [('Implementation-Version', RELEASE), ('MCS-Protocol', '1')]:
            check([s for s in mf if s.startswith(field + ':')] == [f'{field}: {value}'], f'wrong {field}')
        descriptors = names & {'META-INF/mods.toml', 'META-INF/neoforge.mods.toml'}
        if 'mcmod.info' in names:
            d, = json.loads(z.read('mcmod.info'))
            mc = d['mcversion']
            check(not descriptors and 'fabric.mod.json' not in names and mc in LEGACY and
                  (d['modid'], d['version']) == ('mcs_bridge', RELEASE), 'unknown legacy bridge')
            family, games, major, selector = 'forge', [mc], 8, LEGACY[mc]
        elif 'fabric.mod.json' in names:
            d = json.loads(z.read('fabric.mod.json'))
            check(not descriptors and (d['id'], d['version']) == ('mcs_bridge', RELEASE), 'wrong mod/version')
            check(d.get('environment', '*') in ('server', '*') and not d.get('breaks')
                  and not d.get('conflicts'), 'unsupported client/conflict constraint')
            deps = d['depends']
            check(set(deps) == {'fabricloader', 'minecraft', 'java'}, 'unexpected Fabric dependencies')
            games = deps['minecraft'] if isinstance(deps['minecraft'], list) else [deps['minecraft']]
            major = re.fullmatch(r'>=(17|21|25)', deps['java'])
            check(major, 'invalid Java dependency')
            # Fabric <X-0 excludes prereleases of X. The backend accepts only numeric Fabric loaders.
            selector = re.sub(rf'(<{NUMBER})-0\b', r'\1', deps['fabricloader'])
            family, major = 'fabric', int(major[1])
        else:
            parsed = [forge_descriptor(z.read(p)) for p in sorted(descriptors)]
            check(parsed and all(row == parsed[0] for row in parsed), 'missing or contradictory descriptors')
            family, games, major, selector = parsed[0]
            check(family == 'neoforge' or descriptors == {'META-INF/mods.toml'}, 'wrong family descriptor')
            # The 1.20.1 fork retains Forge's metadata ID. Its compiled runtime guard
            # explicitly negotiates neoforge and rejects every build but 47.1.106.
            fork = 'dev/mcs/bridge/forge/modern/ForkIdentity.class'
            if fork in names:
                check((family, games, selector) == ('forge', ['1.20.1'], '47.1.106') and
                      b'MCS fork bridge requires NeoForge 47.1.106' in z.read(fork), 'unknown fork binding')
                family = 'neoforge'
        check(0 < len(games) <= 256 and len(set(games)) == len(games) and
              all(re.fullmatch(NUMBER, mc) and java(mc) == major for mc in games), 'mixed/invalid MC profile')
        grammar = VERSION if family == 'neoforge' else NUMBER
        check(selector and all(re.fullmatch(rf'(?:>=|<=|>|<|=)?{grammar}', s) for s in selector.split())
              and len(selector) <= 128, f'unsupported loader predicate: {selector}')
        classes = [z.read(n)[:8] for n in names if n.endswith('.class')]
        check(any(n.startswith('dev/mcs/bridge/') and n.endswith('.class') for n in names) and
              all(len(h) == 8 and h[:4] == b'\xca\xfe\xba\xbe' and
                  45 <= int.from_bytes(h[6:], 'big') <= major + 44 for h in classes), 'invalid JVM bytecode/profile')
        return family, sorted(games, key=key), major, selector


def catalog(data):
    rows = {}
    for r in json.loads(data):
        mc, family, versions = r['mc'], r['loader'], r['versions']
        check(re.fullmatch(NUMBER, mc) and family in FAMILIES and r['java'] == java(mc)
              and (mc, family) not in rows, 'invalid or duplicate catalog row')
        check(isinstance(versions, list) and len(set(versions)) == len(versions), 'invalid version list')
        rows[mc, family] = sorted(versions, key=key)
    check(rows and all((mc, f) in rows for mc, _ in rows for f in FAMILIES), 'incomplete catalog families')
    return rows


def envelope(spec, mc, family):
    # Stable range optimism must never extrapolate from a prerelease pin. The
    # only qualified form admitted by schema 3 is an exact NeoForge coordinate.
    if family == 'neoforge' and re.fullmatch(QUALIFIED, spec):
        return spec
    exact = re.fullmatch(CANON, spec)
    bounds = re.fullmatch(rf'>=({CANON}) (<|<=)({CANON})', spec)
    check(exact or bounds, f'unbounded or noncanonical optimistic range: {spec}')
    if family == 'forge' and mc in ('1.20.3', '1.20.4'):
        # Both games use Forge 49. Versions through 49.0.2 belong to 1.20.3;
        # 49.0.3 and later are a separate runtime despite the shared major.
        low, high = (spec, spec) if exact else (bounds[1], bounds[3])
        check((mc == '1.20.4' and key(low) >= key('49.0.3')) or
              (mc == '1.20.3' and (key(high) <= key('49.0.2') or
               (bounds and bounds[2] == '<' and key(high) == key('49.0.3')))),
              f'cross-game Forge 49 declaration: {mc} / {spec}')
    if exact:
        check((mc, family, spec) != ('1.21.9', 'forge', '59.0.5'), 'known 59.0.5 shutdown failure')
        return spec
    low, op, high = bounds.groups()
    check(low.count('.') == high.count('.') and key(low) < key(high), f'empty/reversed range: {spec}')
    # Forge major and NeoForge game-prefix boundaries must never be crossed,
    # even if a malformed descriptor admits another line. An exclusive upper
    # bound at the following line's first build is OK.
    lo = list(map(int, low.split('.')))
    check(len(lo) >= 2, f'incomplete family coordinate: {low}')
    prefix = lo[:-1] if family == 'neoforge' else lo[:1]
    cap = prefix[:-1] + [prefix[-1] + 1] + [0] * (len(lo) - len(prefix))
    edge = key('.'.join(map(str, cap)))
    check(key(high) < edge or (op == '<' and key(high) == edge), f'cross-family range: {spec}')
    if (mc, family) == ('1.21.9', 'forge') and matches(spec, '59.0.5'):
        check(key(low) <= key('59.0.4'), 'no reviewed Forge 59 range')
        return low if key(low) == key('59.0.4') else f'>={low} <=59.0.4'
    return spec


def overlap(a, b):
    # For exact pins or bounded lower-inclusive intervals, the later lower
    # endpoint lies in both iff the two declarations intersect. Check even
    # unpublished builds; a release store must not contain ambiguous choices.
    lo = lambda s: s.split()[0].removeprefix('>=')
    return matches(a, lo(b)) or matches(b, lo(a))


def dump(path, obj):
    path.write_text(json.dumps(obj, indent=2) + '\n', encoding='utf8')


def check_targets(cli, store, manifests, targets):
    checks = []
    for family, mc, version, major in sorted(set(targets)):
        expected = [m for m in manifests if m['loader'] == family and mc in m['mc_versions']
                    and m['java_major'] == major and any(matches(s, version) for s in m['loader_versions'])]
        check(len(expected) == 1, f'missing/ambiguous required target: {family}/{mc}/{version}/java{major}')
        # Exercise the actual selection path on the published bytes, not just
        # Python's coverage projection. No writes to instances or evidence.
        target = [family, mc, version, str(major)]
        for command in ('select-loader', 'select-preferred'):
            actual = json.loads(subprocess.check_output([cli, '--store', store.resolve(), command, *target]))
            check(actual == expected[0], f'{command}: unexpected manifest for {target}')
        checks.append(dict(loader=family, mc=mc, version=version, java=major,
                           artifact_id=expected[0]['artifact_id'], sha256=expected[0]['sha256']))
    return checks


def stage(snapshot, output, jars, require_each=False, cli=None, targets=()):
    check(0 < len(jars) <= 256, 'empty/oversize batch')
    if output.exists() or output.is_symlink():
        raise FileExistsError(output)
    # Never stage under a managed data root or existing CAS store, including
    # through a symlink. Publishing is a build-filesystem operation only.
    parent = output.parent.resolve(strict=True)
    check(not any((p/'state/mcs.sqlite3').exists() or
                  ((p/'objects').is_dir() and (p/'manifests').is_dir())
                  for p in (parent, *parent.parents)), 'refusing managed data/store output')
    source = read(snapshot, 8 << 20)
    rows = catalog(source)
    manifests, hashes = [], set()
    with tempfile.TemporaryDirectory(dir=output.parent) as work:
        bundle = Path(work) / 'bundle'
        (bundle / 'packages').mkdir(parents=True)
        for path in sorted(jars, key=lambda p: p.name):
            data = read(path, LIMIT)
            sha = digest(data)
            name = path.name
            check(re.fullmatch(r'mc-bridge-[A-Za-z0-9._+-]+-0\.3\.0\.jar', name) and
                  len(name) <= 128 and sha not in hashes and not (bundle/'packages'/path.stem).exists(),
                  f'unexpected or duplicate 0.3.0 input: {name}')
            try:
                family, games, major, spec = inspect(data)
            except (ValueError, KeyError, TypeError, zipfile.BadZipFile) as error:
                raise ValueError(f'{path}: {error}') from error
            check(name.startswith('mc-bridge-' + family + '-'), f'family mismatch: {name}')
            legacy = family == 'forge' and games[0] in LEGACY
            check(legacy or all((mc, family) in rows for mc in games), f'unknown MC target: {name}')
            spec = envelope(spec, games[0], family)
            hashes.add(sha)
            check(legacy or all(any(matches(spec, v) for v in rows[mc, family])
                                for mc in games), f'no published matching loader: {name}')
            row = dict(schema=3, artifact_id=path.stem, bridge_version=RELEASE,
                       protocol=1, loader=family, mc_versions=games, loader_versions=[spec],
                       java_major=major, sha256=sha, size=len(data), file=name)
            for other in manifests:
                if (other['loader'] == family and set(games).intersection(other['mc_versions']) and
                        overlap(other['loader_versions'][0], spec)):
                    raise ValueError(f'ambiguous optimistic release: {name} / {other["file"]}')
            package = bundle / 'packages' / row['artifact_id']
            package.mkdir()
            dump(package / 'manifest.json', row)
            (package / name).write_bytes(data)
            manifests.append(row)
        check(manifests, 'no installable artifacts')
        coverage = []
        for (mc, family), versions in sorted(rows.items(), key=lambda pair: (key(pair[0][0]), pair[0][1])):
            candidates = [r for r in manifests if r['loader'] == family and mc in r['mc_versions']]
            gaps = [v for v in versions if not any(matches(r['loader_versions'][0], v) for r in candidates)]
            reason = ('no_upstream_loader' if not versions else
                      'no_0.3.0_jar' if not candidates else
                      'outside_loader_predicates' if gaps == versions else None)
            check(not require_each or reason not in ('no_0.3.0_jar', 'outside_loader_predicates'),
                  f'uncovered MC/family: {mc}/{family}: {reason}')
            coverage.append(dict(mc=mc, loader=family, java=java(mc), unsupported_reason=reason,
                                 artifacts=[r['artifact_id'] for r in candidates], published=len(versions),
                                 unsupported_versions=gaps))
        for mc in LEGACY:
            ids = [r['artifact_id'] for r in manifests if mc in r['mc_versions']]
            coverage.append(dict(mc=mc, loader='forge', java=8, artifacts=ids,
                                 published=None, unsupported_versions=None,
                                 unsupported_reason=None if ids else 'no_0.3.0_jar'))
        (bundle / 'loader-catalog.json').write_bytes(source)
        dump(bundle / 'coverage.json', dict(bridge_version=RELEASE, catalog_sha256=digest(source),
             policy='Exact MC, Java and loader family. Numeric stable loader bounds or literal qualified NeoForge pins. '
                    'Unlisted MC/families are unsupported. Forge 59.0.5 excluded (shutdown hang). '
                    'Declarations are compatibility inferences, not runtime verification.',
             rows=coverage))
        if cli is not None:
            build = runpy.run_path(str(Path(__file__).with_name('build-bridge-install-source.py')))['build']
            count = build(cli.resolve(), bundle / 'install-source', sorted(bundle.glob('packages/*/manifest.json')))
            check(count == len(manifests), 'backend install-source omitted a staged release')
            qualified = [(m['loader'], mc, pin, m['java_major']) for m in manifests for mc in m['mc_versions']
                         for pin in m['loader_versions'] if re.fullmatch(QUALIFIED, pin)]
            dump(bundle / 'selection-checks.json', check_targets(cli.resolve(), bundle / 'install-source',
                                                               manifests, [*targets, *qualified]))
        else:
            check(not targets, 'target checks require the backend CLI')
        dump(bundle / 'batch.json', manifests)
        pin = digest((bundle / 'batch.json').read_bytes())
        output.mkdir(mode=0o700)  # Exclusive reservation; never replace caller data.
        os.replace(bundle, output)
    return pin


if __name__ == '__main__':
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--cli', required=True, type=Path, help='schema-3 bridge-artifact binary; only temporary stores are used')
    p.add_argument('--check-target', action='append', nargs=4, default=[], metavar=('FAMILY', 'MC', 'LOADER_VERSION', 'JAVA'),
                   help='require backend selection of this target before publication (repeatable)')
    p.add_argument('--require-each', action='store_true', help='reject missing MC/family rows with published loaders')
    p.add_argument('catalog', type=Path, help='snapshot from tools/bridge-release-catalog.py')
    p.add_argument('new_output', type=Path)
    p.add_argument('jars', type=Path, nargs='+', help='explicit final runtime JAR paths (no discovery/import)')
    a = p.parse_args()
    try:
        targets = [(f, mc, v, int(j)) for f, mc, v, j in a.check_target]
        print(stage(a.catalog, a.new_output, a.jars, a.require_each, a.cli, targets), a.new_output / 'batch.json')
    except (ValueError, OSError, KeyError, TypeError, subprocess.CalledProcessError) as e:
        p.exit(1, f'Staging failed: {e}\n')
