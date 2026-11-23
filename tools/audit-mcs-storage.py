#!/usr/bin/env python3
"""Read-only Linux inventory of instances/.mcs and instances/<id>/.mcs."""
import argparse
from collections import defaultdict
import hashlib
import json
import os
import stat


DIR = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW


def audit(root):
    groups = defaultdict(list)
    counts = defaultdict(lambda: [0, 0])
    seen = set()
    roots, warnings = [], []

    def visit(parent, name, path, scope):
        fd = os.open(name, DIR, dir_fd=parent)
        try:
            for entry in sorted(os.listdir(fd)):
                relative = f'{path}/{entry}'
                try:
                    info = os.stat(entry, dir_fd=fd, follow_symlinks=False)
                    if stat.S_ISDIR(info.st_mode):
                        visit(fd, entry, relative, scope)
                        continue
                    if not stat.S_ISREG(info.st_mode):
                        warnings.append(f'skipped special or linked entry: {relative}')
                        continue
                    with os.fdopen(os.open(entry, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK,
                                           dir_fd=fd), 'rb') as stream:
                        before = os.fstat(stream.fileno())
                        if not stat.S_ISREG(before.st_mode) or not os.path.samestat(before, info):
                            raise OSError('changed during scan')
                        digest = hashlib.sha256()
                        for chunk in iter(lambda: stream.read(1024 * 1024), b''):
                            digest.update(chunk)
                        after = os.fstat(stream.fileno())
                        if before.st_ctime_ns != after.st_ctime_ns or before.st_size != after.st_size:
                            raise OSError('changed during scan')
                    counts[scope][0] += 1
                    counts[scope][1] += before.st_size
                    inode = (before.st_dev, before.st_ino)
                    if inode not in seen:
                        groups[before.st_size, digest.hexdigest()].append(relative)
                        seen.add(inode)
                except OSError as exc:
                    warnings.append(f'{relative}: {exc}')
        finally:
            os.close(fd)

    def scan(parent, path):
        try:
            visit(parent, '.mcs', path, path)
            roots.append(path)
        except FileNotFoundError:
            pass
        except OSError as exc:
            warnings.append(f'{path}: {exc}')

    fd = os.open(root, DIR)
    try:
        scan(fd, '.mcs')
        for name in sorted(os.listdir(fd)):
            if name.startswith('.') or not stat.S_ISDIR(os.stat(name, dir_fd=fd, follow_symlinks=False).st_mode):
                continue
            child = os.open(name, DIR, dir_fd=fd)
            try:
                scan(child, f'{name}/.mcs')
            finally:
                os.close(child)
    finally:
        os.close(fd)
    duplicates = sorted(({'bytes': size, 'sha256': sha, 'paths': paths}
                         for (size, sha), paths in groups.items() if len(paths) > 1),
                        key=lambda g: g['bytes'] * (len(g['paths']) - 1), reverse=True)
    return {'roots': {r: {'files': counts[r][0], 'bytes': counts[r][1]} for r in roots},
            'duplicate_groups': len(duplicates),
            'duplicate_logical_bytes': sum(g['bytes'] * (len(g['paths']) - 1) for g in duplicates),
            'groups': duplicates, 'warnings': warnings}


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('instances_root')
    parser.add_argument('--details', action='store_true', help='include relative paths in duplicate groups')
    args = parser.parse_args()
    result = audit(args.instances_root)
    if not args.details:
        result.pop('groups')
    print(json.dumps(result, ensure_ascii=False, indent=2))
    raise SystemExit(bool(result['warnings']))
