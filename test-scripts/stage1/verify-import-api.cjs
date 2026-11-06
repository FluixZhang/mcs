// Integration test client only. All archive materialization/Java installer work runs inside MCS Docker.
const fs = require('node:fs');
const assert = require('node:assert/strict');
const base = process.env.MCS_URL || 'https://mc.kczhang.x';
const evidenceDir = process.env.EVIDENCE_DIR || '/data/srv/build/mcs/test-data/integration-import';
const sample = process.env.CF_SAMPLE || `${evidenceDir}/create-astral-2.1.5b.zip`;
const pause = ms => new Promise(r=>setTimeout(r,ms));
async function sessionFromBrowser() {
  if(process.env.MCS_TEST_SESSION) return process.env.MCS_TEST_SESSION;
  const pages=await(await fetch('http://127.0.0.1:9222/json')).json();
  const ws=new WebSocket(pages.find(p=>p.type==='page').webSocketDebuggerUrl);
  await new Promise(r=>ws.addEventListener('open',r,{once:true}));
  const result=await new Promise((resolve,reject)=>{ws.addEventListener('message',e=>{const m=JSON.parse(e.data);if(m.id===1) m.error?reject(m.error):resolve(m.result);});ws.send(JSON.stringify({id:1,method:'Network.getCookies',params:{urls:[base]}}));});
  ws.close();return result.cookies.find(c=>c.name==='auth_session')?.value;
}
(async()=>{
  const session=await sessionFromBrowser();assert(session,'Provide an authenticated test session');
  const request=async(path,{method='GET',body,headers={}}={})=>{
    const response=await fetch(base+path,{method,body,headers:{Cookie:`auth_session=${session}`,Origin:base,'X-MCS-Request':'1',...headers},redirect:'manual'});
    const text=await response.text();let data;try{data=JSON.parse(text);}catch{data={error:text.slice(0,300)};}
    return {status:response.status,data};
  };
  const json=(path,data)=>request(path,{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(data)});
  const poll=async(kind,id,timeout=300000)=>{
    const start=Date.now();let lastStage='',snapshot;
    while(Date.now()-start<timeout){const r=await request(`/api/${kind}/${id}`);assert.equal(r.status,200,JSON.stringify(r));snapshot=r.data;
      if(snapshot.stage!==lastStage){console.log(kind,id.slice(0,8),snapshot.status,snapshot.stage,snapshot.progress);lastStage=snapshot.stage;}
      if(['succeeded','failed','cancelled'].includes(snapshot.status))return snapshot;
      await pause(600);
    }throw new Error(`Timeout ${kind}/${id}: ${JSON.stringify(snapshot)}`);
  };
  assert.equal((await request('/api/me')).status,200);
  const bytes=fs.readFileSync(sample);
  const uploaded=await request('/api/imports',{method:'POST',headers:{'Content-Type':'application/zip','X-MCS-Filename':encodeURIComponent('Create Astral v2.1.5b.zip')},body:bytes});
  assert.equal(uploaded.status,202,JSON.stringify(uploaded));
  const local=await poll('imports',uploaded.data.id);assert.equal(local.status,'succeeded',JSON.stringify(local));
  const a=local.result;
  assert.equal(a.mc_version,'1.18.2');assert.equal(a.java_major,17);assert.equal(a.loader,'fabric');assert(a.mod_count>0);assert(a.suggested_id);assert.equal(a.pack_version,'v2.1.5b');
  assert(a.source && String(a.source.project_id)==='681792' && String(a.source.version_id)==='8718266','Uploaded archive must match the actual CF published release by hash: '+JSON.stringify(a.source));
  assert.equal(a.resource?.role,'server',JSON.stringify(a.resource));
  assert.equal(String(a.resource?.installed?.file_id),'8718267',JSON.stringify(a.resource));
  assert.equal(String(a.resource?.selected_release_id),'8718266',JSON.stringify(a.resource));
  assert.equal(String(a.resource?.uploaded_file_id),'8718266',JSON.stringify(a.resource));
  assert(local.logs.some(l=>l.stage==='extraction')&&local.logs.some(l=>l.stage==='java')&&local.logs.some(l=>l.stage==='provider_match'));
  const remoteStart=await json('/api/imports/remote',{provider:'curseforge',project_id:'681792',version_id:'8718266'});assert.equal(remoteStart.status,202,JSON.stringify(remoteStart));
  const remote=await poll('imports',remoteStart.data.id);assert.equal(remote.status,'succeeded',JSON.stringify(remote));
  for(const key of ['name','pack_version','mc_version','loader','loader_version','java_major','format','mod_count'])assert.deepEqual(remote.result[key],a[key],`Preview parity: ${key}`);
  const { zipSync, strToU8 } = require('../../mcs-web/node_modules/fflate');
  const bad=await request('/api/imports',{method:'POST',headers:{'Content-Type':'application/zip'},body:zipSync({'../escape.txt':strToU8('not allowed')})});
  assert.equal(bad.status,202,JSON.stringify(bad));
  const rejected=await poll('imports',bad.data.id);assert.equal(rejected.status,'failed','Unsafe ZIP must fail');
  const invalid=await json('/api/installations',{import_id:local.id,name:'bad id',instance_id:'../escape'});assert.equal(invalid.status,400,JSON.stringify(invalid));
  const evidence={sample:{project_id:'681792',version_id:'8718266',bytes:bytes.length},local,remote,unsafeArchive:{status:rejected.status,error:rejected.error},previewParity:true,invalidIdRejected:true};
  if(process.env.INSTALL==='1'){
    const installed=[];
    const suffix=Date.now().toString(36);
    for(const [kind,job] of [['upload',local],['remote',remote]]){
      const instance_id=`verify-${kind}-${suffix}`;
      const start=await json('/api/installations',{import_id:job.id,name:`验收 ${kind} Create Astral`,instance_id,agree_eula:false});assert.equal(start.status,202,JSON.stringify(start));
      const result=await poll('installations',start.data.id,900000);
      fs.mkdirSync(evidenceDir,{recursive:true});fs.writeFileSync(`${evidenceDir}/${kind}-installation.json`,JSON.stringify(result,null,2));
      assert.equal(result.status,'succeeded',JSON.stringify(result));
      const actual=await request(`/api/instances/${instance_id}`);assert.equal(actual.status,200,JSON.stringify(actual));
      assert.equal(actual.data.metadata.state,'stopped');assert.equal(actual.data.metadata.mc_version,'1.18.2');
      assert(actual.data.metadata.modpack_info,'Provider provenance must survive durable registration');
      const runs=await request(`/api/instances/${instance_id}/runs`);assert.equal(runs.status,200);assert.equal(runs.data.length,0,'Install must not launch MC');
      const duplicate=await json('/api/installations',{import_id:job.id,name:'Duplicate rejected',instance_id});assert.equal(duplicate.status,409,JSON.stringify(duplicate));
      installed.push(actual.data);
    }
    assert.deepEqual(installed[0].metadata.modpack_info,installed[1].metadata.modpack_info,'Delivered provenance parity');
    assert.equal(installed[0].metadata.loader,installed[1].metadata.loader);
    const normalizedArgs=m=>m.launch_spec.jvm_args.map(arg=>arg.replaceAll(m.instance_dir,'<INSTANCE>'));
    assert.deepEqual(normalizedArgs(installed[0].metadata),normalizedArgs(installed[1].metadata),'Delivered launch-argument parity');
    evidence.installed=installed;evidence.deliveryParity=true;
  }
  fs.mkdirSync(evidenceDir,{recursive:true});fs.writeFileSync(`${evidenceDir}/results.json`,JSON.stringify(evidence,null,2));
  console.log(JSON.stringify({previewParity:true,deliveryParity:evidence.deliveryParity||false,mc:a.mc_version,java:a.java_major,mods:a.mod_count,source:a.source,instanceIds:evidence.installed?.map(i=>i.metadata.id)},null,2));
})().catch(error=>{console.error(error);process.exitCode=1;});
