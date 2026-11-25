#!/usr/bin/env python3
"""Offline maintenance orchestrator. No writable operation without explicit GO and approved plan digest.
Runs the production CLI inside a separately provisioned maintenance container, never starts a game instance.
"""
import argparse, hashlib, json, os, runpy, sqlite3, subprocess, sys
from pathlib import Path
r=runpy.run_path(str(Path(__file__).with_name('bridge-031-review.py')))
review,need,digest,LIVE,STAGE,opendb,store=[r[k] for k in ('review','need','digest','LIVE','STAGE','opendb','store')]

def main(lab, plan, pin, cli_sha, confirm, after_imports=False):
    need(r['BATCH'] != 'f910a4c65c1bb52aa9a0824e36c594e3a2931a383dfc358edb6441ae4eb49669', 'WITHDRAWN intermediate batch: no production action allowed')
    need(confirm=='GO-REMOVE-0.3.0' and plan.resolve(strict=True)==plan and digest(plan)==pin,'GO or plan pin missing'); conf=json.loads(plan.read_text()); need(json.loads(json.dumps(review(lab, imported=after_imports)))==conf,'inventory, history or reviewed runs changed'); need(all(t['latest'] and t['latest']['status'] in ('completed','failed') for t in conf['rows']),'not all targets actually tested'); need(all(t['verified_run'] or t['action']=='uninstall' for t in conf['rows']),'unreviewed action')
    name='mcs-bridge-031-maint'; exe='/opt/window/bridge-artifact'; cmd=lambda *args: subprocess.check_output([str(a) for a in args],text=True)
    def stopped(): need(cmd('docker','inspect','mcs','--format','{{.State.Running}}').strip()=='false','production running')
    stopped(); i=json.loads(cmd('docker','inspect',name))[0]; mounts={v['Destination']:v for v in i['Mounts'] if v['Type']=='bind'}; expect={'/data':LIVE,'/packages':STAGE/'packages','/data/bridge-validation/seeds':lab/'data/bridge-validation/seeds',exe:lab/'bin/bridge-artifact','/opt/mcs-validation-player/probe':lab/'bin/probe'}
    need(i['State']['Running'] and i['Config']['Labels'].get('com.docker.compose.project')=='mcs-bridge-031-maint' and i['HostConfig']['NetworkMode']=='none' and i['HostConfig']['ReadonlyRootfs'] and not i['HostConfig']['Privileged'] and set(mounts)==set(expect) and all(Path(mounts[k]['Source'])==v and mounts[k]['RW']==(k=='/data') for k,v in expect.items()),'incorrect maintenance namespace/mounts'); need(digest(expect[exe])==cli_sha==conf['executables']['bridge-artifact'],'wrong reviewed maintenance CLI'); need(cmd('docker','exec',name,'sha256sum',exe).split()[0]==cli_sha,'container CLI mismatch'); need(cmd('docker','exec',name,'sha256sum','/opt/mcs-validation-player/probe').split()[0]==digest(lab/'bin/probe'),'probe mismatch')
    def call(*args,check=True):
        stopped(); p=subprocess.run(['docker','exec',name,exe,*map(str,args)],text=True,stdout=subprocess.PIPE,stderr=subprocess.PIPE); print(args[0],p.returncode,p.stderr[-1000:],flush=True)
        if check: need(p.returncode==0,f'CLI {args} failed; STOP and reconcile')
        return p
    # Snapshot SQLite using its backup interface. This is an external window audit archive,
    # not a substitute installer, and never feeds rows back into a publisher.
    archive=lab/('window-'+pin[:12]); 
    if after_imports: need(archive.resolve(strict=True)==archive and {p.name for p in archive.iterdir()}=={'bridge-validation.sqlite3','compatibility.sqlite3','snapshot-digests.json'}, 'not original archive-only checkpoint')
    else: archive.mkdir(mode=0o700)
    original={}
    for p in (LIVE/'state/bridge-validation.sqlite3',LIVE/'bridge-artifacts/compatibility.sqlite3'):
        if after_imports:
            expect=json.loads((archive/'snapshot-digests.json').read_bytes())[p.name]; need(digest(archive/p.name)==expect, 'prior snapshot changed'); live=opendb(p); prev=opendb(archive/p.name); tables=['runs','targets','auto_jobs','auto_runs'] if p.name.startswith('bridge-validation') else ['evidence']; need(all(sorted(live.execute('select * from '+tbl))==sorted(prev.execute('select * from '+tbl)) for tbl in tables), 'not an exact no-run checkpoint'); live.close(); prev.close(); continue
        src=opendb(p); dst=sqlite3.connect(archive/p.name); src.backup(dst); dst.close(); src.close(); original[p.name]=digest(archive/p.name)
    if not after_imports: (archive/'snapshot-digests.json').write_text(json.dumps(original))
    snap=opendb(archive/'bridge-validation.sqlite3'); old_runs=dict(snap.execute('select id,data from runs')); snap.close(); need(len(old_runs)==conf['old_history_count'] and len(old_runs)+7+len(conf['supplemental'])<256,'review journal retention policy before any runs'); manifests=r['load'](STAGE/'batch.json')
    for m in ([] if after_imports else manifests):
        pkg=Path('/packages')/m['artifact_id']; call('import-offline','/data',pkg/'manifest.json',pkg/m['file'],m['artifact_id'],m['sha256'])
    actions=[]
    for t in conf['rows']:
        # Reproduce every real trial in the live owner store. Refuse to turn infrastructure
        # errors or isolated/production outcome disagreement into a destructive decision.
        v=call('verify-offline','/data',t['new_id'],t['new_sha'],t['mc_version'],t['loader'],t['loader_version'],check=False); rep=json.loads(v.stdout); need(rep['status'] in ('completed','failed') and rep.get('elapsed_ms') is not None and rep['source']=='production' and rep['artifact_id']==t['new_id'] and rep['sha256']==t['new_sha'] and all(rep[k]==t[k] for k in ('mc_version','loader','loader_version')),'not a real completed observation'); (archive/(rep['id']+'.json')).write_text(v.stdout); ok=v.returncode==0; need(ok==(t['action']=='upgrade'),'verdict changed: STOP for re-review'); db=opendb(LIVE/'bridge-artifacts/compatibility.sqlite3'); expected=db.execute('select criteria,passed from evidence where id=? and sha=? and mc=? and loader=? and build=?',(t['new_id'],t['new_sha'],t['mc_version'],t['loader'],t['loader_version'])).fetchall(); db.close(); need(expected==[(conf['criteria'],int(ok))],'live publication missing or wrong criteria');
        if ok:
            selected=json.loads(call('--store','/data/bridge-artifacts','select-preferred',t['loader'],t['mc_version'],t['loader_version'],t['java_major']).stdout); need(selected['artifact_id']==t['new_id'] and selected['sha256']==t['new_sha'],'selector disagreement')
        actions.append((t,ok))
    for t,ok in actions:
        args=('/data',t['instance'],t['old_id'],t['old_sha']); call('upgrade-offline',*args,t['new_id'],t['new_sha']) if ok else call('uninstall-offline',*args)
    for k,h in conf['old_store'].items(): call('retire-offline','check','/data',k,h)
    for k,h in conf['old_store'].items(): call('retire-offline','apply','/data',k,h)
    need(store(LIVE/'bridge-artifacts')=={m['artifact_id']:m for m in manifests} and not store(LIVE/'bridge-validation/candidates'),'unexpected final store'); have={t['instance'] for t,ok in actions if ok}; root=LIVE/'instances'
    for pattern in ('*/mods/mcs-bridge-companion.jar','*/.mcs/bridge-install.json'): need({p.parents[1].name for p in root.glob(pattern)}==have,'unexpected installed set')
    for t,ok in actions:
        p=root/t['instance']; need((p/'.mcs/bridge-disabled').exists()==(not ok),'disabled status mismatch');
        if ok: need(digest(p/'mods/mcs-bridge-companion.jar')==t['new_sha'] and r['load'](p/'.mcs/bridge-install.json')['artifact_id']==t['new_id'],'receipt drift')
    current=opendb(LIVE/'state/bridge-validation.sqlite3'); runs=dict(current.execute('select id,data from runs')); current.close(); need(all(runs.get(k)==v for k,v in old_runs.items()) and len(runs)==len(old_runs)+len(actions),'history mismatch');
    before=opendb(archive/'bridge-validation.sqlite3'); after=opendb(LIVE/'state/bridge-validation.sqlite3');
    for table in ('auto_jobs','auto_runs','targets'): need(sorted(before.execute('select * from '+table))==sorted(after.execute('select * from '+table)),f'historical {table} changed')
    before.close(); after.close(); need(set(conf['protected_backups'])<={p.name for p in (LIVE/'backups').iterdir()},'backup missing'); print('Catalog/receipts/history verified. Service left stopped. No backup deletion performed. Preserve mixed rollback trees; separately review Bridge-only new backup pairs.')

if __name__=='__main__':
    p=argparse.ArgumentParser(description=__doc__); p.add_argument('lab',type=Path);p.add_argument('plan',type=Path);p.add_argument('--plan-sha256',required=True);p.add_argument('--cli-sha256',required=True);p.add_argument('--confirm',required=True);p.add_argument('--resume-after-imports',action='store_true',help='only at the reverified all-50-imported / no run or receipt changes checkpoint');a=p.parse_args();main(a.lab,a.plan,a.plan_sha256,a.cli_sha256,a.confirm,a.resume_after_imports)
