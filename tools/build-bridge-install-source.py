#!/usr/bin/env python3
"""Build a fresh install-only bridge store from reviewed release manifest/JAR pairs."""
import argparse
import json
import os
import shutil
import subprocess
import tempfile
from pathlib import Path


def build(cli, output, manifests):
    def command(store, *args):
        return json.loads(subprocess.check_output([cli, '--store', store, *args]))

    # Never merge with a previous release, operate on a live store, or clean a
    # directory supplied by the caller. Publish only a fully verified new tree.
    if output.exists() or output.is_symlink():
        raise FileExistsError(output)
    with tempfile.TemporaryDirectory(dir=output.parent) as work:
        root = Path(work).resolve()
        inventory, clean = root / 'inventory', root / 'clean'
        for manifest in manifests:
            name = json.loads(manifest.read_bytes())['file']
            if Path(name).name != name or not name.endswith('.jar'):
                raise ValueError(f'Invalid jar basename in {manifest}')
            command(inventory, 'import', manifest, manifest.with_name(name))
        keep = command(inventory, 'install-source')
        if not keep:
            raise ValueError('Empty installation catalog')
        for m in keep:
            # Use already-verified immutable bytes, not mutable build outputs.
            jar = root / m['file']
            shutil.copyfile(inventory / 'objects' / (m['sha256'] + '.jar'), jar)
            command(clean, 'import', inventory / 'manifests' / (m['artifact_id'] + '.json'), jar)
            jar.unlink()
        if command(clean, 'install-source') != keep:
            raise ValueError('Final catalog verification failed')
        # Reserve the destination exclusively; rename over our own empty dir.
        output.mkdir(mode=0o700)
        os.replace(clean, output)
        return len(keep)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--cli', type=Path, required=True)
    parser.add_argument('output', type=Path, help='new directory on build filesystem')
    parser.add_argument('manifests', type=Path, nargs='+')
    args = parser.parse_args()
    print('Published manifests:', build(args.cli.resolve(), args.output, args.manifests))
