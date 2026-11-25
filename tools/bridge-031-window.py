#!/usr/bin/env python3
"""Read-only production review and private sandbox imports/real HTTP trials. No live apply mode."""
import argparse, hashlib, json, os, re, sqlite3, subprocess, sys, time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
LIVE = Path('/data/srv/mcs/data')
STAGE = ROOT / '.test-data/compat/release-0.3.1-wildcard-r2'
CLI = ROOT / 'mcs-backend/target/debug/bridge-artifact'
IDS = {'fabric-26-1', 'fabric-26-3', 'neoforge-26-1', 'neoforge-26-1-r1', 'neoforge-26-3', 'neoforge-1-20-6', 'homestead-2-0-1-07c545c50f774eb76167d36c'}

def need(ok, msg):
    if not ok: raise ValueError(msg)

def digest(p):
    need(p.resolve(strict=True) == p and p.is_file(), f'unsafe file: {p}')
    with p.open('rb') as f: return hashlib.file_digest(f, 'sha256').hexdigest()

def load(p):
    digest(p)
    return json.loads(p.read_bytes())

def inventory():
    out = []
    # Normal read-only connections see the current WAL, unlike immutable=1.
    with sqlite3.connect(f'file:{LIVE}/state/mcs.sqlite3?mode=ro', uri=True) as db:
        meta = {k: json.loads(s) for k,s in db.execute('SELECT id,metadata FROM instances')}
    root = LIVE/'instances'
    for glob in ('*/mods/mcs-bridge-companion.jar', '*/.mcs/bridge-install.json'):
        need({p.parents[1].name for p in root.glob(glob)} == IDS, 'managed installation set changed')
    for i in sorted(IDS):
        p = root/i; receipt = load(p/'.mcs/bridge-install.json'); m = meta[i]; ident = receipt['artifact_id']
        need(re.fullmatch(r'[A-Za-z0-9._-]+', ident) and ident.endswith('-0.3.0'), 'unexpected old ID')
        old = load(LIVE/'bridge-artifacts/manifests'/(ident+'.json')); sha = digest(p/'mods/mcs-bridge-companion.jar')
        need(receipt['instance_id']==i and receipt['sha256']==sha==old['sha256'] and old['loader']==m['loader'] and not (p/'.mcs/bridge-disabled').exists(), 'unowned/disabled/invalid old pair')
        java = LIVE/Path(m['launch_spec']['java_path']).relative_to('/data'); need(java.resolve(strict=True)==java and java.is_relative_to(LIVE/'runtimes/java') and java.parts[-2:]==('bin','java'), 'unsafe java')
        ver = subprocess.check_output([java,'-version'],stderr=subprocess.STDOUT,text=True); major = int(re.search(r'(?m)^(?:openjdk|java) version "(?:1\.)?(\d+)',ver)[1]); need(old['java_major']==major,'unexpected Java')
        out.append(dict(instance=i, old_id=ident, old_sha=sha, java_major=major, **{k:m[k] for k in ('mc_version','loader','loader_version')}))
    return out

