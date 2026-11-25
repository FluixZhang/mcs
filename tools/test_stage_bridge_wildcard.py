import hashlib
import io
import json
import os
import runpy
import subprocess
import tempfile
import unittest
import zipfile
from collections import Counter
from pathlib import Path
from unittest.mock import patch

W = runpy.run_path(str(Path(__file__).with_name('stage-bridge-wildcard.py')))
plan = W['profiles']
inspect = W['inspect']
stage = W['stage']


def fabric(*, major=17, mod='mcs_bridge', game='*', class_major=61):
    entry = 'dev.mcs.bridge.fabric.McsBridgeFabric'
    d = dict(id=mod, version='0.3.1', environment='server', entrypoints={'server': [entry]},
             depends=dict(minecraft=game, java='*', fabricloader='*'))
    data = io.BytesIO()
    with zipfile.ZipFile(data, 'w') as z:
        z.writestr('META-INF/MANIFEST.MF', 'Manifest-Version: 1.0\nImplementation-Version: 0.3.1\n'
                   f'MCS-Target-Java: {major}\nMCS-Protocol: 1\n')
        z.writestr('fabric.mod.json', json.dumps(d))
        z.writestr(entry.replace('.', '/') + '.class', b'\xca\xfe\xba\xbe\0\0' + class_major.to_bytes(2, 'big'))
    return data.getvalue()


