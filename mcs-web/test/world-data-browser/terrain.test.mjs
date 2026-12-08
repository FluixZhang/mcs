import test from 'node:test';
import { workspaceSnapshot } from '../workspace-snapshot.mjs';
import assert from 'node:assert/strict';
import { startHarness } from '../file-manager-browser/harness.mjs';
let harness;
test.before(async () => { harness = await startHarness(); });
test.after(async () => { await harness?.close(); });

async function openApp(t, loader, lookup, status = {}, mc_version = '1.21.1', batchOverrides = {}) {
  const { page, pageErrors, close } = await harness.openSession();
  t.after(async () => { await close(); assert.deepEqual(pageErrors, []); });
  page.setDefaultTimeout(8000);
  const posts = [], project_id = 'PFb7ZqK6';
  const instance = { id:'demo', name:'Demo', state:'stopped', loader, mc_version };
  const batch = {batch_id:'one',instance_id:'demo',phase:'selection_ready',revision:1,selection_complete:true,selection_token:'s',items:[],files:[],environment_checks:[],issues:[],progress:{completed:0,total:0},capabilities:{can_select:true,can_acquire:true},expires_at_ms:Date.now()+60000,...batchOverrides};
  await page.routeWebSocket('**/api/**', () => {});
  await page.route('**/api/**', async route => {
    const req = route.request(), path = new URL(req.url()).pathname;
    if (req.method() !== 'GET') {
      posts.push({ path, body:req.postDataJSON() });
      if (path.endsWith('/mods/additions/batches')) return route.fulfill({status:202,json:{request:{client_request_id:req.postDataJSON().client_request_id,batch_id:'one',status:'succeeded'},batch}});
      return route.fulfill({status:400,json:{}});
    }
    if (path.endsWith('/squaremap-release')) return route.fulfill(lookup());
    let json;
    if (path === '/api/workspace/snapshot') json = workspaceSnapshot([instance]);
    else if (path.endsWith('/world/status')) json = {instance_state:'stopped',installation_state:'absent',...status,data_ready:false,dimensions:[{id:'minecraft:the_end',map_name:null,disk_path:'DIM1'}]};
    else if (path.endsWith('/world/regions')) json = {regions:[],truncated:false};
    else if (path.endsWith('/world/occupancy/batch')) json = {items:[]};
    else if (path.endsWith('/world/occupancy')) json = {present:'00'.repeat(128),invalid:'00'.repeat(128)};
    else if (path.endsWith('/mods')) json = {...instance,mods:[],counts:{total:0,synced:0,pending:0}};
    else if (path.endsWith('/mods/additions/tasks')) json = {tasks:[]};
    else if (path.endsWith('/mods/upgrades')) return route.fulfill({body:'null',contentType:'application/json'});
    else if (path.endsWith('/mods/sync')) json = {};
    else if (path.endsWith('/operations')) json = {items:[]};
    else if (path.endsWith('/mods/additions/batches/one')) json = batch;
    else return route.fulfill({status:404,json:{message:'fixture'}});
    return route.fulfill({json});
  });
  await page.route('**/api/auth/me', route => route.fulfill({json:{sub:'fixture',username:'operator'}}));
  await page.goto(new URL('/',harness.baseUrl).href,{waitUntil:'domcontentloaded',timeout:30000});
  await page.getByRole('button',{name:'世界管理',exact:true}).click();
  return {page,posts,project_id};
}

test('unsupported release leaves world tools usable; lookup failure allows read-only retry',async t => {
  let offline=true;
  const {page,posts}=await openApp(t,'neoforge',()=> offline ? {status:503,json:{message:'offline'}} : {json:{status:'no_compatible_release',release:null}});
  await page.getByRole('button',{name:/版本查询失败/}).waitFor(); offline=false;
  await page.getByRole('button',{name:/版本查询失败/}).click();
  await page.getByText(/暂无兼容地形底图/).waitFor();
  assert.equal(await page.getByRole('button',{name:'启用地形底图…'}).count(),0);
  await page.getByRole('button',{name:'其他数据管理'}).click();
  assert.deepEqual(posts,[]);
});

