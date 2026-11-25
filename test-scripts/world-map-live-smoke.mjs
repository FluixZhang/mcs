// Called by world-map-live-smoke.sh, test auth and fixture only, never production.
import {login} from './stage1/local-login.cjs';
import assert from 'node:assert/strict';
import {writeFile} from 'node:fs/promises';
const origin='http://127.0.0.1:8091';
assert.equal(process.env.MCS_ALLOWED_ORIGIN,origin);
const id='fabric-26-3',base=`/api/instances/${id}/world`;
const {chromium}=await import(process.env.PLAYWRIGHT_MODULE||'playwright-core');
const session=await login(origin);
const cookie={Cookie:`${session.name}=${session.value}`};
const created=await fetch(`${origin}/api/instances`,{method:'POST',headers:{ ...cookie, Origin:origin,'X-MCS-Request':'1','Content-Type':'application/json'},body:JSON.stringify({id,name:'Fabric 26.3',mc_version:'26.3',loader:'fabric',instance_dir:process.env.MCS_MAP_FIXTURE,java_path:process.env.MCS_MAP_JAVA,entrypoint:{kind:'jar',path:'fabric-server-launch.jar'},min_memory_mb:256,max_memory_mb:1024})});
assert.equal(created.status,201,await created.text());
assert.equal((await fetch(origin+base+'/status')).status,401);
const res=await fetch(origin+base+'/status',{headers:cookie});assert.equal(res.status,200);
const status=await res.json();console.log('status',JSON.stringify(status));assert.equal(status.instance_state.toLowerCase(),'stopped');assert.equal(status.installed,true);assert.equal(status.data_ready,true);assert.ok(status.dimensions.some(d=>d.id==='minecraft:overworld'));
if (process.env.WORLD_MAP_RELATED_SMOKE === '1') {
  const { verifyRelated } = await import('./world-map-related-smoke.mjs');
  await verifyRelated({ origin, id, cookie, session, chromium });
  process.exit(0);
}
const browser=await chromium.launch({executablePath:process.env.CHROMIUM_PATH||undefined,args:['--no-sandbox','--disable-dev-shm-usage']});
try{
 const ctx=await browser.newContext({viewport:{width:1920,height:1080}});await ctx.addCookies([session]);const page=await ctx.newPage();const errs=[],writePaths=[],requests=[];
 const btn=name=>page.getByRole('button',{name,exact:true});
 const map=page.getByRole('region',{name:'维度地图',exact:true});
 const legend=page.getByLabel('区块分布图例',{exact:true});
 const dimension=page.getByRole('combobox',{name:'维度',exact:true});
 const occupancy=(r,dim)=>{
   const u=new URL(r.url());
   return u.pathname===base+'/occupancy' && u.searchParams.get('dimension')===dim && r.ok();
 };
 page.on('pageerror',e=>errs.push(e.message));
 page.on('request',r=>{
   const path=new URL(r.url()).pathname;
   if(path.startsWith(base+'/') || path.startsWith(`/api/instances/${id}/files`)){
     requests.push(r.url()); if(r.method()!=='GET')writePaths.push(r.url());
   }
 });
 const coverage=page.getByRole('switch',{name:'区块分布',exact:true});
 const probes={
   // All three opaque probes have the same solid RGB patch in real terrain.
   opaqueSaved: [53,-130,true], opaqueEmpty: [37,-114,false], noMca: [-115,-98,false],
   // Both transparent probes are on the very same published PNG as opaqueSaved.
   alphaSaved: [8,-200,true], alphaEmpty: [8,-376,false],
   missingSaved: [50,37,true], missingEmpty: [404,4,false],
 };
 const coords=([x,z])=>{
   const cx=Math.floor(x/16),cz=Math.floor(z/16),rx=Math.floor(cx/32),rz=Math.floor(cz/32);
   return {cx,cz,rx,rz,slot:(cz-rz*32)*32+cx-rx*32};
 };
 const regionRead=async(rx,rz)=>{
   const response=await page.waitForResponse(r=>occupancy(r,'minecraft:overworld') &&
     new URL(r.url()).searchParams.get('rx')===String(rx) && new URL(r.url()).searchParams.get('rz')===String(rz));
   const {present,invalid}=await response.json();return [Buffer.from(present,'hex'),Buffer.from(invalid,'hex')];
 };
 const masks=Promise.all([regionRead(0,0),regionRead(0,-1),regionRead(-1,-1)]);
 const spawnTile=base+'/map/minecraft_overworld/tiles/3/0/0';
 const missing=page.waitForResponse(r=>new URL(r.url()).pathname===spawnTile);
 await page.goto(origin,{waitUntil:'domcontentloaded'});await btn('世界管理').click();
 assert.equal(await coverage.isChecked(),false,'coverage must start disabled');await coverage.check();await legend.waitFor();
 const [south,north,northwest]=await masks;
 assert.equal((await missing).status(),404);
 for(const [name,probe] of Object.entries(probes)){
   const {rx,rz,slot}=coords(probe),[present,invalid]=rx<0?northwest:rz<0?north:south;
   const bit=bits=>Boolean(bits[slot>>3] & (1<<(slot%8)));
   assert.equal(bit(present),probe[2],`${name}: saved bit`);assert.ok(!bit(invalid),`${name}: invalid slot`);
 }
 assert.ok(northwest.every(bits=>bits.equals(Buffer.alloc(128))),'absent MCA must have two clear bitmaps');
 await map.locator('.world-tile[data-kind="missing"]').first().waitFor();
 await page.waitForFunction(()=>document.querySelectorAll('.world-tile[data-kind="ready"] img').length>=3);
 await page.getByRole('switch',{name:'网格'}).uncheck(); // avoid grid lines in pixel samples
 await map.getByText('区块分布读取中…',{exact:true}).waitFor({state:'hidden'});
 // Compare Chromium screenshots to independently decoded PNG source patches.
 // At default zoom one block is one CSS pixel; spawn is (16,0). The flat 3x3
 // patches avoid differences from subpixel placement of the 512 px tile.
 async function capture(label){
   const png=await map.screenshot({path:`world-coverage-${label}.png`});
   return map.evaluate(async(view,{encoded,probes})=>{
     const snap=new Image();snap.src='data:image/png;base64,'+encoded;await snap.decode();
     const canvas=img=>{const c=document.createElement('canvas');c.width=img.naturalWidth;c.height=img.naturalHeight;
       const ctx=c.getContext('2d');ctx.drawImage(img,0,0);return ctx;};
     const ctx=canvas(snap),r=view.getBoundingClientRect();
     const plane=(c,x,z)=>Array.from({length:3},(_,i)=>Array.from({length:3},(_,j)=>
       [...c.getImageData(Math.floor(x+i-1),Math.floor(z+j-1),1,1).data])).flat();
     const images=[...view.querySelectorAll('.world-tile[data-kind="ready"] img')];
     return Object.fromEntries(Object.entries(probes).map(([name,[x,z]])=>{
       const sx=r.left+r.width/2+x-16,sz=r.top+r.height/2+z;
       const img=images.find(i=>{const b=i.getBoundingClientRect();return b.left<=sx&&sx<b.right&&b.top<=sz&&sz<b.bottom;});
       const source=img?plane(canvas(img),((x%512)+512)%512,((z%512)+512)%512):null;
       return [name,{screen:plane(ctx,snap.width/2+x-16,snap.height/2+z),source}];
     }));
   },{encoded:png.toString('base64'),probes});
 }
 const on=await capture('on');
 await coverage.uncheck();assert.equal(await coverage.isChecked(),false);await legend.waitFor({state:'hidden'});
 const off=await capture('off'),pixels={on,off};
 for(const name of ['opaqueSaved','opaqueEmpty','noMca']){
   assert.ok(off[name].source?.every(p=>p[3]===255),`${name}: expected opaque published PNG`);
   assert.deepEqual(off[name].screen,off[name].source,`${name}: disabling coverage must restore terrain`);
   assert.deepEqual(off[name].screen,off.opaqueSaved.screen,`${name}: baseline RGB must match`);
 }
 for(const name of ['alphaSaved','alphaEmpty']){
   assert.ok(off[name].source?.every(p=>p[3]===0),`${name}: expected transparent published PNG`);
   assert.deepEqual(off[name].screen,off.missingEmpty.screen,`${name}: terrain-only background`);
 }
 for(const name of ['missingSaved','missingEmpty'])assert.equal(off[name].source,null);
 assert.deepEqual(off.missingSaved.screen,off.missingEmpty.screen,'no PNG: blank without coverage');
 for(const [saved,empty] of [['opaqueSaved','opaqueEmpty'],['alphaSaved','alphaEmpty'],['missingSaved','missingEmpty']]){
   assert.notDeepEqual(on[saved].screen,on[empty].screen,`${saved}/${empty}: disk records must remain distinguishable`);
 }
 assert.deepEqual(on.noMca.screen,on.opaqueEmpty.screen,'no MCA must be styled as confirmed empty, not unknown');
 await coverage.check();assert.equal(await coverage.isChecked(),true);await legend.waitFor();
 const detail=page.getByRole('region',{name:'区块详情'}),inspect=btn('查看地形 NBT');
 async function selectProbe(name){
   const probe=probes[name],[x,z,saved]=probe,{cx,cz,rx,rz,slot}=coords(probe),box=await map.boundingBox();
   await map.click({position:{x:box.width/2+x-16,y:box.height/2+z}});
   await detail.getByText(`${cx}, ${cz}`,{exact:true}).waitFor();
   await detail.getByText(`r.${rx}.${rz}.mca`,{exact:true}).waitFor();
   await detail.getByText(String(slot),{exact:true}).waitFor();
   await detail.getByText(saved?'磁盘记录':name==='noMca'?'未找到该区域文件':'区域文件存在，此区块槽位为空',{exact:true}).waitFor();
   assert.equal(await inspect.isEnabled(),saved,`${name}: NBT button vs disk record`);
 }
 // The region lookup (not the 200/empty occupancy response) proves the MCA is actually absent.
 const absent=page.waitForResponse(r=>{const u=new URL(r.url());return u.pathname===base+'/region' &&
   u.searchParams.get('rx')==='-1' && u.searchParams.get('rz')==='-1';});
 await selectProbe('noMca');assert.equal((await absent).status(),404);
 for(const name of ['opaqueEmpty','opaqueSaved','alphaEmpty','alphaSaved','missingEmpty','missingSaved'])await selectProbe(name);
 assert.ok(!requests.some(u=>new URL(u).searchParams.has('chunk')),'payload fetched before dialog');
 await inspect.click();const dlg=page.getByRole('dialog');
 await dlg.getByText('DataVersion',{exact:true}).first().waitFor({timeout:12000});
 await page.screenshot({path:'chunk-nbt.png'});await page.keyboard.press('Escape');await dlg.waitFor({state:'hidden'});
 await page.screenshot({path:'world-map.png'});
 const netherMask=page.waitForResponse(r=>occupancy(r,'minecraft:the_nether'));
 await dimension.selectOption('minecraft:the_nether');await page.getByText('暂无 squaremap 瓦片',{exact:true}).waitFor();
 await coverage.check();
 await netherMask;await legend.waitFor();
 assert.equal(await map.locator('.world-tile').count(),0);await page.screenshot({path:'world-disk-only.png'});
 await dimension.selectOption('minecraft:overworld');
 await page.waitForFunction(()=>[...document.querySelectorAll('.world-map img')].some(i=>i.naturalWidth===512));
 assert.equal(await coverage.isChecked(),false);await legend.waitFor({state:'hidden'});
 assert.deepEqual(writePaths,[]);assert.deepEqual(errs,[]);await writeFile('browser-evidence.json',JSON.stringify({instance:status,pixels,requests:[...new Set(requests)],writes:writePaths,pageErrors:errs},null,2));console.log('PASS: same-PNG opaque/transparent saved vs empty, absent MCA, layer off, chunk selections, NBT dialog, dimension switch, zero world write requests');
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
