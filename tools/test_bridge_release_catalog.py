import importlib.util
import json
import unittest
from pathlib import Path
from unittest.mock import patch

spec = importlib.util.spec_from_file_location('bridge_catalog', Path(__file__).with_name('bridge-release-catalog.py'))
catalog = importlib.util.module_from_spec(spec)
spec.loader.exec_module(catalog)


class ReleaseCatalogTest(unittest.TestCase):
    def test_loader_coordinate_boundaries(self):
        for version, mc in [('21.0.12-beta', '1.21'), ('20.2.93', '1.20.2'),
                            ('26.1.0.1-beta', '26.1'), ('26.1.1.101', '26.1.1'),
                            ('26.1.2.1-beta+pre-1', None), ('0.25w14craftmine.3-beta', None)]:
            self.assertEqual(catalog.neo_mc(version), mc)

    def test_only_releases_with_real_coordinates(self):
        def fetch(url):
            if url == catalog.MOJANG:
                return json.dumps({'versions': [{'type': 'release', 'id': v} for v in ['26.1', '1.20.1', '1.19.4', '1.20']] + [{'type': 'snapshot', 'id': '26.2'}]})
            if url.startswith(catalog.FABRIC):
                return '[{"loader":{"version":"0.15.2"}}]'
            versions = {catalog.FORGE: ['1.20.1-47.2.1', '1.20.1-47.10.0', '1.20.1-47.10.0'],
                        catalog.NEO+'forge/maven-metadata.xml': ['1.20.1-47.1.5'],
                        catalog.NEO+'neoforge/maven-metadata.xml': ['26.1.0.3-beta', '26.1.0.3', '26.1.0.3-alpha.1+snapshot-6']}[url]
            return '<metadata><versioning><versions>'+''.join(f'<version>{v}</version>' for v in versions)+'</versions></versioning></metadata>'
        with patch.object(catalog, 'fetch', fetch):
            rows = {(r['mc'], r['loader']): (r['java'], r['versions']) for r in catalog.catalog()}
        self.assertEqual(len(rows), 9)
        self.assertEqual(rows['1.20', 'neoforge'], (17, []))
        self.assertEqual(rows['1.20.1', 'forge'], (17, ['47.2.1', '47.10.0']))
        self.assertEqual(rows['1.20.1', 'neoforge'], (17, ['47.1.5']))
        self.assertEqual(rows['26.1', 'neoforge'], (25, ['26.1.0.3-beta', '26.1.0.3']))
