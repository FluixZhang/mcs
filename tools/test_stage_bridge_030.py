import io
import json
import runpy
import tempfile
import unittest
import zipfile
from pathlib import Path

s = runpy.run_path(str(Path(__file__).with_name('stage-bridge-0.3.0.py')))


def archive(entries):
    out = io.BytesIO()
    with zipfile.ZipFile(out, 'w') as z:
        for name, data in entries.items():
            z.writestr(name, data)
    return out.getvalue()


def fabric(mc='1.20.4', loader='>=0.14.21 <0.21.0-0'):
    return {
        'META-INF/MANIFEST.MF': 'Implementation-Version: 0.3.0\r\nMCS-Protocol: 1\r\n',
        'fabric.mod.json': json.dumps(dict(id='mcs_bridge', version='0.3.0', depends={
            'java': '>=17', 'minecraft': [mc], 'fabricloader': loader})),
        'dev/mcs/bridge/Test.class': b'\xca\xfe\xba\xbe\x00\x00\x00\x3d',
    }


class StageTest(unittest.TestCase):
    def setUp(self):
        self.work = tempfile.TemporaryDirectory()
        self.addCleanup(self.work.cleanup)
        self.root = Path(self.work.name)
        self.snapshot = self.root / 'catalog.json'
        self.snapshot.write_text(json.dumps([dict(mc='1.20.4', loader=f, java=17, versions=v) for f, v in [
            ('fabric', ['0.14.20', '0.14.21', '0.20.1', '0.20.1-beta', '0.20.1.2', '0.21.0']),
            ('forge', ['49.0.3']), ('neoforge', [])]]))
        self.jar = self.root / 'mc-bridge-fabric-java17-0.3.0.jar'
        self.jar.write_bytes(archive(fabric()))
        self.out = self.root / 'bundle'

    def stage(self, *paths, require_each=False):
        return s['stage'](self.snapshot, self.out, list(paths) or [self.jar], require_each=require_each)

    def test_pair_digest_optimism_and_real_coverage(self):
        pin = self.stage()
        raw = (self.out/'batch.json').read_bytes()
        m, = json.loads(raw)
        self.assertEqual(pin, s['digest'](raw))
        self.assertEqual((m['schema'], m['loader_versions'], m['bridge_version']),
                         (3, ['>=0.14.21 <0.21.0'], '0.3.0'))
        self.assertTrue(s['matches'](m['loader_versions'][0], '0.20.999'))  # not in published snapshot
        package = self.out/'packages'/m['artifact_id']
        self.assertEqual(m, json.loads((package/'manifest.json').read_bytes()))
        self.assertEqual(m['sha256'], s['digest']((package/m['file']).read_bytes()))
        report = json.loads((self.out/'coverage.json').read_bytes())
        f, g, n = [r for r in report['rows'] if r['mc'] == '1.20.4']
        self.assertEqual(set(f['unsupported_versions']), {'0.14.20', '0.21.0', '0.20.1-beta', '0.20.1.2'})
        self.assertEqual((g['unsupported_reason'], n['unsupported_reason']), ('no_0.3.0_jar', 'no_upstream_loader'))
        self.assertEqual((self.out/'loader-catalog.json').read_bytes(), self.snapshot.read_bytes())
        self.assertEqual(report['catalog_sha256'], s['digest'](self.snapshot.read_bytes()))
        with self.assertRaises(FileExistsError):
            self.stage()
        self.assertEqual((self.out/'batch.json').read_bytes(), raw)

    def test_missing_or_ambiguous_coverage_never_published(self):
        with self.assertRaisesRegex(ValueError, 'uncovered MC/family'):
            self.stage(require_each=True)
        alias = self.root/'mc-bridge-fabric-alias-0.3.0.jar'
        alias.write_bytes(self.jar.read_bytes())
        with self.assertRaisesRegex(ValueError, 'duplicate'):
            self.stage(self.jar, alias)
        alias.write_bytes(archive({**fabric(), 'additional': b'other'}))
        with self.assertRaisesRegex(ValueError, 'ambiguous'):
            self.stage(self.jar, alias)
        self.assertFalse(self.out.exists())

    def test_no_relabel_or_cross_profile(self):
        for changes in [
            {'META-INF/MANIFEST.MF': 'Implementation-Version: 0.1.21\nMCS-Protocol: 1\n'},
            {'fabric.mod.json': fabric()['fabric.mod.json'].replace('0.3.0', '0.1.21')},
            {'dev/mcs/bridge/Test.class': b'\xca\xfe\xba\xbe\x00\x00\x00\x45'},
            {'META-INF/mods.toml': 'wrong family'},
            fabric('26.3'), fabric(loader='>=0.14.21'), fabric(loader='>=0.14.21 <2.1.0'),
        ]:
            with self.subTest(changes=list(changes)):
                self.jar.write_bytes(archive({**fabric(), **changes}))
                with self.assertRaises(ValueError):
                    self.stage()
                self.assertFalse(self.out.exists())

    def test_refuses_service_tree(self):
        (self.root/'state').mkdir()
        (self.root/'state/mcs.sqlite3').touch()
        with self.assertRaisesRegex(ValueError, 'managed data/store'):
            self.stage()
        self.assertFalse(self.out.exists())

    def test_cli_failure_leaves_no_output(self):
        with self.assertRaises(FileNotFoundError):
            s['stage'](self.snapshot, self.out, [self.jar], cli=self.root/'missing-cli')
        self.assertFalse(self.out.exists())

    def test_maven_family_and_fork_binding(self):
        entries = fabric()
        del entries['fabric.mod.json']
        toml = ('modLoader="javafml"\n[[mods]]\nmodId="mcs_bridge"\nversion="0.3.0"\n'
                '[[dependencies.mcs_bridge]]\nmodId="forge"\nmandatory=true\nversionRange="[47.1.106]"\n'
                '[[dependencies.mcs_bridge]]\nmodId="minecraft"\nmandatory=true\nversionRange="[1.20.1]"')
        entries['META-INF/mods.toml'] = toml
        self.assertEqual(s['inspect'](archive(entries)), ('forge', ['1.20.1'], 17, '47.1.106'))
        fork = 'dev/mcs/bridge/forge/modern/ForkIdentity.class'
        entries[fork] = entries['dev/mcs/bridge/Test.class'] + b'MCS fork bridge requires NeoForge 47.1.106'
        self.assertEqual(s['inspect'](archive(entries))[0], 'neoforge')
        entries['META-INF/neoforge.mods.toml'] = toml.replace('47.1.106', '47.1.107')
        with self.assertRaisesRegex(ValueError, 'contradictory'):
            s['inspect'](archive(entries))
        self.assertEqual(s['maven']('[20.4.167,20.5.0)'), '>=20.4.167 <20.5.0')
        self.assertEqual(s['maven']('[49.0.1,49.0.2]'), '>=49.0.1 <=49.0.2')

    def test_qualified_only_row_is_not_a_coverage_waiver(self):
        rows = json.loads(self.snapshot.read_bytes())
        for row in rows:
            if row['loader'] == 'neoforge':
                row['versions'] = ['20.4.19-beta', '20.4.20-beta']
            if row['loader'] == 'forge':
                row['versions'] = []
        self.snapshot.write_text(json.dumps(rows))
        with self.assertRaisesRegex(ValueError, 'uncovered MC/family'):
            self.stage(require_each=True)
        entries = fabric()
        del entries['fabric.mod.json']
        entries['META-INF/neoforge.mods.toml'] = (
            'modLoader="javafml"\n[[mods]]\nmodId="mcs_bridge"\nversion="0.3.0"\n'
            '[[dependencies.mcs_bridge]]\nmodId="neoforge"\ntype="required"\nversionRange="[20.4.19-beta]"\n'
            '[[dependencies.mcs_bridge]]\nmodId="minecraft"\ntype="required"\nversionRange="[1.20.4]"')
        jar = self.root/'mc-bridge-neoforge-qualified-0.3.0.jar'
        jar.write_bytes(archive(entries))
        self.stage(self.jar, jar, require_each=True)
        manifests = json.loads((self.out/'batch.json').read_bytes())
        self.assertEqual(manifests[1]['loader_versions'], ['20.4.19-beta'])
        neo = next(r for r in json.loads((self.out/'coverage.json').read_bytes())['rows'] if r['loader'] == 'neoforge')
        self.assertIsNone(neo['unsupported_reason'])
        self.assertEqual(neo['unsupported_versions'], ['20.4.20-beta'])

    def test_stable_only_forge_denial_and_endpoint_algebra(self):
        pin = '26.1.0.19-beta'
        self.assertEqual(s['envelope'](pin, '26.1', 'neoforge'), pin)
        self.assertTrue(s['matches'](pin, pin))
        for other in ['26.1.0.19', '26.1.0.18-beta', '26.1.0.19-rc', '26.1.0.19-beta.0', '26.1.0.19-beta+pre-1']:
            self.assertFalse(s['matches'](pin, other))
        for bad in ['>=26.1.0.19-beta <26.2.0.0', '26.1.0.019-beta', '26.1.0.19-beta.01']:
            with self.assertRaises(ValueError):
                s['envelope'](bad, '26.1', 'neoforge')
        with self.assertRaises(ValueError):
            s['envelope'](pin, '26.1', 'forge')
        self.assertEqual(s['envelope']('>=59.0.0 <59.1.0', '1.21.9', 'forge'), '>=59.0.0 <=59.0.4')
        with self.assertRaises(ValueError):
            s['envelope']('59.0.5', '1.21.9', 'forge')
        self.assertFalse(s['overlap']('>=49.0.1 <=49.0.2', '>=49.0.3 <49.3.0'))
        with self.assertRaisesRegex(ValueError, 'cross-game'):
            s['envelope']('>=49.0.0 <50.0.0', '1.20.3', 'forge')
        with self.assertRaisesRegex(ValueError, 'cross-game'):
            s['envelope']('49.0.2', '1.20.4', 'forge')
        self.assertTrue(s['overlap']('20.4.100', '>=20.4.50 <20.5.0'))
        with self.assertRaises(ValueError):
            s['envelope']('>=20.4.50 <20.6.0', '1.20.4', 'neoforge')


if __name__ == '__main__':
    unittest.main()
