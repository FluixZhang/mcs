#!/usr/bin/env python3
"""Run ONLY through dedicated Compose client service (no published API port)."""
import concurrent.futures, json, pathlib, socket, sys, time, urllib.error, urllib.request
from http.cookies import SimpleCookie

ROOT=pathlib.Path('/stage1'); BASE='http://mcs-stage1-backend:8080'; evidence=ROOT/'evidence'
phase=sys.argv[1] if len(sys.argv)>1 else 'matrix'; records=[]
fixtures=json.loads((ROOT/'fixtures.lock.json').read_text())['matrix']
def iid(f): return f['id'].replace('.','_')
DEFAULT_SESSION=object()
session=None
def call(method,path,payload=None,cookie=DEFAULT_SESSION,origin='http://mcs-stage1.test',marker=True):
    headers={}
    global session
    if cookie is DEFAULT_SESSION: cookie=session
    if cookie is not None: headers['Cookie']='mcs_session='+cookie
    if method!='GET':
        if origin is not None: headers['Origin']=origin
        if marker: headers['X-MCS-Request']='1'
    data=None if payload is None else json.dumps(payload).encode()
    if data is not None: headers['Content-Type']='application/json'
    req=urllib.request.Request(BASE+path,data=data,headers=headers,method=method)
    try:
        with urllib.request.urlopen(req,timeout=100) as r:
            status=r.status; raw=r.read()
            if path=='/api/auth/login' and status==200:
                jar=SimpleCookie(); jar.load(r.headers.get('Set-Cookie',''))
                c=jar.get('mcs_session')
                assert c and c.value and c['httponly'] and not c['domain'] and c['path']=='/', 'invalid session cookie'
                assert c['samesite'].lower()=='strict' and int(c['max-age'])==43200, 'invalid session policy'
                session=c.value
    except urllib.error.HTTPError as e: status=e.code; raw=e.read()
    try: body=json.loads(raw)
    except Exception: body=raw.decode(errors='replace')
    record={'method':method,'path':path,'status':status}
    if not path.startswith('/api/auth/'):
        record['body']=body
    records.append(record)
    return status,body

def expect(code,response):
    assert response[0]==code, response
    return response[1]
def detail(id): return expect(200,call('GET','/api/instances/'+id))
def wait_api():
    deadline=time.monotonic()+60
    while time.monotonic()<deadline:
        try:
            if call('GET','/api/health',cookie=None)[0]==200: return
        except Exception: pass
        time.sleep(1)
    raise AssertionError('API not available')
def ready(id,runs,prior_logs):
    deadline=time.monotonic()+240
    while time.monotonic()<deadline:
        fresh=set(runs.glob('*.log'))-prior_logs
        assert len(fresh)<=1, ('multiple new process logs',id,fresh)
        data=next(iter(fresh)).read_text(errors='replace') if fresh else ''
        if 'Done (' in data:
            try:
                with socket.create_connection(('mcs-stage1-backend',25565),timeout=2): pass
                records.append({'check':'minecraft_ready','id':id,'done_log':True,'tcp_port':25565})
                print('READY',id,flush=True); return
            except OSError: pass
        d=detail(id)
        if d['metadata']['state'] not in ('running','starting'):
            raise AssertionError(('process exited before Minecraft Done',id,d,data[-6000:]))
        time.sleep(2)
    raise AssertionError(('Minecraft ready timeout',id,data[-6000:]))
def start_ready(f,concurrent=False):
    id=iid(f); runs=ROOT/'instances'/f['id']/'.mcs/runs'; prior_logs=set(runs.glob('*.log'))
    path='/api/instances/'+id+'/start'
    if concurrent:
        with concurrent_futures.ThreadPoolExecutor(max_workers=2) as pool:
            results=list(pool.map(lambda _:call('POST',path),range(2)))
        assert sorted(r[0] for r in results)==[200,409],results
        records.append({'check':'concurrent_start_single_owner','id':id,'codes':sorted(r[0] for r in results)})
    else: expect(200,call('POST',path))
    ready(id,runs,prior_logs)

def stop(id):
    expect(200,call('POST','/api/instances/'+id+'/stop'))
    deadline=time.monotonic()+90
    while time.monotonic()<deadline:
        d=detail(id)
        if d['metadata']['state']=='stopped':
            assert d['metadata'].get('pid') is None,d
            return
        time.sleep(1)
    raise AssertionError(('stop timeout',id,d))
