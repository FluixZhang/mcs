#!/usr/bin/env python3
"""Build a read-only window manifest from actual authoritative journal/index pairs.
Never imports evidence or calls an install command. Output is a proposal, not authority.
"""
import argparse, hashlib, json, os, re, runpy, sqlite3
from pathlib import Path
w=runpy.run_path(str(Path(__file__).with_name('bridge-031-window.py')))
need, digest, load, LIVE, STAGE, ROOT = [w[k] for k in ('need','digest','load','LIVE','STAGE','ROOT')]
BATCH='a5e4f53dca1f28c7081a74cde6ec5ef5ff706c3839dd609a7825b861ac094d87'
SUMS='37f4a0468923396a23fe3e4e947a6b2790a5e00a5b22d25245ba36d2eca5cb98'

def opendb(p):
    need(p.resolve(strict=True)==p, 'redirected DB')
    db=sqlite3.connect(p.as_uri()+'?mode=ro',uri=True); db.execute('pragma query_only=on'); db.execute('begin'); need(db.execute('pragma integrity_check').fetchall()==[('ok',)],'DB integrity failed'); return db

def store(p):
    manifests={}; objects={f.name:digest(f) for f in (p/'objects').iterdir()}
    for f in (p/'manifests').iterdir():
        m=load(f); need(f.name==m['artifact_id']+'.json' and objects[m['sha256']+'.jar']==m['sha256'] and (p/'objects'/(m['sha256']+'.jar')).stat().st_size==m['size'],'store pin failed'); manifests[m['artifact_id']]=m
    need(set(objects)=={m['sha256']+'.jar' for m in manifests.values()},'unexplained orphan'); return manifests

def seed_pin(data, t):
    seed=data/'bridge-validation/seeds'/t['loader']/t['mc_version']/t['loader_version']; need(seed.resolve(strict=True)==seed,'redirected seed'); link=Path(os.readlink(seed/'java')); java=data/link.relative_to('/data'); need(java.resolve(strict=True)==java and java.is_relative_to(data/'runtimes/java') and java.parts[-2:]==('bin','java'),'unsafe seed JVM'); records=[('java',str(link),digest(java))]
    for f in sorted((seed/'libraries').rglob('*')):
        need(f.resolve(strict=True)==f,'unexpected seed link');
        if f.is_file(): records.append((str(f.relative_to(seed)),f.stat().st_size,digest(f)))
        else: need(f.is_dir(),'nonregular seed input')
    need(len(records)>2,'incomplete seed'); return hashlib.sha256(json.dumps(records).encode()).hexdigest()

def supplemental(lab, stage, criteria):
    # Two independent, real historic-Fabric trials (not instance installs).
    base=lab/'supplemental-original'; hist=opendb(base/'bridge-validation.sqlite3'); rel=opendb(base/'compatibility.sqlite3'); ident='mc-bridge-fabric-java25-0.3.1-wildcard'; m=stage[ident]; need(m['sha256']=='e1b66019416dad02ad074725fe49db5901b498f9c2ba163117708b4cea0b12b3','historic results cannot be transplanted to changed bytes'); out=[]
    for build,passed in [('0.18.3',True),('0.10.7',False)]:
        t=dict(mc_version='26.3',loader='fabric',loader_version=build); matches=[]
        for rid,s in hist.execute('select id,data from runs'):
            rec=json.loads(s)
            if all(rec[k]==v for k,v in t.items()) and rec['artifact_id']==ident and rec['sha256']==m['sha256']: matches.append((rid,s,rec))
        (rid,s,rec),=matches; need(rec['id']==rid and rec['source']=='production' and rec['elapsed_ms']>0 and rec['finished_at_ms']>=rec['started_at_ms'] and rec['phase']==rec['status'] and (rec['status'],rec['exit_code'])==(('completed',0) if passed else ('failed',1)),'bad supplemental journal'); expected=rel.execute('select criteria,passed from evidence where id=? and sha=? and mc=? and loader=? and build=?',(ident,m['sha256'],'26.3','fabric',build)).fetchall(); need(expected==[(criteria,int(passed))],'supplemental publisher mismatch');
        if passed: need(sorted(c['capability']+':'+str(c['revision']) for c in rec['checks'] if c['status']=='passed')==sorted(criteria.split(';')) and len(rec['checks'])==len(criteria.split(';')),'incomplete supplemental pass')
        else: need('NoClassDefFoundError: org/apache/logging/log4j/LogManager' in rec['log_tail'],'changed negative observation')
        out.append(dict(**t,id=ident,sha256=m['sha256'],passed=passed,original_run=rid,original_data_sha256=hashlib.sha256(s.encode()).hexdigest(),seed_sha256=seed_pin(lab/'data',t)))
    hist.close(); rel.close(); return out

