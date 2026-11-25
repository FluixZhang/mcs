// Invoked only by WORLD_DATA_EDIT_SMOKE=1 world-map-live-smoke.sh inside a fresh
// loopback-only namespace. The normal map smoke never submits an edit.
import {login} from './stage1/local-login.cjs';
import assert from 'node:assert/strict';
import {row,menuAction,assertReadonly,readLedger,structuralRoundTrip} from './nbt-menu-live-helpers.mjs';
import {execFileSync} from 'node:child_process';
import {copyFile, lstat, mkdir, readFile, realpath, writeFile} from 'node:fs/promises';
import {join} from 'node:path';
import {createHash} from 'node:crypto';
import {gunzipSync, gzipSync, inflateSync} from 'node:zlib';

const origin='http://127.0.0.1:8091', env=process.env, work=await realpath('.');
assert.equal(env.WORLD_DATA_EDIT_SMOKE,'1');assert.equal(env.MCS_ALLOWED_ORIGIN,origin);
assert.notEqual(process.getuid(),0);assert.match(work,/^\/tmp\/.*\/http-smoke\.[^/]+$/);
const links=execFileSync('ip',['-o','link','show'],{encoding:'utf8'}).trim().split('\n');
assert.equal(links.length,1);assert.match(links[0],/^\d+: lo:/);
const instanceId='fabric-26-3',root=join(work,'instances'),inst=join(root,instanceId),emptyId='empty-save-smoke';
assert.equal(env.MCS_DATA_PATH,work);
assert.equal(await realpath(env.MCS_MAP_FIXTURE),inst);
assert.equal(await realpath(join(inst,'world')),join(inst,'world'));
const session=await login(origin);
const api=`/api/instances/${instanceId}`, headers={Cookie:`${session.name}=${session.value}`};
const filesPath='nbt-smoke/test.dat',worldPath='world/test.dat';
const textPath='world/smoke-notes.txt',textBefore='before\r\n',textAfter='saved from world UI\r\n';
const regionPath='world/dimensions/minecraft/overworld/region/r.0.0.mca';
const region=join(inst,regionPath);assert.equal(await realpath(region),region);assert.equal((await lstat(region)).nlink,1);

// A tiny real gzip NBT compound: one Int and one untouched String sentinel.
function string(s){const bytes=Buffer.from(s);const size=Buffer.alloc(2);size.writeUInt16BE(bytes.length);return Buffer.concat([size,bytes]);}
function payload(n){const i=Buffer.alloc(4);i.writeInt32BE(n);return Buffer.concat([
  Buffer.from([10,0,0,3]),string('SmokeCounter'),i,Buffer.from([8]),string('Sentinel'),string('keep this tag'),Buffer.from([0]),
]);}
await mkdir(join(inst,'nbt-smoke')); // no existing directory or symlink permitted
for(const path of [filesPath,worldPath])await writeFile(join(inst,path),gzipSync(payload(11)),{flag:'wx'});
await writeFile(join(inst,textPath),textBefore,{flag:'wx'});
const verifyScalar=async(path,n)=>assert.deepEqual(gunzipSync(await readFile(join(inst,path))),payload(n),`disk reread: ${path}`);
// Actual copied Fabric 26.3 spawn chunk (1,0), internal zlib, not synthetic NBT.
async function readSpawn(){const bytes=await readFile(region);const at=(bytes.readUInt32BE(4)>>>8)*4096;
  assert.equal(bytes[at+4],2);return inflateSync(bytes.subarray(at+5,at+4+bytes.readUInt32BE(at)));}
const before=await readSpawn(),marker=Buffer.concat([Buffer.from([4]),string('LastUpdate')]);
const offset=before.indexOf(marker);assert.ok(offset>=0 && offset===before.lastIndexOf(marker));
const after=Buffer.from(before),nextTick=before.readBigInt64BE(offset+marker.length)+1n;
after.writeBigInt64BE(nextTick,offset+marker.length);