concurrent_futures=concurrent.futures
try:
    username=sys.stdin.readline().rstrip('\n')
    password=sys.stdin.readline().rstrip('\n')
    assert username and password, 'provide generated fixture credentials on stdin'
    wait_api()
    credentials={'username':username,'password':password}
    if phase=='matrix':
        expect(401,call('POST','/api/auth/login',{**credentials,'password':'incorrect-stage1-password'}))
        expect(403,call('POST','/api/auth/login',credentials,marker=False))
    actor=expect(200,call('POST','/api/auth/login',credentials))
    assert actor['username']==username and actor['sub']
    expect(200,call('GET','/api/health'))
    assert expect(200,call('GET','/api/auth/me'))==actor
    if phase=='matrix':
        expect(401,call('GET','/api/instances',cookie=None))
        expect(401,call('GET','/api/instances',cookie='wrong'))
        expect(204,call('POST','/api/auth/logout'))
        expect(401,call('GET','/api/auth/me'))  # Replaying the revoked cookie must fail.
        session=None
        assert expect(200,call('POST','/api/auth/login',credentials))==actor
        expect(403,call('POST','/api/instances',{},origin='http://evil.invalid'))
        expect(403,call('POST','/api/instances',{},origin=None))
        expect(403,call('POST','/api/instances',{},marker=False))
        current=expect(200,call('GET','/api/instances')); existing={x['metadata']['id'] for x in current}
        for f in fixtures:
            id=iid(f); loader=f['loader']; path='server.jar'; kind='jar'
            if loader=='forge': path='forge-1.12.2-14.23.5.2860.jar'
            if loader=='neoforge': kind='args_file'; path='libraries/net/neoforged/neoforge/20.4.237/unix_args.txt'
            request={'id':id,'name':'Stage1 '+f['id'],'mc_version':f['mc'],'loader':None if loader=='vanilla' else loader,
                'instance_dir':'/stage1/instances/'+f['id'],'java_path':f"/stage1/runtimes/java/{f['java']}/bin/java",
                'entrypoint':{'kind':kind,'path':path},'min_memory_mb':256,'max_memory_mb':1024}
            if id not in existing: expect(201,call('POST','/api/instances',request))
            pre=expect(200,call('GET','/api/instances/'+id+'/preflight')); assert pre['passed'],pre
            start_ready(f,concurrent=True)
            stop(id)
            runs=expect(200,call('GET','/api/instances/'+id+'/runs'))
            assert runs and runs[0]['ended_at'] and runs[0]['actor_sub']==actor['sub'],runs
            assert len([r for r in runs if not r['ended_at']])==0,runs
            print('PASS MATRIX',id,flush=True)
        registered=expect(200,call('GET','/api/instances')); assert len(registered)==5,registered
    elif phase=='retention':
        registered=expect(200,call('GET','/api/instances')); assert {x['metadata']['id'] for x in registered}=={iid(f) for f in fixtures},registered
        for f in fixtures:
            d=detail(iid(f)); assert d['metadata']['state']=='stopped' and not d['recovery_required'],d
            assert expect(200,call('GET','/api/instances/'+iid(f)+'/runs'))
        print('PASS registration and runs persist after backend recreation',flush=True)
    elif phase=='crash-start':
        start_ready(fixtures[0]); print('READY for forced backend container removal',flush=True)
    elif phase=='recovery':
        id=iid(fixtures[0]); d=detail(id); assert d['recovery_required'],d
        expect(409,call('POST','/api/instances/'+id+'/start'))
        expect(400,call('POST','/api/instances/'+id+'/recover',{'confirm_stopped':False}))
        recovered=expect(200,call('POST','/api/instances/'+id+'/recover',{'confirm_stopped':True}))
        assert not recovered['recovery_required'],recovered
        start_ready(fixtures[0]); stop(id)
        runs=expect(200,call('GET','/api/instances/'+id+'/runs')); assert all(r['ended_at'] for r in runs),runs
        print('PASS quarantined run, explicit recovery, restart and stop',flush=True)
    else: raise ValueError('unknown phase')
    expect(204,call('POST','/api/auth/logout'))
    result={'phase':phase,'passed':True,'records':records}
except Exception as e:
    result={'phase':phase,'passed':False,'error':repr(e),'records':records}
    raise
finally:
    evidence.mkdir(exist_ok=True); (evidence/f'api-{phase}.json').write_text(json.dumps(result,indent=2)+'\n')
