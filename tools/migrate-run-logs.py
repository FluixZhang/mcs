#!/usr/bin/env python3
"""Offline Linux migration of ONE instance's managed logs/runs to .mcs/runs.

Dry-run unless --apply --offline is supplied. Never merge or overwrite a target.
Stop the supervisor, Minecraft, and all other writers before using --apply.
See doc/run-log-migration.md. No database or log contents are read or rewritten.
"""
import argparse
import contextlib
import ctypes
import errno
import os
from pathlib import Path
import re
import stat
import sys

DIR_FLAGS = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC
LOG_NAME = re.compile(r"[0-9]+(?:-[0-9]+)?\.log(?:\.1)?", re.ASCII)


def open_root(stack, path):
    # Do not resolve() symlinks or normalize away '..' before checking components.
    path = Path(path)
    if not path.is_absolute() or ".." in path.parts:
        raise ValueError("instance must be an absolute path without '..'")
    fd = os.open("/", DIR_FLAGS)
    stack.callback(os.close, fd)
    for name in path.parts[1:]:
        fd = os.open(name, DIR_FLAGS, dir_fd=fd)
        stack.callback(os.close, fd)
    return fd


def child(stack, parent, name):
    try:
        fd = os.open(name, DIR_FLAGS, dir_fd=parent)
    except FileNotFoundError:
        return None
    stack.callback(os.close, fd)
    if os.fstat(fd).st_dev != os.fstat(parent).st_dev:
        raise ValueError("cross-filesystem directory refused")
    return fd


def validate_logs(fd):
    names = os.listdir(fd)
    for name in names:
        metadata = os.stat(name, dir_fd=fd, follow_symlinks=False)
        if (LOG_NAME.fullmatch(name) is None
                or not stat.S_ISREG(metadata.st_mode)
                or metadata.st_nlink != 1
                or metadata.st_dev != os.fstat(fd).st_dev):
            # Deliberately do not print user-controlled filenames or log contents.
            raise ValueError("run directory contains an unknown name, link, or non-regular file")
    return len(names)


def rename_noreplace(source, destination):
    # Linux renameat2 keeps the whole directory atomic and refuses ANY destination,
    # including an empty directory or symlink created after our checks.
    libc = ctypes.CDLL(None, use_errno=True)
    rename = getattr(libc, "renameat2", None)
    if rename is None:
        raise ValueError("libc renameat2 is unavailable; no unsafe fallback")
    rename.argtypes = [ctypes.c_int, ctypes.c_char_p, ctypes.c_int, ctypes.c_char_p, ctypes.c_uint]
    rename.restype = ctypes.c_int
    if rename(source, b"runs", destination, b"runs", 1) != 0:  # RENAME_NOREPLACE
        code = ctypes.get_errno()
        raise OSError(code, os.strerror(code))


def migrate(instance, *, apply=False, offline=False):
    if apply and not offline:
        raise ValueError("--apply requires --offline and verified stopped writers")
    with contextlib.ExitStack() as stack:
        root = open_root(stack, instance)
        logs = child(stack, root, "logs")
        source = child(stack, logs, "runs") if logs is not None else None
        mcs = child(stack, root, ".mcs")
        target = child(stack, mcs, "runs") if mcs is not None else None
        if source is None:
            if target is not None:
                count = validate_logs(target)
                return f"No legacy run directory; destination has {count} validated file(s)."
            return "No managed run logs to migrate."
        if target is not None:
            raise FileExistsError(errno.EEXIST, "both run directories exist; refusing to merge or overwrite")
        count = validate_logs(source)
        if not apply:
            return f"Dry run: {count} file(s) eligible for atomic directory migration. No changes made."
        if mcs is None:
            os.mkdir(".mcs", 0o700, dir_fd=root)
            os.fsync(root)
            mcs = child(stack, root, ".mcs")
        # Detect source replacement before rename. Offline exclusivity remains a
        # prerequisite: this utility is not a lock against hostile concurrent writers.
        before = os.fstat(source)
        current = os.stat("runs", dir_fd=logs, follow_symlinks=False)
        if (before.st_dev, before.st_ino) != (current.st_dev, current.st_ino):
            raise ValueError("legacy run directory changed; no migration performed")
        rename_noreplace(logs, mcs)
        os.fsync(mcs)
        os.fsync(logs)
        return f"Migrated {count} file(s) to .mcs/runs; IDs, inodes, and contents unchanged."


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("instance", help="absolute, symlink-free path to one stopped instance")
    parser.add_argument("--apply", action="store_true", help="perform the migration (default: dry run)")
    parser.add_argument("--offline", action="store_true", help="acknowledge all writers are stopped")
    args = parser.parse_args()
    try:
        print(migrate(args.instance, apply=args.apply, offline=args.offline))
    except (OSError, ValueError) as error:
        # No traceback, file contents, environment, or credential-bearing path output.
        message = error.strerror if isinstance(error, OSError) else str(error)
        print(f"Migration refused/failed: {message}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