for (const loader of ['fabric','neoforge']) test(`${loader}: toolbar opens standard selection once, without download or commit`,async t => {
  const {page,posts,project_id}=await openApp(t,loader,()=>({json:{status:'available',provider:'modrinth',instance_id:'demo',project_id:'PFb7ZqK6',release:{version_id:'exact',version_number:'1.2'}}}));
  const enable=page.getByRole('button',{name:'启用地形底图…'});
  await enable.waitFor(); assert.deepEqual(posts,[]); await enable.click();
  await page.getByRole('dialog').getByText('选择', {exact:false}).first().waitFor();
  assert.equal(posts.length,1); assert.match(posts[0].path,/\/mods\/additions\/batches$/);
  assert.deepEqual([posts[0].body.project_id,posts[0].body.version_id,posts[0].body.install_intent],[project_id,'exact','world_squaremap']);
  await page.getByRole('dialog').getByRole('button',{name:/^最小化/}).click();
  await page.getByRole('button',{name:'返回地形地图',exact:true}).click();
  await page.getByRole('heading',{name:'世界管理',exact:true}).waitFor();
  assert.equal(await page.getByLabel('维度',{exact:true}).inputValue(),'minecraft:the_end');
  await page.getByRole('button',{name:'继续添加模组…'}).click();
  await page.getByRole('dialog').getByText('选择', {exact:false}).first().waitFor();
  assert.equal(posts.length,1);
});

test('NeoForge 26.1.2: continue from the terrain toolbar preserves the reviewed optional dependency', async t => {
  const {page,posts} = await openApp(t, 'neoforge', () => ({json:{status:'available',provider:'modrinth',
    instance_id:'demo',project_id:'PFb7ZqK6',release:{version_id:'82WA121T'}}}), {}, '26.1.2', {
    phase:'final_review', plan:{plan_id:'p',confirmation_token:'token',target_mod:{name:'squaremap'}, install_items:[],
      dependencies:[{id:'KOHu7RCS',name:'Moonrise',state:'unknown',relation:'optional',required:false,will_install:false}],
      blockers:[],warnings:[],risks:[]}});
  await page.getByRole('button',{name:'启用地形底图…'}).click();
  const row = page.getByRole('dialog').getByRole('row').filter({hasText:'Moonrise'});
  await row.waitFor();
  assert.equal(await page.getByText(/可选依赖本轮不自动安装/).count(), 0);
  await row.getByText('不安装',{exact:true}).waitFor();
  await page.getByRole('dialog').getByRole('button',{name:/^最小化/}).click();
  await page.getByRole('button',{name:'返回地形地图',exact:true}).click();
  await page.getByRole('button',{name:'继续添加模组…'}).click();
  await row.getByText('不安装',{exact:true}).waitFor();
  assert.equal(await page.getByText('KOHu7RCS',{exact:true}).count(), 0);
  assert.equal(posts.length, 1, 'continue must not start another batch or install');
});

for (const phase of ['completed', 'selection_ready', 'expired']) test(`NeoForge 26.3: world handoff verifies a ${phase} batch before opening an install`, async t => {
  const version_id = 'hAl8UrIV';
  const {page,posts,project_id} = await openApp(t,'neoforge',() => ({json:{status:'available',
    provider:'modrinth',instance_id:'demo',project_id:'PFb7ZqK6',release:{version_id}}}), {}, '26.3');
  const task = {id:'old-prepare',batch_id:'old',status:'succeeded',phase:'selection_ready',kind:'community_batch'};
  await page.route('**/mods/additions/tasks', route => route.fulfill({json:{tasks:[task]}}));
  let release;
  const delayed = new Promise(resolve => { release = resolve; });
  await page.route('**/mods/additions/batches/old', async route => {
    await delayed;
    await route.fulfill(phase === 'expired' ? {status:410,json:{}} : {json:{batch_id:'old',revision:3,phase}});
  });
  const checking = page.waitForRequest(req => req.url().endsWith('/batches/old'));
  const created = phase !== 'selection_ready' ? page.waitForResponse(res =>
    res.url().endsWith('/mods/additions/batches') && res.request().method() === 'POST') : null;
  await page.getByRole('button',{name:'启用地形底图…'}).click();
  try {
    await checking;
    await page.getByRole('heading',{name:'模组管理',exact:true}).waitFor();
    assert.deepEqual(posts,[]);
  } finally { release(); }
  if (phase === 'selection_ready') {
    // Preserve the normal Add Mods resume path without posting a second batch.
    await page.getByRole('button',{name:'选择前置模组',exact:true}).waitFor();
    assert.deepEqual(posts,[]);
    return;
  }
  await created;
  await page.getByRole('dialog').getByText('选择', {exact:false}).first().waitFor();
  assert.deepEqual(posts.map(({body}) => [body.project_id, body.version_id, body.install_intent]),
    [[project_id, version_id, 'world_squaremap']]);
});

