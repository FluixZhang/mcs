// Runs against an explicitly selected test deployment. The optional lifecycle check
// starts a stopped instance and stops it again, using a second API client, not the UI.
const assert = require('node:assert/strict');
const { chromium } = require(process.env.PLAYWRIGHT_PATH || 'playwright');
const site = new URL(process.env.MCS_URL).origin;
const id = process.env.MCS_TEST_INSTANCE;
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
// Standard Minecraft Java status handshake, only when a game host was explicitly supplied.
async function gameReady(host, port = 25565) {
  const net = require('node:net');
  const ping = () => new Promise(resolve => {
    const socket = net.connect(port,host); let bytes = Buffer.alloc(0);
    const finish = v => {socket.destroy(); resolve(v);};
    socket.setTimeout(2000,()=>finish(null)); socket.on('error',()=>finish(null)); socket.on('end',()=>finish(null));
    socket.on('connect',()=>{const name=Buffer.from('localhost'), handshake=Buffer.from([0,47,name.length,...name,port>>8,port&255,1]); socket.write(Buffer.from([handshake.length,...handshake,1,0]));});
    socket.on('data', chunk=>{bytes=Buffer.concat([bytes,chunk]); if(bytes.length>1024*1024) return finish(null);
      let p=0; const vi=()=>{let n=0; for(let i=0;i<5 && p<bytes.length;i++){const b=bytes[p++];n|=(b&127)<<(7*i); if(!(b&128))return n;}return NaN;};
      vi(); if(vi()!==0)return; const len=vi(); if(len>=0 && bytes.length>=p+len){try {finish(JSON.parse(bytes.subarray(p,p+len)));} catch {finish(null);}}});
  });
  const end=Date.now()+150000; do {const status=await ping(); if(status?.version && status?.players) return status.version.name; await sleep(1000);} while(Date.now()<end);
  throw Error('Minecraft did not return a status response');
}
async function main() {
  assert.ok(id && process.env.MCS_TEST_USERNAME && process.env.MCS_TEST_PASSWORD, 'Missing explicit test instance or credentials');
  const browser = await chromium.launch({executablePath:process.env.CHROMIUM_EXECUTABLE_PATH,
    args:process.env.MCS_LOOPBACK_TLS_PIN ? [`--host-resolver-rules=MAP ${new URL(site).hostname} 127.0.0.1`, `--ignore-certificate-errors-spki-list=${process.env.MCS_LOOPBACK_TLS_PIN}`] : []});
  try {
    const page = await (await browser.newContext()).newPage();
    // Establish the origin without starting the workspace before login.
    await page.goto(`${site}/api/auth/me`);
    const loginStatus = await page.evaluate(async creds => (await fetch('/api/auth/login', {method:'POST', headers:{'Content-Type':'application/json','X-MCS-Request':'1'},body:JSON.stringify(creds)})).status,
      {username:process.env.MCS_TEST_USERNAME,password:process.env.MCS_TEST_PASSWORD});
    assert.equal(loginStatus,200,'fixture login');
    await page.evaluate(id => localStorage.setItem('mcs.selectedInstanceId',id), id);
    const reads = {}, frames = [], faults = [];
    page.on('request', r => { const path=new URL(r.url()).pathname; if(path.startsWith('/api/') && r.method()==='GET') reads[path]=(reads[path]||0)+1; });
    page.on('pageerror', e=>faults.push(e.message));
    page.on('websocket', socket=>{ if(new URL(socket.url()).pathname==='/api/workspace/stream') socket.on('framereceived', ({payload})=>{const s=JSON.parse(String(payload)); frames.push({selected:s.selected_instance_id,state:s.instances?.find(i=>i.metadata?.id===id)?.metadata?.state});}); });
    await page.goto(site); await page.getByRole('button',{name:'首页',exact:true}).waitFor({timeout:30000});
    await sleep(Number(process.env.MCS_IDLE_MS || 60000));
    console.log('Idle GETs:', JSON.stringify(reads), 'workspace frames:', frames.length);
    if (process.env.MCS_BASELINE==='1') return;
    assert.equal(reads['/api/workspace/snapshot'],1); assert.ok(frames.some(f=>f.selected===id));
    assert.ok(!Object.keys(reads).some(p=>p==='/api/instances'||p==='/api/operations/activity'||p.endsWith('/operations')),'legacy workspace polling detected');
    assert.deepEqual(faults,[]);
    if (process.env.MCS_TEST_LIFECYCLE!=='1') return;
    const ctl = await page.context().newPage(); await ctl.goto(`${site}/api/auth/me`);
    await page.bringToFront();
    const call = (path,body) => ctl.evaluate(async ({path,body})=>{const r=await fetch(path,body===undefined?{}:{method:'POST',headers:{'Content-Type':'application/json','X-MCS-Request':'1'},body:JSON.stringify(body)});return {status:r.status,data:await r.json().catch(()=>null)};},{path,body});
    const root='/api/instances/'+encodeURIComponent(id);
    const list=await call('/api/instances'); assert.equal(list.status,200);
    const [snap,global,scoped]=await Promise.all([call('/api/workspace/snapshot?instance_id='+encodeURIComponent(id)),call('/api/operations/activity'),call('/api/operations/activity?instance_id='+encodeURIComponent(id))]);
    assert.ok([snap,global,scoped].every(r=>r.status===200)); assert.equal(snap.data.selected_instance_id,id);
    assert.deepEqual(snap.data.global_activity,global.data); assert.deepEqual(snap.data.instance_activity,scoped.data);
    assert.ok(list.data.every(i=>!['running','starting','stopping'].includes(i.metadata.state)),'Another instance is active; skipping mutation');
    assert.equal(list.data.find(i=>i.metadata.id===id)?.metadata.state,'stopped');
    const waitFrame=async (state,start,limit=120000)=>{const end=Date.now()+limit; do {if(frames.slice(start).some(f=>f.selected===id && f.state===state))return;await sleep(250);}while(Date.now()<end);throw Error(`Missing ${state} WS update; observed ${JSON.stringify(frames.slice(start))}`);};
    let n=frames.length; const started=await call(root+'/start',{});
    assert.ok(started.status>=200 && started.status<300,`start HTTP ${started.status}: ${started.data?.message||''}`);
    try {
      await waitFrame('running',n); await page.getByRole('button',{name:'关停',exact:true}).waitFor();
      if(process.env.MCS_TEST_GAME_HOST) console.log('Game status:', await gameReady(process.env.MCS_TEST_GAME_HOST));
    }
    finally {
      n=frames.length; const stop=await call(root+'/lifecycle-action',{action:'stop',delay_seconds:0});
      assert.ok(stop.status>=200 && stop.status<300,`stop HTTP ${stop.status}: ${stop.data?.message||''}`);
      await waitFrame('stopped',n);
    }
    assert.deepEqual(faults,[]); console.log('External start/stop reflected:',id,frames.map(f=>f.state));
  } finally {
    const page=browser.contexts().flatMap(c=>c.pages()).find(p=>p.url().startsWith(site+'/'));
    await page?.evaluate(()=>fetch('/api/auth/logout',{method:'POST',headers:{'X-MCS-Request':'1'}}).then(()=>null)).catch(()=>{});
    await browser.close();
  }
}
main().catch(e=>{console.error(e.message);process.exitCode=1;});
