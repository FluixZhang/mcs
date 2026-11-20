// Called by world-map-live-smoke.sh, test auth and fixture only, never production.
import assert from 'node:assert/strict';
import {writeFile} from 'node:fs/promises';
const origin='http://127.0.0.1:8091';
assert.equal(process.env.MCS_ALLOWED_ORIGIN,origin);
const id='fabric-26-3',base=`/api/instances/${id}/world`;
const {chromium}=await import(process.env.PLAYWRIGHT_MODULE||'playwright-core');
const cookie={Cookie:'auth_session=stage1'};
const created=await fetch(`${origin}/api/instances`,{method:'POST',headers:{ ...cookie, Origin:origin,'X-MCS-Request':'1','Content-Type':'application/json'},body:JSON.stringify({id,name:'Fabric 26.3',mc_version:'26.3',loader:'fabric',instance_dir:process.env.MCS_MAP_FIXTURE,java_path:process.env.MCS_MAP_JAVA,entrypoint:{kind:'jar',path:'fabric-server-launch.jar'},min_memory_mb:256,max_memory_mb:1024})});
assert.equal(created.status,201,await created.text());
assert.equal((await fetch(origin+base+'/status')).status,401);
const res=await fetch(origin+base+'/status',{headers:cookie});assert.equal(res.status,200);
const status=await res.json();console.log('status',JSON.stringify(status));assert.equal(status.instance_state.toLowerCase(),'stopped');assert.equal(status.installed,true);assert.equal(status.data_ready,true);assert.ok(status.dimensions.some(d=>d.id==='minecraft:overworld'));
const browser=await chromium.launch({executablePath:process.env.CHROMIUM_PATH||undefined,args:['--no-sandbox','--disable-dev-shm-usage']});
try{
 const ctx=await browser.newContext({viewport:{width:1440,height:900}});await ctx.addCookies([{name:'auth_session',value:'stage1',url:origin}]);const page=await ctx.newPage();const errs=[],writePaths=[],requests=[];
 page.on('pageerror',e=>errs.push(e.message));page.on('request',r=>{if(r.url().includes('/world/')||r.url().includes('/files')){requests.push(r.url());if(r.method()!=='GET')writePaths.push(r.url());}});
 await page.goto(origin,{waitUntil:'domcontentloaded'});await page.getByText('世界管理',{exact:true}).first().click();
 await page.waitForFunction(()=>[...document.querySelectorAll('.world-map img')].some(i=>i.naturalWidth===512));await page.getByLabel('区块分布').check();
 await page.getByLabel('维度地图',{exact:true}).press('Enter');const inspect=page.getByRole('button',{name:'查看 NBT',exact:true});await inspect.waitFor();assert.equal(await page.locator('dialog[open]').count(),0);
 assert.ok(!requests.some(u=>new URL(u).searchParams.has('chunk')),'payload fetched before dialog');await inspect.click();const dlg=page.getByRole('dialog');await dlg.getByText('DataVersion',{exact:true}).first().waitFor({timeout:12000});await page.screenshot({path:'chunk-nbt.png'});await page.keyboard.press('Escape');assert.equal(await page.locator('dialog[open]').count(),0);
 await page.getByLabel('维度',{exact:true}).selectOption('minecraft:the_nether');await page.getByText('暂无 squaremap 瓦片',{exact:true}).waitFor();await page.getByLabel('维度',{exact:true}).selectOption('minecraft:overworld');await page.waitForFunction(()=>[...document.querySelectorAll('.world-map img')].some(i=>i.naturalWidth===512));await page.screenshot({path:'world-map.png'});
 assert.deepEqual(writePaths,[]);assert.deepEqual(errs,[]);await writeFile('browser-evidence.json',JSON.stringify({instance:status,requests:[...new Set(requests)],writes:writePaths,pageErrors:errs},null,2));console.log('PASS: real PNG + regions + NBT dialog, dimension switch, zero world write requests');
}finally{await browser.close();}
if (process.env.WORLD_MAP_TEST_RUN==='1') {
 const endpoint=origin+'/api/instances/'+id;
 const action=async name=>{const r=await fetch(`${endpoint}/${name}`,{method:'POST',headers:{...cookie,Origin:origin,'X-MCS-Request':'1'}});assert.ok(r.ok,`${name} ${r.status}: ${await r.text()}`);};
 const get=async path=>{const r=await fetch(endpoint+path,{headers:cookie});assert.ok(r.ok);return r.json();};
 await action('start');
 try{
    let seen=false;for(let i=0;i<60;i++){await new Promise(ok=>setTimeout(ok,2000));const s=await get('/world/status');if(s.squaremap_running===true && s.runtime_evidence==='bridge_command'){console.log('PASS: current Fabric 26.3 run confirms squaremap via Bridge');seen=true;break;}if(i%5===0)console.log('probe:',s.instance_state,s.runtime_evidence,s.squaremap_running);if(s.instance_state==='crashed')break;}assert.ok(seen,'current run did not confirm squaremap');
 }finally{await action('stop');}
 for(let i=0;i<45;i++){const s=await get('/world/status');if(s.instance_state==='stopped'){assert.equal(s.squaremap_running,false);console.log('PASS: clean stop resets running signal, cached tiles stay readable:', s.data_ready);break;}assert.ok(i<44,'stop timed out');await new Promise(ok=>setTimeout(ok,1000));}
}
