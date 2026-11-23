import test from 'node:test';
import assert from 'node:assert/strict';
import { startHarness } from '../file-manager-browser/harness.mjs';
let harness;
test.before(async () => { harness = await startHarness(); });
test.after(async () => { await harness?.close(); });

async function openApp(t, loader, lookup) {
  const { page, pageErrors, close } = await harness.openSession();
  t.after(async () => { await close(); assert.deepEqual(pageErrors, []); });
  page.setDefaultTimeout(8000);
  const posts = [], project_id = 'PFb7ZqK6';
  const instance = { id:'demo', name:'Demo', state:'stopped', loader, mc_version:'1.21.1' };
  const batch = {batch_id:'one',instance_id:'demo',phase:'selection_ready',revision:1,selection_complete:true,selection_token:'s',items:[],files:[],environment_checks:[],issues:[],progress:{completed:0,total:0},capabilities:{can_select:true,can_acquire:true},expires_at_ms:Date.now()+60000};
  // External web fonts must not make the offline browser fixture network-dependent.
  await page.route(/^https:\/\/fonts\.googleapis\.com\//, route => route.fulfill({contentType:'text/css',body:''}));
  await page.route('**/api/**', async route => {
    const req = route.request(), path = new URL(req.url()).pathname;
    if (req.method() !== 'GET') {
      posts.push({ path, body:req.postDataJSON() });
      if (path.endsWith('/mods/additions/batches')) return route.fulfill({status:202,json:{request:{client_request_id:req.postDataJSON().client_request_id,batch_id:'one',status:'succeeded'},batch}});
      return route.fulfill({status:400,json:{}});
    }
    if (path.endsWith('/squaremap-release')) return route.fulfill(lookup());
    let json;
    if (path === '/api/instances') json = [instance];
    else if (path.endsWith('/world/status')) json = {instance_state:'stopped',installation_state:'absent',data_ready:false,dimensions:[{id:'minecraft:the_end',map_name:null,disk_path:'DIM1'}]};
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
  assert.deepEqual([posts[0].body.project_id,posts[0].body.version_id],[project_id,'exact']);
  await page.getByRole('dialog').getByRole('button',{name:/^最小化/}).click();
  await page.getByRole('button',{name:'返回地形地图',exact:true}).click();
  await page.getByRole('heading',{name:'世界管理',exact:true}).waitFor();
  assert.equal(await page.getByLabel('维度',{exact:true}).inputValue(),'minecraft:the_end');
  assert.equal(posts.length,1);
});
