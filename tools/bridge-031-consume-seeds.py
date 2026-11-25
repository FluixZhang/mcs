#!/usr/bin/env python3
"""Consume exact operator-generated cold seed-only publications, copy privately and retry authoritative runs."""
import argparse, os, runpy, shutil, subprocess, sys, tempfile, time
from pathlib import Path
w=runpy.run_path(str(Path(__file__).with_name('bridge-031-window.py'))); need=w['need']; root=Path('/data/srv/mcs-operation-tests'); pin='a5e4f53dca1f28c7081a74cde6ec5ef5ff706c3839dd609a7825b861ac094d87'
if __name__=='__main__':
    p=argparse.ArgumentParser(description=__doc__);p.add_argument('lab',type=Path);p.add_argument('cold',type=Path);p.add_argument('instances',nargs='+');a=p.parse_args(); lab=a.lab; cold=a.cold
    need(all(v.resolve(strict=True)==v and v.parent==root for v in (lab,cold)) and lab.name.startswith('bridge-031.') and cold.name.startswith('bridge-031-cold.'),'invalid roots'); rows=[t for t in w['inventory']() if t['instance'] in a.instances]; need(len(rows)==len(set(a.instances)),'unknown instance'); deadline=time.monotonic()+1500; failures=[]
    while rows:
        need(time.monotonic()<deadline,'timeout waiting for '+str([t['instance'] for t in rows])); did=False
        for t in rows[:]:
            rel=Path(t['loader'],t['mc_version'],t['loader_version']); src=cold/'seeds'/rel; dest=lab/'data/bridge-validation/seeds'/rel
            if not src.exists(): continue
            need(src.resolve(strict=True)==src and not dest.exists() and {p.name for p in src.iterdir()}=={'libraries','java','eula.txt'},'unexpected or already present seed; inspect before retry'); libs=src/'libraries'; need(libs.resolve(strict=True)==libs and all(not x.is_symlink() and (x.is_dir() or x.is_file()) for x in libs.rglob('*')),'nonregular seed library'); java=Path(os.readlink(src/'java')).relative_to('/data/srv/mcs/data/runtimes/java'); runtime=lab/'data/runtimes/java'/java; need(runtime.is_file() and runtime.resolve()==runtime and java.parts[-2:]==('bin','java') and java.parts[0].startswith('temurin-'+str(t['java_major'])+'-'),'unapproved JVM'); need((src/'eula.txt').read_bytes()==b'eula=true\n','unexpected seed EULA'); dest.parent.mkdir(parents=True,exist_ok=True); need(dest.parent.resolve()==dest.parent,'redirected parent')
            with tempfile.TemporaryDirectory(dir=lab) as tmp:
                work=Path(tmp)/'ready';work.mkdir();shutil.copytree(libs,work/'libraries');shutil.copy2(src/'eula.txt',work/'eula.txt');(work/'java').symlink_to(Path('/data/runtimes/java')/java); work.rename(dest)
            print('private official seed ready:',rel,flush=True); did=True; rows.remove(t); rc=subprocess.run([sys.executable,Path(__file__).with_name('bridge-031-window.py'),'--lab',lab,'--batch-pin',pin,'--instance',t['instance']]).returncode
            if rc: failures.append(t['instance'])
        if not did: time.sleep(3)
    print('Exact trials without complete pass:',failures,flush=True);sys.exit(bool(failures))
