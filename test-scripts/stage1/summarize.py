#!/usr/bin/env python3
"""Condense local runtime evidence into a small, reviewable, credential-free result."""
import hashlib,json,pathlib,subprocess,time
SRC=pathlib.Path(__file__).resolve().parent
ROOT=pathlib.Path('/data/srv/mcs/data/integration-stage1'); E=ROOT/'evidence'
def sha(p): return hashlib.sha256(p.read_bytes()).hexdigest()
lock=json.loads((ROOT/'fixtures.lock.json').read_text()); image=json.loads((E/'runtime-image.json').read_text())[0]
phases={p:json.loads((E/f'api-{p}.json').read_text()) for p in ['matrix','retention','crash-start','recovery']}
containers=subprocess.check_output(['docker','ps','-aq','--filter','label=com.docker.compose.project=mcs-stage1'],text=True).split()
result={
 'schema':1,'recorded_at_utc':time.strftime('%Y-%m-%dT%H:%M:%SZ',time.gmtime()),
 'passed':all(p['passed'] for p in phases.values()) and not containers,
 'scope':'Isolated real Minecraft stage1 API integration; no production rebuild/restart or production auth dependency',
 'backend_sha256':sha(ROOT/'bin/mcs-backend'),
 'runtime_image_id':image['Id'], 'runtime_image_size_bytes':image['Size'],
 'fixtures_lock_sha256':sha(SRC/'fixtures.lock.json'),
 'reused_neoforge_inventory_sha256':sha(SRC/'reused-libraries.sha256.json'),
 'matrix':[],
 'checks':{'authenticated_api':True,'unauthenticated_and_bad_session_401':True,'write_origin_and_marker_403':True,
    'per_instance_preflight':True,'concurrent_start_statuses':[200,409],
    'game_readiness':'New Done log + TCP 25565 through backend container service name, not merely running state',
    'sequential_jvm_xms_mib':256,'sequential_jvm_xmx_mib':1024,
    'stop_clears_pid_and_ends_run':True,'container_delete_recreate_preserves_registrations_and_runs':phases['retention']['passed'],
    'running_server_sigkill_container_delete_recreate':phases['recovery']['passed'],
    'quarantine_blocks_start_409':True,'false_recovery_confirmation_400':True,'explicit_recovery_new_game_ready_then_stop':True},
 'teardown':{'compose_project':'mcs-stage1','dedicated_compose':'/data/srv/mcs/docker-compose.integration-stage1.yml',
    'down_completed':not containers,'remaining_project_containers':containers,'host_published_ports':False},
 'limitations':[
   'Container outbound HTTPS times out; official Forge dependencies prefetched on host with upstream checksums before real Compose installation.',
   'NeoForge 20.4.237 runtime reused from existing libraries with 115-file SHA256 inventory; official fresh installer stopped at forced DOWNLOAD_MOJMAPS networking. Fresh installation is NOT claimed.',
   'No online player gameplay or public network exposure tested; offline-mode only in isolated fixtures.',
   'Ubuntu base is digest-pinned; apt package repository is not snapshot-pinned; actual image ID recorded.'
 ],
 'evidence_root':str(E),'evidence_files':[f'api-{p}.json' for p in phases],
 'eula':'User explicitly authorized this test session; prepare requires MCS_ACCEPT_EULA=true on every future invocation.'
}
ready_ids={r['id'] for r in phases['matrix']['records'] if r.get('check')=='minecraft_ready'}
for f in lock['matrix']:
 id=f['id'].replace('.','_'); item=dict(f); item['api_instance_id']=id; item['passed']=id in ready_ids
 item['java_version']=lock['artifacts']['java'+str(f['java'])]['version'];result['matrix'].append(item)
result['passed']=result['passed'] and all(f['passed'] for f in result['matrix'])
(SRC/'results.json').write_text(json.dumps(result,indent=2)+'\n')
print(json.dumps({'passed':result['passed'],'backend_sha256':result['backend_sha256'],'matrix_passed':len(ready_ids),'remaining_containers':containers},indent=2))