async function register(id,name,instance_dir){
  const r=await fetch(origin+'/api/instances',{method:'POST',headers:{...headers,Origin:origin,'Content-Type':'application/json','X-MCS-Request':'1'},
    body:JSON.stringify({id,name,mc_version:'26.3',loader:'fabric',instance_dir,java_path:env.MCS_MAP_JAVA,
      entrypoint:{kind:'jar',path:'fabric-server-launch.jar'},min_memory_mb:256,max_memory_mb:1024})});
  assert.equal(r.status,201,await r.text());
}
const existing=await fetch(origin+'/api/instances',{headers});assert.equal(existing.status,200);assert.deepEqual(await existing.json(),[]);
await register(instanceId,'Fabric 26.3',inst);
const empty=join(root,emptyId);await mkdir(empty);await copyFile(join(inst,'fabric-server-launch.jar'),join(empty,'fabric-server-launch.jar'));
await register(emptyId,'Empty save smoke',empty);
for(const [id,hasSave] of [[instanceId,true],[emptyId,false]]){
  const s=await fetch(`${origin}/api/instances/${id}/world/status`,{headers});assert.equal(s.status,200);
  const status=await s.json();assert.equal(status.instance_state.toLowerCase(),'stopped');assert.equal(status.world_root,hasSave?'world':null);
}