class WildcardTests(unittest.TestCase):
    def test_complete_disjoint_adapter_profiles(self):
        p = plan()
        self.assertEqual(Counter(f for f, _, _ in p.values()), dict(fabric=3, forge=24, neoforge=23))
        triples = [(f, mc, j) for f, games, j in p.values() for mc in games]
        self.assertEqual(len(set(triples)), 71)
        self.assertEqual(len(triples), 71)
        self.assertIn(('forge', '1.7.10', 8), triples)
        self.assertNotIn(('forge', '1.20.5', 21), triples)
        self.assertNotIn(('fabric', '26.4', 25), triples)
        self.assertNotIn(('neoforge', '1.20', 17), triples)
        self.assertEqual(p['mc-bridge-neoforge-26.1-0.3.1.jar'], ('neoforge', ['26.1'], 25))

    def test_permissive_descriptor_does_not_define_profile(self):
        row = ('fabric', ['1.20.1'], 17, self.name)
        inspect(fabric(), *row)
        for bad in [fabric(mod='other'), fabric(major=21), fabric(class_major=65), fabric(game=['1.20.1'])]:
            with self.assertRaises(ValueError):
                inspect(bad, *row)
        with self.assertRaises(ValueError):
            inspect(fabric(), 'neoforge', ['1.20.1'], 17, self.name)

    def test_maven_portability_in_both_tomls(self):
        # Neo 20.6.144's embedded Maven 3.8.5 rejects the first batch's "(,)".
        # Check FML as well as the two dependencies, including in secondary TOML.
        union = '(,1),[1,)'
        base = 'mc-bridge-neoforge-1.20.6'
        def jar(overrides):
            data = io.BytesIO()
            with zipfile.ZipFile(data, 'w') as z:
                z.writestr('META-INF/MANIFEST.MF', f'Implementation-Version: 0.3.1\nMCS-Protocol: 1\nMCS-Build-Profile: {base}\n')
                z.writestr('dev/mcs/bridge/Test.class', b'\xca\xfe\xba\xbe\x00\x00\x00A')
                for path in ('mods.toml', 'neoforge.mods.toml'):
                    fml, game, loader = [overrides.get((path, k), union) for k in ('fml', 'minecraft', 'neoforge')]
                    body = f'modLoader="javafml"\nloaderVersion="{fml}"\n[[mods]]\nmodId="mcs_bridge"\nversion="0.3.1"\n'
                    for key, value in [('minecraft', game), ('neoforge', loader)]:
                        body += f'[[dependencies.mcs_bridge]]\nmodId="{key}"\nversionRange="{value}"\n'
                    z.writestr('META-INF/' + path, body)
            return data.getvalue()
        args = ('neoforge', ['1.20.6'], 21, base + '-0.3.1.jar')
        inspect(jar({}), *args)
        for path in ('mods.toml', 'neoforge.mods.toml'):
            for key in ('fml', 'minecraft', 'neoforge'):
                with self.subTest(path=path, key=key), self.assertRaisesRegex(ValueError, 'admission'):
                    inspect(jar({(path, key): '(,)'}), *args)

    def setUp(self):
        t = tempfile.TemporaryDirectory()
        self.addCleanup(t.cleanup)
        self.root = Path(t.name)
        self.inputs = self.root / 'inputs'
        self.inputs.mkdir()
        self.name = 'mc-bridge-fabric-java17-0.3.1.jar'
        self.plan = {self.name: plan()[self.name]}
        self.jar = self.inputs / self.name
        self.jar.write_bytes(fabric())
        self.hash = hashlib.sha256(self.jar.read_bytes()).hexdigest()
        self.sums = self.inputs / 'SHA256SUMS'
        self.sums.write_text(f'{self.hash}  {self.name}\n')
        self.pin = hashlib.sha256(self.sums.read_bytes()).hexdigest()
        self.output = self.root / 'staged'

    def test_closed_pinned_input_set(self):
        inventory = W['inventory']
        with self.assertRaisesRegex(ValueError, 'withdrawn'):
            inventory(self.inputs, W['REJECTED_SUMS'], self.plan)
        self.assertEqual(inventory(self.inputs, self.pin, self.plan)[1], {self.name: self.hash})
        with self.assertRaises(ValueError):
            inventory(self.inputs, '0' * 64, self.plan)
        for line in [self.sums.read_text() * 2, '', f'{self.hash}  ../{self.name}\n']:
            self.sums.write_text(line)
            with self.assertRaises(ValueError):
                inventory(self.inputs, hashlib.sha256(line.encode()).hexdigest(), self.plan)

    def test_modified_jar_or_managed_output_not_published(self):
        with patch.dict(stage.__globals__, profiles=lambda: self.plan):
            self.jar.write_bytes(fabric(mod='other'))
            with self.assertRaisesRegex(ValueError, 'wrong build digest'):
                stage(self.inputs, self.pin, self.output, '/unused')
            self.assertFalse(self.output.exists())
            (self.root / 'state').mkdir()
            (self.root / 'state/mcs.sqlite3').touch()
            with self.assertRaisesRegex(ValueError, 'managed data'):
                stage(self.inputs, self.pin, self.output, '/unused')

    @unittest.skipUnless(os.getenv('BRIDGE_ARTIFACT_CLI'), 'set BRIDGE_ARTIFACT_CLI for actual private import')
    def test_real_cli_private_store(self):
        with patch.dict(stage.__globals__, profiles=lambda: self.plan):
            pin = stage(self.inputs, self.pin, self.output, os.environ['BRIDGE_ARTIFACT_CLI'])
            self.assertEqual(pin, hashlib.sha256((self.output / 'batch.json').read_bytes()).hexdigest())
            m, = json.loads((self.output / 'batch.json').read_bytes())
            self.assertEqual((m['schema'], m['loader_versions'], m['mc_versions'], m['sha256']),
                             (4, ['*'], self.plan[self.name][1], self.hash))
            pair = self.output / 'packages' / m['artifact_id']
            self.assertEqual(json.loads((pair / 'manifest.json').read_bytes()), m)
            self.assertEqual((pair / m['file']).read_bytes(), self.jar.read_bytes())
            for selector in ('select-loader', 'select-preferred'):
                denied = subprocess.run([os.environ['BRIDGE_ARTIFACT_CLI'], '--store',
                                         self.output / 'verification-store', selector, 'fabric',
                                         '1.20.1', '0.19.5', '17'], capture_output=True)
                self.assertNotEqual(denied.returncode, 0)
                self.assertIn(b'Incompatible', denied.stderr)
            with self.assertRaises(FileExistsError):
                stage(self.inputs, self.pin, self.output, '/unused')


if __name__ == '__main__':
    unittest.main()
