// Explicit deployment credentials. Optional MCS_TEST_MOD_SYNC=1 starts an information scan, never toggles or removes JARs.
const assert = require('node:assert/strict');
const {chromium} = require(process.env.PLAYWRIGHT_PATH || 'playwright');
const site = new URL(process.env.MCS_URL).origin, id=process.env.MCS_TEST_INSTANCE;
const root='/api/instances/'+encodeURIComponent(id), sleep=ms=>new Promise(r=>setTimeout(r,ms));
async function main(){
  assert.ok(id && process.env.MCS_TEST_USERNAME && process.env.MCS_TEST_PASSWORD);
  const browser=await chromium.launch({executablePath:process.env.CHROMIUM_EXECUTABLE_PATH,args:process.env.MCS_LOOPBACK_TLS_PIN?[`--host-resolver-rules=MAP ${new URL(site).hostname} 127.0.0.1`,`--ignore-certificate-errors-spki-list=${process.env.MCS_LOOPBACK_TLS_PIN}`]:[]});
  const ctx=await browser.newContext(), page=await ctx.newPage();
  try {
    await page.goto(site+'/api/auth/me');
    assert.equal(await page.evaluate(async creds=>(await fetch('/api/auth/login',{method:'POST',headers:{'X-MCS-Request':'1','Content-Type':'application/json'},body:JSON.stringify(creds)})).status,{username:process.env.MCS_TEST_USERNAME,password:process.env.MCS_TEST_PASSWORD}),200);
    await page.evaluate(id=>{localStorage.setItem('mcs.selectedInstanceId',id); sessionStorage.setItem('mcs.workspace.taskTab','mods');},id);
    const hits=[], frames=[], taskViews=[], faults=[];
    page.on('request',r=>{const u=new URL(r.url()); if(r.method()==='GET'&&u.pathname.startsWith('/api/'))hits.push(u.pathname+u.search);});
    page.on('response',async r=>{if(new URL(r.url()).pathname===root+'/mods/sync' && r.request().method()==='GET' && r.ok()) {const body=await r.json().catch(()=>null); if(body?.sync)taskViews.push(body.sync);}});
    page.on('websocket',ws=>{const path=new URL(ws.url()).pathname;if(path.startsWith(root+'/mods/'))ws.on('framereceived',r=>{const msg=JSON.parse(String(r.payload));frames.push(msg);});});
    page.on('pageerror',e=>faults.push(e.message));
    await page.goto(site); await page.getByRole('heading',{name:'模组管理',exact:true}).waitFor();
    await page.getByRole('button',{name:'更新模组信息',exact:true}).waitFor();
    await sleep(4000); const start=hits.length, f0=frames.length;
    await sleep(Number(process.env.MCS_IDLE_MS || 60000));
    const counts=Object.fromEntries([...new Set(hits.slice(start))].map(k=>[k,hits.slice(start).filter(v=>v===k).length]));
    console.log('Idle GET count:',hits.length-start, JSON.stringify(counts),'initial frames:',f0,'idle frames:',frames.length-f0);
    assert.deepEqual(faults,[]); if(process.env.MCS_BASELINE==='1')return;
    assert.equal(hits.slice(start).filter(p=>p.startsWith(root+'/mods')||p.startsWith(root+'/operations')).length,0,'mod status/inventory polled during idle'); assert.ok(f0>=1,'expected mod subscription');
    if(process.env.MCS_TEST_MOD_SYNC!=='1')return;
    const ctl=await ctx.newPage(); await ctl.goto(site+'/api/auth/me'); await page.bringToFront(); const begin=frames.length;
    const job=await ctl.evaluate(async root=>{const r=await fetch(root+'/mods/sync',{method:'POST',headers:{'Content-Type':'application/json','X-MCS-Request':'1'},body:'{}'});return {code:r.status,...await r.json()};},root);
    assert.equal(job.code,202);assert.ok(job.id,'accepted task id');
    const end=Date.now()+120000; let status;
    do { status=taskViews.findLast(v=>v.id===job.id)?.status;
      if(!status || status==='running' || status==='queued') {const frame=frames.findLast(v=>v.sync?.sync?.id===job.id || v.sync?.id===job.id);status=frame?.sync?.sync?.status??frame?.sync?.status??status;}
      if(['succeeded','failed','cancelled'].includes(status))break; await sleep(250);
    }while(Date.now()<end);
    assert.ok(frames.length>begin,'no WS change following external scan');assert.equal(status,'succeeded','observing page never received completed scan');
    await page.waitForFunction(()=>[...document.querySelectorAll('button')].some(b=>b.textContent.trim()==='更新模组信息' && !b.disabled), undefined, {timeout:15000});
    assert.deepEqual(faults,[]); console.log('External scan:',job.id,status,'frames during scan:',frames.length-begin);
  } finally {
    await page.evaluate(()=>fetch('/api/auth/logout',{method:'POST',headers:{'X-MCS-Request':'1'}}).then(()=>null)).catch(()=>{});
    await browser.close();
  }
}
main().catch(e=>{console.error(e.message);process.exitCode=1;});
