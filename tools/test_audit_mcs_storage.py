from pathlib import Path
import os
import runpy
import tempfile
import unittest


audit = runpy.run_path(str(Path(__file__).with_name('audit-mcs-storage.py')))['audit']


class StorageAuditTests(unittest.TestCase):
    def test_scopes_and_hard_links(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            global_dir = root / '.mcs'
            local = root / 'one' / '.mcs'
            global_dir.mkdir()
            local.mkdir(parents=True)
            (root / 'one' / 'world.dat').write_bytes(b'abc')
            (local / 'first').write_bytes(b'abc')
            os.link(local / 'first', local / 'second')
            (global_dir / 'third').write_bytes(b'abc')
            result = audit(root)
            self.assertEqual(result['warnings'], [])
            self.assertEqual(result['duplicate_logical_bytes'], 3)
            self.assertEqual(result['roots']['one/.mcs'], {'files': 2, 'bytes': 6})
            self.assertEqual(result['groups'][0]['paths'], ['.mcs/third', 'one/.mcs/first'])

    def test_skip_special_files_and_links(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            local = root / 'one' / '.mcs'
            local.mkdir(parents=True)
            (local / 'loop').symlink_to(root, target_is_directory=True)
            os.mkfifo(local / 'pipe')
            result = audit(root)
            self.assertEqual(result['roots']['one/.mcs']['files'], 0)
            self.assertEqual(len(result['warnings']), 2)
