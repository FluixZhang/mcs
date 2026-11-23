#!/usr/bin/env python3
"""Emit published loader candidates for official modern MC releases (not test evidence)."""
import concurrent.futures
import json
import re
import sys
import subprocess
import xml.etree.ElementTree as ET

MOJANG = 'https://piston-meta.mojang.com/mc/game/version_manifest_v2.json'
FABRIC = 'https://meta.fabricmc.net/v2/versions/loader/'
FORGE = 'https://maven.minecraftforge.net/net/minecraftforge/forge/maven-metadata.xml'
NEO = 'https://maven.neoforged.net/releases/net/neoforged/'
# Numeric releases and alpha/beta/rc builds of the *loader*, not MC snapshots.
VERSION = re.compile(r'(\d+(?:\.\d+)+)(?:-(alpha|beta|rc)(?:\.(\d+))?)?')


def fetch(url):
    return subprocess.check_output(['curl', '-fsSL', '--max-time', '30', '--retry', '2', url])


def maven(url):
    return [v.text for v in ET.fromstring(fetch(url)).findall('./versioning/versions/version')]


def neo_mc(version):
    core = VERSION.fullmatch(version)
    if not core:
        return None
    numbers = list(map(int, core[1].split('.')))
    if len(numbers) == 3 and numbers[0] in (20, 21):
        mc = [1, *numbers[:2]]
    elif len(numbers) == 4 and numbers[0] == 26:
        mc = numbers[:3]
    else:
        return None
    if mc[-1] == 0:
        mc.pop()
    return '.'.join(map(str, mc))


def order(version):
    m = VERSION.fullmatch(version)
    return tuple(map(int, m[1].split('.'))), ['alpha', 'beta', 'rc', None].index(m[2]), int(m[3] or 0)


def catalog():
    versions = sorted((v['id'] for v in json.loads(fetch(MOJANG))['versions']
                       if v['type'] == 'release' and re.fullmatch(r'(1\.(20|21)|26)(\.\d+)*', v['id'])), key=order)
    if not versions:
        raise ValueError('empty official release list')
    rows = {mc: {name: set() for name in ('fabric', 'forge', 'neoforge')} for mc in versions}
    def fabric(mc):
        return [x['loader']['version'] for x in json.loads(fetch(FABRIC + mc))]
    with concurrent.futures.ThreadPoolExecutor(max_workers=5) as pool:
        for mc, loaders in zip(versions, pool.map(fabric, versions)):
            rows[mc]['fabric'].update(v for v in loaders if VERSION.fullmatch(v))
    for loader, url in [('forge', FORGE), ('neoforge', NEO + 'forge/maven-metadata.xml')]:
        for coordinate in maven(url):
            mc, _, v = coordinate.partition('-')
            if mc in rows and VERSION.fullmatch(v):
                rows[mc][loader].add(v)
    for v in maven(NEO + 'neoforge/maven-metadata.xml'):
        mc = neo_mc(v)
        if mc in rows:
            rows[mc]['neoforge'].add(v)
    return [{'mc': mc, 'java': 25 if mc.startswith('26.') else 21 if order(mc) >= order('1.20.5') else 17,
             'loader': loader, 'versions': sorted(v, key=order)}
            for mc, loaders in rows.items() for loader, v in loaders.items()]


if __name__ == '__main__':
    json.dump(catalog(), sys.stdout, separators=(',', ':'))
    print()