def review(lab, imported=False):
    need(lab.parent==Path('/data/srv/mcs-operation-tests') and lab.resolve(strict=True)==lab and lab.name.startswith('bridge-031.'),'not operator lab'); data=lab/'data'; stage=store(STAGE/'verification-store'); need(digest(STAGE/'batch.json')==BATCH and digest(STAGE/'SHA256SUMS')==SUMS and len(stage)==50 and {m['artifact_id']:m for m in load(STAGE/'batch.json')}==stage,'invalid stage'); owned=store(LIVE/'bridge-artifacts');
    if imported:
        need(len(owned)==100 and all(owned.get(k)==v for k,v in stage.items()), 'did not stop exactly after 50 imports'); owned={k:v for k,v in owned.items() if k not in stage}
    need(len(owned)==50 and all(m['bridge_version']=='0.3.0' for m in owned.values()),'changed baseline'); need(not store(LIVE/'bridge-validation/candidates'),'unexpected lab inventory'); local=store(data/'bridge-artifacts'); need(all(stage[k]==v for k,v in local.items()),'unexpected sandbox bytes')
    criteria_src=ROOT/'mcs-backend/src/bridge/validation_capabilities.rs'; crit=re.findall(r'^\s*\("([\w.]+)", "[^"\n]*", (\d+)\),$',criteria_src.read_text(),re.M); need(len(crit)==len(set(crit))==14,'review changed criteria'); criteria=';'.join(k+':'+v for k,v in crit)
    sj=opendb(data/'state/bridge-validation.sqlite3'); se=opendb(data/'bridge-artifacts/compatibility.sqlite3'); pj=opendb(LIVE/'state/bridge-validation.sqlite3'); pe=opendb(LIVE/'bridge-artifacts/compatibility.sqlite3'); historical=dict(pj.execute('select id,data from runs')); published=list(pe.execute('select * from evidence order by id,sha,mc,loader,build')); raw=list(sj.execute('select id,data from runs order by rowid')); rows=[]
    need(not set(historical)&{k for k,_ in raw},'colliding journal IDs'); need(not list(pj.execute('select * from auto_runs a left join runs r on r.id=a.run_id where r.id is null')),'dangling production run links')
    for t in w['inventory']():
        m,=[m for m in stage.values() if m['loader']==t['loader'] and t['mc_version'] in m['mc_versions'] and m['java_major']==t['java_major']]; need(m['schema']==4 and m['loader_versions']==['*'] and m['protocol']==1,'schema4 required'); pkg=STAGE/'packages'/m['artifact_id']; need(load(pkg/'manifest.json')==m and digest(pkg/m['file'])==m['sha256'],'review bytes changed')
        key=(m['artifact_id'],m['sha256'],t['mc_version'],t['loader'],t['loader_version']); attempts=[]
        for rid,s in raw:
            r=json.loads(s)
            if tuple(r[k] for k in ('artifact_id','sha256','mc_version','loader','loader_version'))==key:
                need(r['id']==rid and r['source']=='production' and r['file']==m['file'],'invalid journal binding'); attempts.append((rid,s,r))
        evidence=se.execute('select criteria,passed from evidence where id=? and sha=? and mc=? and loader=? and build=?',key).fetchall(); action='hold'; verified_run=None; latest=None
        if attempts:
            rid,s,r=attempts[-1]; latest={'id':rid,'status':r['status'],'summary':r['summary']}
            # No observation or publisher failure is a hold, not an uninstall verdict.
            complete=(r['status']=='completed' and r['exit_code']==0 and len(r['checks'])==len(crit) and sorted((c['capability'],str(c['revision'])) for c in r['checks'] if c['status']=='passed')==sorted(crit))
            if r['status'] in ('completed','failed') and r.get('elapsed_ms') is not None and r.get('finished_at_ms') is not None:
                need(evidence==[(criteria,int(complete))],'authoritative journal and exact publisher currently disagree; hold')
                if not complete: action='uninstall'
            if complete and evidence==[(criteria,1)]:
                need(m['artifact_id'] in local and r['exit_code']==0 and 0<r['elapsed_ms'] and 0<r['started_at_ms']<=r['finished_at_ms'] and sorted((c['capability'],str(c['revision'])) for c in r['checks'] if c['status']=='passed')==sorted(crit) and len(r['checks'])==len(crit),'incomplete pass'); identity=json.loads(next(c['detail'] for c in r['checks'] if c['capability']=='ipc.handshake'))['identity']; need(all(identity[k]==t[k] for k in ('loader','mc_version','loader_version')) and identity['protocol']==1 and identity['bridge_version']=='0.3.1','handshake mismatch'); action='upgrade';verified_run={'id':rid,'raw_data_sha256':hashlib.sha256(s.encode()).hexdigest()}
        rows.append(dict(**t,seed_sha256=seed_pin(data,t),new_id=m['artifact_id'],new_sha=m['sha256'],action=action,latest=latest,verified_run=verified_run))
    for db in (sj,se,pj,pe): db.close()
    # Pin ALL historical reports + prior active relations for lossless archive verification.
    histpin=hashlib.sha256(json.dumps(sorted(historical.items()),ensure_ascii=False).encode()).hexdigest(); backups=sorted(f.name for f in (LIVE/'backups').iterdir()); return dict(batch=BATCH,sums=SUMS,supplemental=supplemental(lab,stage,criteria),executables={key:digest(lab/'bin'/key) for key in ('mcs-backend','bridge-artifact','probe')},capability_source=digest(criteria_src),criteria=criteria,rows=rows,old_store={i:m['sha256'] for i,m in sorted(owned.items())},old_history_count=len(historical),old_history_sha256=histpin,previous_relations=published,protected_backups=backups)

if __name__=='__main__':
    p=argparse.ArgumentParser(description=__doc__);p.add_argument('lab',type=Path);a=p.parse_args();print(json.dumps(review(a.lab),indent=2))
