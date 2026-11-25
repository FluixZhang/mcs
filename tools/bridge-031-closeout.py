#!/usr/bin/env python3
"""List or (after GO and a successful migration) remove only this window's verified old-Bridge pairs. Never glob-delete."""
import argparse, contextlib, fcntl, hashlib, json, os, runpy, sqlite3, subprocess
from pathlib import Path
v=runpy.run_path(str(Path(__file__).with_name('bridge-031-review.py'))); LIVE,STAGE,need,digest,load,store=[v[k] for k in ('LIVE','STAGE','need','digest','load','store')]

def check(c):
    need(v['BATCH']!='f910a4c65c1bb52aa9a0824e36c594e3a2931a383dfc358edb6441ae4eb49669' and digest(STAGE/'batch.json')==c['batch']==v['BATCH'],'withdrawn/changed stage'); new={m['artifact_id']:m for m in load(STAGE/'batch.json')}; need(len(new)==50 and store(LIVE/'bridge-artifacts')==new and not store(LIVE/'bridge-validation/candidates'),'live store not cut over'); rows=c['rows']; need({t['instance'] for t in rows}==v['w']['IDS'] and len(rows)==7 and len(c['old_store'])==50,'unexpected inventory'); refs={t['instance'] for t in rows if t['action']=='upgrade'}; root=LIVE/'instances'; b=LIVE/'backups'; need(b.resolve()==b,'redirected backups root'); paths={};
    for pattern in ('*/mods/mcs-bridge-companion.jar','*/.mcs/bridge-install.json'): need({p.parents[1].name for p in root.glob(pattern)}==refs,'receipt set changed')
    def bundle(name,ident,sha,instance=None):
        p=b/name;need(p.parent==b and p.resolve(strict=True)==p and p.is_dir() and not os.path.ismount(p),'invalid generated backup'); m=load(p/'manifest.json'); basename=m['file'];need(Path(basename).name==basename and basename.endswith('.jar') and (m['artifact_id'],m['sha256'],m['bridge_version'])==(ident,sha,'0.3.0') and digest(p/basename)==sha,'old backup pin mismatch'); members={basename,'manifest.json'}
        if instance:
            receipt=load(p/'bridge-install.json'); need((receipt['instance_id'],receipt['artifact_id'],receipt['sha256'])==(instance,ident,sha),'old backup receipt changed');members.add('bridge-install.json')
        need({f.name for f in p.iterdir()}==members and name not in c['protected_backups'],'mixed/pre-existing backup cannot be removed'); paths[p]=members
    for k,h in c['old_store'].items(): bundle(f'bridge-retire-{k}-{h}',k,h)
    for t in rows:
        k=t['instance']; p=root/k; need(c['old_store'][t['old_id']]==t['old_sha'],'pinned receipt/store mismatch');
        if k in refs:
            m=load(p/'.mcs/bridge-install.json'); need(m['artifact_id']==t['new_id'] and digest(p/'mods/mcs-bridge-companion.jar')==m['sha256']==t['new_sha'] and not (p/'.mcs/bridge-disabled').exists(),'upgrade incomplete'); name=f"bridge-upgrade-{k}-{t['new_sha']}"
        else:
            need((p/'.mcs/bridge-disabled').is_file(),'uninstall incomplete'); name=f"bridge-uninstall-{k}-{t['old_sha']}"
        bundle(name,t['old_id'],t['old_sha'],k)
    need({p.name for p in b.iterdir()}==set(c['protected_backups'])|{p.name for p in paths},'unexplained backup tree; no cleanup');return paths

if __name__=='__main__':
    p=argparse.ArgumentParser(description=__doc__);p.add_argument('plan',type=Path);p.add_argument('--audit-dir',type=Path,required=True);p.add_argument('--plan-sha256',required=True);p.add_argument('--confirm',choices=['GO-REMOVE-WINDOW-BRIDGE-PAIRS']);a=p.parse_args();need(digest(a.plan)==a.plan_sha256,'plan pin mismatch'); c=load(a.plan)
    with contextlib.ExitStack() as stack:
        if a.confirm:
            need(subprocess.check_output(['docker','inspect','mcs','--format','{{.State.Running}}'],text=True).strip()=='false','production running');
            for rel in ('state/mcs.supervisor.lock','instances/.mcs-supervisor.lock','bridge-artifacts/.artifact-operation-lock','bridge-validation/candidates/.artifact-operation-lock'):
                f=LIVE/rel;need(f.resolve(strict=True)==f,'redirected lock');fp=stack.enter_context(f.open('rb'));fcntl.flock(fp,fcntl.LOCK_EX|fcntl.LOCK_NB)
        audit=a.audit_dir; need(audit.resolve(strict=True)==audit and audit.name=='window-'+a.plan_sha256[:12] and audit.parent.parent==Path('/data/srv/mcs-operation-tests'),'wrong audit snapshot'); pins=load(audit/'snapshot-digests.json'); need(set(pins)=={'bridge-validation.sqlite3','compatibility.sqlite3'} and all(digest(audit/k)==h for k,h in pins.items()),'archive integrity failed'); old=v['opendb'](audit/'bridge-validation.sqlite3'); old_rows=dict(old.execute('select id,data from runs')); need(len(old_rows)==c['old_history_count'] and hashlib.sha256(json.dumps(sorted(old_rows.items()),ensure_ascii=False).encode()).hexdigest()==c['old_history_sha256'],'not the approved historical snapshot'); live=v['opendb'](LIVE/'state/bridge-validation.sqlite3'); rows=dict(live.execute('select id,data from runs')); need(all(rows.get(k)==s for k,s in old_rows.items()),'historical reports lost');
        for tbl in ('auto_runs','auto_jobs','targets'): need(sorted(old.execute('select * from '+tbl))==sorted(live.execute('select * from '+tbl)),f'changed historical {tbl}');
        paths=check(c);print(f'{len(paths)} precisely scoped old Bridge-only backup trees; {len(c["protected_backups"])} other backup trees protected');
        if a.confirm:
            for directory,members in paths.items():
                for member in members: (directory/member).unlink()
                directory.rmdir()
            need({p.name for p in (LIVE/'backups').iterdir()}==set(c['protected_backups']),'backup postcondition failed');print('Window pairs removed only. Histories, archived relation DBs and other backups retained.')
