#!/usr/bin/env python3
"""Host-side downloads/checksums only. NEVER executes Java or Minecraft.
Uses the committed fixtures.lock.json exclusively; never silently resolves latest.
Requires the invoking operator's explicit MCS_ACCEPT_EULA=true.
"""
import hashlib, json, os, pathlib, shutil, tarfile, urllib.request, time
if os.environ.get('MCS_ACCEPT_EULA') != 'true':
    raise SystemExit('Refusing preparation: review Minecraft EULA and explicitly set MCS_ACCEPT_EULA=true. A committed fixture lock is NOT consent.')
ROOT = pathlib.Path('/data/srv/mcs-stage1/data')
SEED = pathlib.Path(__file__).resolve().with_name('fixtures.lock.json')
if not SEED.is_file():
    raise SystemExit('Committed fixtures.lock.json is required; implicit latest resolution is disabled.')
seed = json.loads(SEED.read_text())
LOCK = ROOT / 'fixtures.lock.json'
if LOCK.exists():
    lock = json.loads(LOCK.read_text())
    if lock.get('matrix') != seed.get('matrix'):
        raise SystemExit('Runtime fixture matrix differs from committed lock')
    for key, spec in seed['artifacts'].items():
        current = lock.get('artifacts', {}).get(key)
        if current is None or any(current.get(k) != spec.get(k) for k in ('url','path','version','sha256','upstream_hash','upstream_algorithm')):
            raise SystemExit('Runtime artifact differs from committed lock: '+key)
else:
    lock = seed
required = ['java8','java17','vanilla-1.7.10','vanilla-1.12.2','vanilla-1.20.4','neoforge-installer','forge-installer']
if any(key not in lock['artifacts'] for key in required):
    raise SystemExit('Incomplete committed lock; latest resolution is disabled')
ROOT.mkdir(parents=True, exist_ok=True)
if not LOCK.exists(): LOCK.write_text(json.dumps(lock,indent=2)+'\n')
def save():
    tmp=LOCK.with_suffix('.tmp'); tmp.write_text(json.dumps(lock, indent=2)+'\n'); tmp.replace(LOCK)
def fetch(url):
    for attempt in range(3):
        try:
            return urllib.request.urlopen(urllib.request.Request(url,headers={'User-Agent':'mcs-stage1-integration/1'}),timeout=90)
        except Exception:
            if attempt==2: raise
            time.sleep(2)
def js(url):
    with fetch(url) as r: return json.load(r)
def digest(p, alg='sha256'):
    h=hashlib.new(alg)
    with open(p,'rb') as f:
        for b in iter(lambda:f.read(1024*1024),b''): h.update(b)
    return h.hexdigest()
def acquire(key, spec=None):
    if key not in lock['artifacts']:
        lock['artifacts'][key]=spec; save()
    s=lock['artifacts'][key]; p=ROOT/s['path']; p.parent.mkdir(parents=True,exist_ok=True)
    alg=s.get('upstream_algorithm','sha256'); expected=s.get('upstream_hash')
    if not p.exists() or (expected and digest(p,alg)!=expected):
        print('DOWNLOAD',key,s['url'],flush=True)
        part=p.with_suffix(p.suffix+'.part')
        with fetch(s['url']) as r, open(part,'wb') as f: shutil.copyfileobj(r,f)
        if expected and digest(part,alg)!=expected: raise RuntimeError('Upstream checksum mismatch: '+key)
        part.replace(p)
    actual=digest(p)
    if s.get('sha256') and s['sha256']!=actual: raise RuntimeError('Locked SHA256 mismatch: '+key)
    s.update(sha256=actual,size=p.stat().st_size); save(); return p
for major in [8,17]:
    key='java'+str(major)
    archive=acquire(key); target=ROOT/f'runtimes/java/{major}'
    if not (target/'bin/java').exists():
        target.mkdir(parents=True,exist_ok=True)
        with tarfile.open(archive) as t:
            for member in t.getmembers():
                # Official Temurin tarballs have a single prefix directory.
                parts=pathlib.PurePosixPath(member.name).parts[1:]
                if not parts: continue
                if '..' in parts or pathlib.PurePosixPath(*parts).is_absolute(): raise RuntimeError('Unsafe archive path')
                member.name=str(pathlib.PurePosixPath(*parts)); t.extract(member,target,filter='data')
for version in ['1.7.10','1.12.2','1.20.4']:
    key='vanilla-'+version
    acquire(key)
for key,version,base in [('neoforge-installer','20.4.237','https://maven.neoforged.net/releases/net/neoforged/neoforge/20.4.237/neoforge-20.4.237-installer.jar'),
                         ('forge-installer','1.12.2-14.23.5.2860','https://maven.minecraftforge.net/net/minecraftforge/forge/1.12.2-14.23.5.2860/forge-1.12.2-14.23.5.2860-installer.jar')]:
    acquire(key)
for entry in lock['matrix']:
    d=ROOT/'instances'/entry['id']; d.mkdir(parents=True,exist_ok=True)
    (d/'eula.txt').write_text('# Operator explicitly provided MCS_ACCEPT_EULA=true for this preparation.\neula=true\n')
    (d/'server.properties').write_text('server-ip=\nserver-port=25565\nonline-mode=false\nlevel-type=FLAT\nmax-players=2\nview-distance=2\nsimulation-distance=2\nspawn-protection=0\nenable-query=false\nenable-rcon=false\nmotd=MCS isolated stage1 integration\n')
    if entry['loader']=='vanilla': shutil.copy2(ROOT/f"downloads/{entry['id']}.jar",d/'server.jar')
# Reuse a COPY of existing known NeoForge libraries; originals are never mounted or changed.
source=pathlib.Path('/data/srv/build/mcs/test-data/bridge-integration/libraries')
copy=ROOT/'instances/neoforge-1.20.4/libraries'
if source.is_dir():
    inventory_path=pathlib.Path(__file__).resolve().with_name('reused-libraries.sha256.json')
    inventory=json.loads(inventory_path.read_text())
    for name,expected in inventory['files'].items():
        original=source/name; destination=copy/name
        if not original.is_file() or digest(original)!=expected:
            raise RuntimeError('Existing NeoForge source differs from committed reuse inventory: '+name)
        if not destination.is_file() or digest(destination)!=expected:
            destination.parent.mkdir(parents=True,exist_ok=True)
            shutil.copy2(original,destination)
    (ROOT/'reused-libraries.sha256.json').write_text(json.dumps(inventory,indent=2)+'\n')
save()
print('Prepared',LOCK,flush=True)