const {chromium}=await import(env.PLAYWRIGHT_MODULE||'playwright-core');
const browser=await chromium.launch({executablePath:env.CHROMIUM_PATH||undefined,args:['--no-sandbox','--disable-dev-shm-usage']});
const errors=[],writes=[],blocked=[],structure=[],nbtAttempts=[],confirmations=[];
async function digest(path){return createHash('sha256').update(await readFile(join(inst,path))).digest('hex');}
let permit=null,livePage;
try{
  async function visit(id){
    const ctx=await browser.newContext({serviceWorkers:'block',viewport:{width:1600,height:1000}});
    await ctx.addCookies([session]);
    await ctx.addInitScript(id=>localStorage.setItem('mcs.selectedInstanceId',id),id);
    const page=await ctx.newPage(),allowed=readLedger(page);
    // Fail closed BEFORE forwarding any browser mutation, including an incorrectly scoped edit.
    await ctx.route('**/api/**',async route=>{
      const req=route.request(),u=new URL(req.url());
      if(u.origin===origin && req.method()==='GET')return route.continue();
      let body;try{body=req.postDataJSON();}catch{}
      if(req.method()==='PUT' && u.pathname.endsWith('/nbt'))nbtAttempts.push(u.pathname);
      const grant=permit;permit=null; // consume before awaiting: even a duplicate concurrent PUT cannot pass
      if(grant && u.origin===origin && req.method()==='PUT' && u.pathname===grant.endpoint &&
        await allowed(grant,body)){
        writes.push(grant);return route.continue();
      }
      blocked.push(`${req.method()} ${u.pathname}`);console.error('blocked unplanned smoke request:',blocked.at(-1),body?.op||'');await route.abort();
    });
    livePage=page;page.setDefaultTimeout(12000);
    page.on('pageerror',e=>errors.push(e.message));await page.goto(origin,{waitUntil:'domcontentloaded'});return page;
  }
  const btn=(scope,name)=>scope.getByRole('button',{name,exact:true});
  const world=page=>btn(page,'世界管理').click(), data=page=>btn(page,'其他数据管理').click();
  async function verifyUiValue(page,field,value){
    const row=page.locator('.nbt-node-row').filter({has:page.getByText(field,{exact:true})});
    await row.getByText(String(value),{exact:true}).waitFor();
  }
  const operationText={set:'编辑值',insert:'添加子节点',rename:'重命名',copy:'复制子树 · 粘贴',remove:'删除'};
  async function confirm(page,dialog,caption,grant){
    assert.equal(permit,null);
    const {path,mutation,target}=grant,op=mutation.op??'set',worldScope=grant.endpoint===api+'/world/nbt';
    const review=page.getByRole('dialog',{name:'确认 NBT 操作',exact:true});
    const requestsBefore=nbtAttempts.length,diskBefore=await digest(path);
    const noWrite=()=>{
      assert.equal(permit,null);assert.equal(nbtAttempts.length,requestsBefore,`${op}: request before final approval`);
      assert.deepEqual(blocked,[]);
    };
    async function openReview(){
      await btn(dialog,caption).click();await review.waitFor();
      const details=await review.locator('dl dt').evaluateAll(terms=>Object.fromEntries(terms.map(dt=>[dt.textContent.trim(),dt.nextElementSibling.textContent.trim()])));
      const expected={操作:operationText[op],文件:path,目标节点:`${target || '根'} (${grant.targetTag})`};
      if(path===regionPath)expected.区块槽位='1';else assert.equal(details.区块槽位,undefined);
      if(mutation.name!==undefined)expected.新名称=mutation.name;
      if(op==='insert')expected.类型=mutation.tag;
      if(op==='set')expected.原值=grant.original;
      if(mutation.value!==undefined)expected.新值=mutation.value;
      for(const [key,value] of Object.entries(expected))assert.equal(details[key],value,`${op}: ${key}`);
      if(op==='copy')assert.equal(details.来源节点,grant.source,`${op}: wrong source node`);
      const warning=review.getByRole('alert').filter({hasText:'高危操作'});
      if(worldScope)await warning.waitFor();else assert.equal(await warning.count(),0);
      await btn(review,'返回编辑').waitFor();await btn(review,'确认执行').waitFor();noWrite();
    }
    await openReview();await btn(review,'返回编辑').click();await review.waitFor({state:'hidden'});
    await dialog.waitFor();noWrite();assert.equal(await digest(path),diskBefore,`${op}: cancel changed file`);
    if(mutation.name!==undefined)assert.equal(await dialog.getByLabel('名称',{exact:true}).inputValue(),mutation.name);
    if(mutation.value!==undefined)assert.equal(await dialog.getByRole('textbox',{name:/^新值/}).inputValue(),mutation.value);
    if(op==='insert')assert.equal(await dialog.getByRole('combobox',{name:/^类型/}).inputValue(),mutation.tag);
    await openReview();
    if(op==='set' && (path===worldPath || path===filesPath))await page.screenshot({path:`confirmation-${worldScope?'world':'files'}.png`});
    noWrite();permit=grant;
    // Wait for the newly committed revision's root/chunk GET, not just the old
    // dialog disappearing; nested snapshots and their numeric IDs are ephemeral.
    const revision=page.waitForResponse(r=>new URL(r.url()).pathname===grant.endpoint && r.request().method()==='PUT')
      .then(async r=>{assert.equal(r.status(),200,await r.text());const j=await r.json();assert.ok(j.revision);return j.revision;});
    const fresh=page.waitForResponse(async r=>{
      const u=new URL(r.url());return r.request().method()==='GET' && r.ok() && u.pathname===grant.endpoint &&
        u.searchParams.get('path')===grant.path && (!grant.path.endsWith('.mca') || u.searchParams.has('chunk')) &&
        u.searchParams.get('expected_revision')===await revision;
    });
    await Promise.all([btn(review,'确认执行').click(),revision,fresh]);
    await review.waitFor({state:'hidden'});assert.equal(nbtAttempts.length,requestsBefore+1);
    confirmations.push({op,path,target,worldScope,cancelRequests:0,cancelDiskSha256:diskBefore,executedRequests:1});
    await dialog.waitFor({state:'hidden'});
  }
  async function edit(page,{path,scope,field,from,to}){
    const tag=field==='LastUpdate'?'Long':'Int';await verifyUiValue(page,field,from);
    await menuAction(page,row(page,field,tag),'编辑值');
    const dialog=page.getByRole('dialog',{name:new RegExp(`编辑 NBT · ${field}`)});
    const input=dialog.getByRole('textbox',{name:'新值'});assert.equal(await input.inputValue(),String(from));await input.fill(String(to));
    await confirm(page,dialog,'保存',{endpoint:`${api}/${scope}/nbt`,path,target:field,targetTag:tag,original:String(from),mutation:{tag,value:String(to)}});
    await verifyUiValue(page,field,to);
  }
  const blank=await visit(emptyId);await world(blank);
  await blank.getByRole('status').getByText('暂无世界存档',{exact:true}).waitFor();
  await data(blank);await btn(blank,'返回').waitFor();
  await blank.getByRole('status').getByText('暂无世界存档',{exact:true}).waitFor();
  assert.equal(await blank.getByRole('list',{name:'世界文件'}).count(),0);await blank.screenshot({path:'empty-save.png'});
  await blank.context().close();

  const page=await visit(instanceId);await world(page);await data(page);
  const worldFile=()=>btn(page,'test.dat').click();await worldFile();
  await edit(page,{path:worldPath,scope:'world',field:'SmokeCounter',from:11,to:12});await verifyScalar(worldPath,12);
  await page.screenshot({path:'world-other-data.png'});
  await btn(page,'smoke-notes.txt').click();await btn(page,'编辑').click();
  const textDialog=page.getByRole('dialog',{name:`编辑 · ${textPath}`,exact:true});
  const input=textDialog.getByRole('textbox',{name:'编辑文件内容'});
  assert.equal(await input.inputValue(),'before\n');await input.fill('saved from world UI\n');
  permit={endpoint:`${api}/world/text`,path:textPath,content:textAfter};
  const saved=page.waitForResponse(r=>new URL(r.url()).pathname===api+'/world/text' && r.request().method()==='PUT');
  await btn(textDialog,'保存').click();const textResult=await saved;assert.equal(textResult.status(),200,await textResult.text());
  await textDialog.waitFor({state:'hidden'});assert.equal(await readFile(join(inst,textPath),'utf8'),textAfter);
  // Re-open the persisted text, rather than trusting the editor's dirty buffer.
  await worldFile();await btn(page,'smoke-notes.txt').click();
  assert.equal(await page.getByRole('textbox',{name:'只读文件内容'}).inputValue(),'saved from world UI\n');
  await btn(page,'返回').click();await page.getByRole('region',{name:'维度地图'}).press('Enter');
  await btn(page,'查看地形 NBT').click();const chunk=page.getByRole('dialog',{name:/地形 NBT.*region\/r\.0\.0\.mca.*槽位 1/});await chunk.waitFor();
  await edit(page,{path:regionPath,scope:'world',field:'LastUpdate',from:nextTick-1n,to:nextTick});
  assert.deepEqual(await readSpawn(),after,'only the selected Long may change in the chunk NBT');
  await structuralRoundTrip(page,{path:regionPath,endpoint:`${api}/world/nbt`,baseline:after,readDisk:readSpawn,confirm,evidence:structure,label:'map-chunk'});
  await page.screenshot({path:'map-chunk-edit.png'});await page.keyboard.press('Escape');await chunk.waitFor({state:'hidden'});

  await btn(page,'实例文件').click();const fileRow=path=>page.locator(`button[data-path="${path}"]`);
  await fileRow('nbt-smoke').click();await fileRow(filesPath).click();
  await edit(page,{path:filesPath,scope:'files',field:'SmokeCounter',from:11,to:13});await verifyScalar(filesPath,13);
  await structuralRoundTrip(page,{path:filesPath,endpoint:`${api}/files/nbt`,baseline:payload(13),
    readDisk:async()=>gunzipSync(await readFile(join(inst,filesPath))),confirm,evidence:structure,label:'standalone'});
  await page.screenshot({path:'generic-nbt-edit.png'});
  // Fresh preview of the same world file from the generic surface: its saved
  // value is readable, but server capability and actual controls are both read-only.
  await fileRow('world').click();const preview=page.waitForResponse(r=>{const u=new URL(r.url());return r.request().method()==='GET' &&
    u.pathname===api+'/files/nbt' && u.searchParams.get('path')===worldPath;});
  await fileRow(worldPath).click();const res=await preview;assert.equal(res.status(),200);assert.equal((await res.json()).editable,false);
  await verifyUiValue(page,'SmokeCounter',12);await assertReadonly(page,row(page,'SmokeCounter','Int'));
  await page.screenshot({path:'generic-world-readonly.png'});
  await verifyScalar(worldPath,12);await verifyScalar(filesPath,13);assert.deepEqual(await readSpawn(),after);
  assert.equal(structure.length,14);assert.equal(confirmations.length,17);assert.equal(nbtAttempts.length,17);assert.equal(writes.length,18);assert.deepEqual(blocked,[]);assert.deepEqual(errors,[]);
  await writeFile('edit-evidence.json',JSON.stringify({writes,structure,confirmations,blocked,pageErrors:errors,emptySave:true,worldReadOnlyInFiles:true},null,2));
  console.log('PASS: empty world, world text (CRLF) and scalar, map chunk Long, generic scalar and generic world read-only, nested subtree round trips in MCA and gzip NBT; verified from disk');
}catch(e){if(livePage && !livePage.isClosed())await livePage.screenshot({path:'edit-failure.png'}).catch(()=>{});throw e;}
finally{await browser.close();}
