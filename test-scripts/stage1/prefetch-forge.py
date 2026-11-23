#!/usr/bin/env python3
"""Prefetch Forge's official declared libraries on host; installer still runs in Compose."""
import importlib.util, json, zipfile, shutil
spec=importlib.util.spec_from_file_location('prepare',__file__.replace('prefetch-forge.py','prepare.py'))
p=importlib.util.module_from_spec(spec); spec.loader.exec_module(p)
root=p.ROOT; target=root/'instances/forge-1.12.2'
shutil.copy2(root/'downloads/vanilla-1.12.2.jar',target/'minecraft_server.1.12.2.jar')
with zipfile.ZipFile(root/'downloads/forge-installer.jar') as z:
    for jsonfile in ['install_profile.json','version.json']:
        for lib in json.loads(z.read(jsonfile)).get('libraries',[]):
            a=lib.get('downloads',{}).get('artifact',{})
            if not a.get('url'): continue
            key='forge-lib:'+a['path']
            p.acquire(key,{'url':a['url'],'path':'instances/forge-1.12.2/libraries/'+a['path'],
                'upstream_hash':a['sha1'],'upstream_algorithm':'sha1','declared_by':jsonfile})
print('Forge libraries prefetched with upstream checksums')