test('inconclusive scan without positive evidence offers compatible squaremap on demand', async t => {
  const {page,posts}=await openApp(t,'fabric',()=>({json:{status:'available',provider:'modrinth',instance_id:'demo',project_id:'PFb7ZqK6',release:{version_id:'exact'}}}),{installation_state:'unknown',installed:null});
  const install=page.getByRole('button',{name:'启用地形底图…'});
  await install.waitFor();
  assert.equal(await page.getByText('未检测到 squaremap',{exact:true}).count(),0);
  for (const width of [1280, 800, 390]) {
    await page.setViewportSize({width,height:800});
    const [title, dimension, actions] = await page.locator('.world-header > *').evaluateAll(nodes => nodes.map(node => {
      const rect = node.getBoundingClientRect(); return {x:rect.x,right:rect.right,midY:rect.y+rect.height/2};
    }));
    assert.ok(Math.abs(title.midY-dimension.midY)<2 && Math.abs(title.midY-actions.midY)<2, `single row at ${width}px`);
    assert.ok(dimension.x>=title.right && dimension.x-title.right<24, `left-aligned dimension at ${width}px`);
  }
  assert.deepEqual(posts,[]); await install.click();
  await page.getByRole('dialog').getByText('选择', {exact:false}).first().waitFor();
  assert.equal(posts[0].body.version_id,'exact');
});

async function resumeFixture(t, batch, routeExtra) {
  const { page, pageErrors, close } = await harness.openSession();
  t.after(async () => { await close(); assert.deepEqual(pageErrors, []); });
  page.setDefaultTimeout(8000);
  const posts = [];
  await page.route('**/api/**', async route => {
    const req = route.request(), path = new URL(req.url()).pathname;
    if (req.method() !== 'GET') posts.push({path,body:req.postDataJSON()});
    if (path.endsWith('/batches/one') && req.method() === 'GET') return route.fulfill({json:batch});
    if (routeExtra) return routeExtra(route,path);
    return route.fulfill({status:400,json:{}});
  });
  await page.goto(new URL('/test/mod-additions-minimize-browser/fixture.html',harness.baseUrl).href);
  await page.evaluate(() => window.openFixture({initialBatchId:'one'}));
  return {page,posts};
}

const reviewBatch = () => ({batch_id:'one',instance_id:'fixture',revision:1,phase:'final_review',
  expires_at_ms:Date.now()+60000,items:[],files:[],environment_checks:[],issues:[],progress:{completed:0,total:0},
  capabilities:{can_commit:true,can_cancel:true},plan:{plan_id:'p',confirmation_token:'t',
    target_mod:{name:'squaremap'}, dependencies:[],blockers:[],warnings:[],risks:[]}});