def run(lab, pin, subset):
    need(lab.resolve(strict=True)==lab and lab.parent==Path('/data/srv/mcs-operation-tests') and re.fullmatch(r'bridge-031\.[A-Za-z0-9]{8}',lab.name),'not private fixture')
    data=lab/'data'; need(data.resolve(strict=True)==data,'redirected data root')
    store=data/'bridge-artifacts'; cid=lab.name.lower().replace('.','-'); insp=json.loads(subprocess.check_output(['docker','inspect',cid]))[0]; mounts=insp['Mounts']
    need(insp['Config']['Labels'].get('com.docker.compose.project')==cid and insp['HostConfig']['NetworkMode'] not in ('host','container:mcs') and not insp['HostConfig']['PortBindings'] and any(x['Destination']=='/data' and x['Source']==str(data) for x in mounts) and all(x['Type']=='tmpfs' or Path(x['Source']).is_relative_to(lab) for x in mounts),'not isolated')
    need(digest(STAGE/'batch.json')==pin=='a5e4f53dca1f28c7081a74cde6ec5ef5ff706c3839dd609a7825b861ac094d87' and digest(STAGE/'SHA256SUMS')=='37f4a0468923396a23fe3e4e947a6b2790a5e00a5b22d25245ba36d2eca5cb98','reviewed R2 stage digest mismatch'); manifests=load(STAGE/'batch.json'); need(len(manifests)==50,'incomplete stage')
    rows=inventory(); needed=set(subset or IDS); need(needed<=IDS,'unknown instance')
    credentials=dict(s.split(': ',1) for s in (lab/'admin').read_text().splitlines()); cookie=None
    def request(method, path, payload=None):
        nonlocal cookie
        cmd=['docker','exec','-i',cid,'curl','--disable','-sSf','--max-time','30','--noproxy','*','-X',method,'-H','Origin: http://127.0.0.1:8080','-H','x-mcs-request: 1','-H','Content-Type: application/json']
        if cookie: cmd+=['-H', 'Cookie: '+cookie]
        if payload is not None: cmd+=['--data-binary','@-']
        if not cookie: cmd+=['-i']
        http=subprocess.run([*cmd,'http://127.0.0.1:8080'+path],input=json.dumps(payload),text=True,stdout=subprocess.PIPE)
        need(http.returncode==0, f'lab HTTP {method} {path} failed ({http.returncode})'); res=http.stdout
        if not cookie: cookie=re.search(r'(?im)^set-cookie:\s*([^;\r\n]+)',res)[1]; return
        return json.loads(res)
    request('POST','/api/auth/login',{'username':credentials['Username'],'password':credentials['Password']}); base='/api/admin/bridge-validation'; failures=[]
    for t in sorted(rows,key=lambda v:(v['loader']!='neoforge',v['instance'])):
        if t['instance'] not in needed: continue
        m,=[m for m in manifests if m['loader']==t['loader'] and m['java_major']==t['java_major'] and t['mc_version'] in m['mc_versions']]; ident=m['artifact_id']; need(m['schema']==4 and m['bridge_version']=='0.3.1' and m['loader_versions']==['*'] and m['protocol']==1,'not schema4')
        pkg=STAGE/'packages'/ident; jar=pkg/m['file']; need(load(pkg/'manifest.json')==m and digest(jar)==m['sha256'],'package changed')
        got=json.loads(subprocess.check_output([CLI,'--store',store,'import',pkg/'manifest.json',jar])); need(got==m,'import mismatch')
        target={k:t[k] for k in ('loader','mc_version','loader_version')}; started=request('POST',base+'/verify',dict(**target,artifact_id=ident)); rid=started['id']; need(re.fullmatch(r'[A-Za-z0-9._-]+',rid),'bad run id'); print(t['instance'],rid,flush=True); start=time.monotonic()
        while True:
            time.sleep(3); r=request('GET',base+'/activity')['run']; need(r['id']==rid and r['artifact_id']==ident and r['sha256']==m['sha256'] and all(r[k]==v for k,v in target.items()),'validation identity changed')
            if r.get('finished_at_ms') is not None: break
            need(time.monotonic()-start<1800,'worker timeout: inspect active run before retry')
        with (lab/(rid+'.json')).open('x') as f: json.dump(r,f,indent=2)
        linked=target in request('GET',base+'/artifacts/'+ident+'/targets')['targets']; ok=r['status']=='completed' and r['exit_code']==0 and linked
        print(t['instance'],r['status'],r['summary'],'published exact pass:',linked,flush=True)
        if not ok: failures.append(t['instance']); continue
        selected=json.loads(subprocess.check_output([CLI,'--store',store,'select-loader',t['loader'],t['mc_version'],t['loader_version'],str(t['java_major'])])); need(selected==m,'published but selector disagrees')
    return bool(failures)

if __name__=='__main__':
    p=argparse.ArgumentParser(description=__doc__); p.add_argument('--lab',type=Path); p.add_argument('--batch-pin'); p.add_argument('--instance',action='append'); a=p.parse_args()
    if a.lab: sys.exit(run(a.lab,a.batch_pin,a.instance))
    if a.batch_pin or a.instance: p.error('--lab is required')
    print(json.dumps(inventory(),indent=2))
