"""Isolated temporary-tree tests; never access real instances."""
import importlib.util
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location("migration", Path(__file__).with_name("migrate-run-logs.py"))
migration = importlib.util.module_from_spec(spec)
spec.loader.exec_module(migration)


class MigrationTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.source = self.root / "logs/runs"
        self.source.mkdir(parents=True)
        (self.root / "logs/latest.log").write_bytes(b"minecraft")
        (self.root / "logs/2026-01-01-1.log.gz").write_bytes(b"archive")
        (self.source / "1700000000000.log").write_bytes(b"history")
        (self.source / "1700000000000.log.1").write_bytes(b"rotated")

    def apply(self):
        return migration.migrate(self.root, apply=True, offline=True)

    def assert_unmoved(self):
        self.assertEqual((self.source / "1700000000000.log").read_bytes(), b"history")
        self.assertEqual((self.root / "logs/latest.log").read_bytes(), b"minecraft")

    def test_dry_run_never_creates_mcs(self):
        self.assertIn("Dry run: 2", migration.migrate(self.root))
        self.assertFalse((self.root / ".mcs").exists())
        self.assert_unmoved()

    def test_atomic_migration_retains_inode_contents_and_other_namespaces(self):
        (self.root / ".mcs/scan-logs").mkdir(parents=True)
        (self.root / ".mcs/scan-logs/keep.log").write_bytes(b"scan")
        inode = self.source.stat().st_ino
        file_inode = (self.source / "1700000000000.log").stat().st_ino
        self.assertIn("Migrated 2", self.apply())
        target = self.root / ".mcs/runs"
        self.assertEqual(target.stat().st_ino, inode)
        self.assertEqual((target / "1700000000000.log").stat().st_ino, file_inode)
        self.assertEqual((target / "1700000000000.log").read_bytes(), b"history")
        self.assertEqual((target / "1700000000000.log.1").read_bytes(), b"rotated")
        self.assertEqual((self.root / "logs/latest.log").read_bytes(), b"minecraft")
        self.assertEqual((self.root / "logs/2026-01-01-1.log.gz").read_bytes(), b"archive")
        self.assertEqual((self.root / ".mcs/scan-logs/keep.log").read_bytes(), b"scan")
        self.assertFalse(self.source.exists())
        self.assertIn("No legacy", self.apply())

    def test_apply_requires_offline_acknowledgement(self):
        with self.assertRaises(ValueError):
            migration.migrate(self.root, apply=True)
        self.assert_unmoved()

    def test_existing_empty_or_populated_target_refused(self):
        target = self.root / ".mcs/runs"
        target.mkdir(parents=True)
        for populated in [False, True]:
            if populated:
                (target / "1700000000000.log").write_bytes(b"new")
            with self.assertRaises(FileExistsError):
                self.apply()
            self.assert_unmoved()
        self.assertEqual((target / "1700000000000.log").read_bytes(), b"new")

    def test_late_destination_creation_cannot_be_overwritten(self):
        real_rename = migration.rename_noreplace

        def race(source, destination):
            os.mkdir("runs", dir_fd=destination)
            real_rename(source, destination)

        with patch.object(migration, "rename_noreplace", race):
            with self.assertRaises(FileExistsError):
                self.apply()
        self.assert_unmoved()

    def test_symlinked_root_or_ancestor_refused(self):
        alias = self.root / "alias"
        alias.symlink_to(self.root, target_is_directory=True)
        for path in [alias, alias / "logs"]:
            with self.assertRaises(OSError):
                migration.migrate(path, apply=True, offline=True)
        self.assert_unmoved()

    def test_symlinked_mcs_and_target_refused(self):
        (self.root / "outside").mkdir()
        mcs = self.root / ".mcs"
        mcs.symlink_to(self.root / "outside", target_is_directory=True)
        with self.assertRaises(OSError):
            self.apply()
        mcs.unlink()
        mcs.mkdir()
        (mcs / "runs").symlink_to(self.root / "outside", target_is_directory=True)
        with self.assertRaises(OSError):
            self.apply()
        self.assert_unmoved()
        self.assertEqual(list((self.root / "outside").iterdir()), [])

    def test_symlinked_source_or_logs_refused(self):
        original = self.root / "saved"
        self.source.rename(original)
        self.source.symlink_to(original, target_is_directory=True)
        with self.assertRaises(OSError):
            self.apply()
        self.source.unlink()
        original.rename(self.source)
        (self.root / "logs").rename(self.root / "saved-logs")
        (self.root / "logs").symlink_to(self.root / "saved-logs", target_is_directory=True)
        with self.assertRaises(OSError):
            self.apply()
        self.assertEqual((self.root / "saved-logs/runs/1700000000000.log").read_bytes(), b"history")

    def test_unknown_names_links_directories_and_fifo_refused(self):
        bad = self.source / "2.log"
        for kind in ["symlink", "hardlink", "directory", "fifo", "unknown"]:
            with self.subTest(kind=kind):
                if kind == "symlink":
                    bad.symlink_to(self.root / "logs/latest.log")
                elif kind == "hardlink":
                    os.link(self.root / "logs/latest.log", bad)
                elif kind == "directory":
                    bad.mkdir()
                elif kind == "fifo":
                    os.mkfifo(bad)
                else:
                    bad = self.source / "latest.log"
                    bad.write_bytes(b"unknown")
                with self.assertRaises(ValueError):
                    self.apply()
                self.assert_unmoved()
                if kind == "directory":
                    bad.rmdir()
                else:
                    bad.unlink()

    def test_no_source_is_noop(self):
        for path in self.source.iterdir():
            path.unlink()
        self.source.rmdir()
        self.assertIn("No managed", self.apply())
        self.assertFalse((self.root / ".mcs").exists())

    def test_relative_and_parent_traversal_refused(self):
        for path in ["relative", str(self.root / ".." / self.root.name)]:
            with self.assertRaises(ValueError):
                migration.migrate(path)
        self.assert_unmoved()


if __name__ == "__main__":
    unittest.main()