for (const [action,label] of [['create','将创建'],['update','将更新'],['unchanged','无需修改'],['blocked','无法修改'],[null,null]])
  test(`resumed install review: ${action || 'ordinary squaremap'}`, async t => {
    const batch = reviewBatch();
    if (action) batch.plan.squaremap_config = {path:'squaremap/config.yml',action,
      changes: ['create','update'].includes(action) ? [{key:'settings.update-checker',before:action === 'create' ? null : true,after:false}] : [],
      ...(action === 'blocked' && {reason:'配置结构冲突'})};
    const {page,posts} = await resumeFixture(t,batch,(route,path) => path.endsWith('/commit')
      ? route.fulfill({json:{id:'install',kind:'install',status:'queued'}}) : route.fulfill({status:400,json:{}}));
    const install = page.getByRole('button',{name:'开始安装'});
    await install.waitFor();
    const config = page.getByRole('region',{name:'地形底图配置'});
    if (action) {
      await config.getByText('squaremap/config.yml',{exact:true}).waitFor();
      await config.getByText(label,{exact:true}).waitFor();
      if (action === 'create' || action === 'update') await config.getByText(`settings.update-checker: ${action === 'create' ? '未设置' : 'true'} → false`).waitFor();
      if (action === 'blocked') await config.getByText('配置结构冲突').waitFor();
    } else assert.equal(await config.count(),0);
    assert.equal(await install.isDisabled(),action === 'blocked');
    assert.deepEqual(posts,[]);
    if (action === 'update') {
      await install.click();
      await page.getByRole('dialog').waitFor({state:'hidden'});
      assert.equal(posts.length,1);
      assert.match(posts[0].path,/\/additions\/commit$/);
      assert.deepEqual(posts[0].body,{plan_id:'p',confirmation_token:'t',acknowledge_risks:[]});
    }
  });

test('removing the world selection cancels its batch; reselecting squaremap is an ordinary install',async t => {
  const batch = {...reviewBatch(),install_intent:'world_squaremap',phase:'selection_ready',plan:null};
  const project = {project_id:'PFb7ZqK6',name:'squaremap',categories:[],description:'test',description_format:'plaintext'};
  const pagination = {offset:0,limit:16,returned:1,total:1,has_more:false,max_reachable:null};
  const {page,posts} = await resumeFixture(t,batch,(route,path) => {
    const req = route.request();
    if (req.method() === 'POST') {
      if (path.endsWith('/cancel')) Object.assign(batch,{revision:2,phase:'cancelled'});
      const fresh = path.endsWith('/batches') ? {...reviewBatch(),batch_id:'two'} : batch;
      return route.fulfill({json:{batch:fresh,request:{status:'succeeded',client_request_id:req.postDataJSON().client_request_id,batch_id:fresh.batch_id}}});
    }
    let json = project;
    if (path.endsWith('/capabilities')) json = {available:true,supported_fields:['game_versions','loaders'],sorts:[],loaders:[{id:'fabric'}],limits:{limit:16},category_modes:[],group_fields:[],warnings:[]};
    if (path.endsWith('/filters')) json = {categories:[],game_versions:[{id:'1.20.1'}],loaders:[{id:'fabric'}],environments:[],licenses:[],disclosures:[],dictionary_errors:[]};
    if (path.endsWith('/search')) json = {hits:[project],pagination};
    if (path.endsWith('/versions')) json = {versions:[{version_id:'same',game_versions:['1.20.1'],loaders:['fabric']}],pagination};
    if (path.endsWith('/batches/two')) json = {...reviewBatch(),batch_id:'two'};
    return route.fulfill({json});
  });
  await page.getByRole('button',{name:'取消添加'}).click();
  await page.getByRole('button',{name:'重新选择模组'}).click();
  await page.getByRole('button',{name:'Modrinth',exact:true}).click();
  await page.getByRole('button',{name:'squaremap',exact:true}).click();
  await page.getByRole('button',{name:'选择安装版本'}).click();
  await page.getByRole('button',{name:'使用此版本'}).click();
  await page.getByRole('button',{name:'开始安装'}).waitFor();
  assert.deepEqual(posts.map(p=>p.path.split('/').pop()),['cancel','batches']);
  assert.deepEqual([posts[1].body.provider,posts[1].body.project_id],['modrinth','PFb7ZqK6']);
  assert.equal(Object.hasOwn(posts[1].body,'install_intent'),false);
  assert.equal(await page.getByRole('region',{name:'地形底图配置'}).count(),0);
});
