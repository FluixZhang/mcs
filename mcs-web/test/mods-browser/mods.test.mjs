// Runtime: Docker Compose in the approved test service; see PLAYWRIGHT_PATH / CHROMIUM_EXECUTABLE_PATH.
import test from 'node:test';
import assert from 'node:assert/strict';
import {createRequire} from 'node:module';
import {fileURLToPath} from 'node:url';
import {createServer} from 'vite';
import {upgradeCases} from './upgrade-cases.mjs';

const base = '/api/instances/fixture/mods';
const mod = (overrides = {}) => ({
  file:'example.jar', name:'Example Mod', mod_id:'example', version:'1.0', authors:['Fixture Author'],
  description:'Local summary', enabled:true, size:1024, is_bridge:false, toggleable:true, deletable:true,
  platforms:[], hashes:{sha1:'abc',sha512:'def'}, environment:'both', ...overrides,
});
async function fixture(t, {mods = [mod()], state = '', tasks = {}, additionsTasks = [], batches = {}, startTasks = {}, diagnostic = null, disablePreview = null, mutationDetails = [], respond = null} = {}) {
  const {chromium} = createRequire(import.meta.url)(process.env.PLAYWRIGHT_PATH || 'playwright');
  // Keep concurrent implementation edits from hot-reloading an in-flight browser assertion.
  const vite = await createServer({configLoader:'runner',root:fileURLToPath(new URL('../../',import.meta.url)),logLevel:'error',server:{host:'127.0.0.1',port:0,hmr:false,watch:null},cacheDir:'/tmp/mods-vite-cache'});
  await vite.listen(); t.after(() => vite.close());
  const browser = await chromium.launch({executablePath:process.env.CHROMIUM_EXECUTABLE_PATH,args:['--no-sandbox','--disable-dev-shm-usage']});
  t.after(() => browser.close());
  const page = await browser.newPage(); page.setDefaultTimeout(10000);
  const mutations = [], reads = [], errors = [], operationReads = [];
  page.on('pageerror', error => errors.push(error.message));
  let inventory = mods;
  await page.route('**/api/**', async route => {
    const req = route.request(), path = new URL(req.url()).pathname;
    if (req.method() !== 'GET') {
      mutations.push({path,method:req.method(),body:req.postDataJSON(),header:req.headers()['x-mcs-request']});
      if (path.endsWith('/metadata')) {inventory=[]; return route.fulfill({status:204});}
      const kind = path === base+'/sync' ? 'sync' : path === base+'/diagnostics' ? 'diagnosis' : null;
      if (kind && startTasks[kind]) {
        tasks = {...tasks, [kind]:startTasks[kind]};
        return route.fulfill({json:startTasks[kind]});
      }
      if (path.endsWith('/cancel')) {
        for (const [key,value] of Object.entries(tasks)) {
          if (path === base+`/operations/${value.id}/cancel`) tasks = {...tasks,[key]:{...value,cancel_requested:true}};
        }
        return route.fulfill({json:{}});
      }
      // Stop at the impact preview: this test must never bypass server-side confirmation.
      if (path.endsWith('/impact/preview')) return route.fulfill({status:409,json:{message:'Fixture: preview requires a new plan'}});
      return route.fulfill({json:{}});
    }
    reads.push(path);
    const response = respond?.(new URL(req.url()));
    if (response !== undefined) return route.fulfill({json:response});
    if (path === base+'/upgrades') return route.fulfill({body:'null',contentType:'application/json'});
    if (path === '/api/instances/fixture/operations') {
      const status=new URL(req.url()).searchParams.get('status');
      operationReads.push(status);
      return route.fulfill({json:{items:mutationDetails.map(detail => detail.operation).filter(operation => operation.status === status),next_before:null}});
    }
    if (path.startsWith('/api/instances/fixture/operations/')) {
      const id=path.slice('/api/instances/fixture/operations/'.length);
      const detail=mutationDetails.find(item => item.operation.id === id);
      return route.fulfill(detail ? {json:detail} : {status:404,json:{message:'Fixture operation does not exist'}});
    }
    if (path === base) return route.fulfill({json:{mc_version:'1.21.1',loader:'fabric',mods:inventory,diagnostic,counts:{total:inventory.length,synced:inventory.length,pending:0}}});
    if (path.endsWith('/sync')) return route.fulfill({json:tasks});
    if (path.endsWith('/additions/tasks')) return route.fulfill({json:{tasks:additionsTasks}});
    if (path.endsWith('/disable-clients/preview') && disablePreview) return route.fulfill({json:disablePreview});
    const additionId=path.split('/additions/tasks/')[1];
    if (additionId && additionsTasks.some(item => item.id === additionId)) return route.fulfill({json:additionsTasks.find(item => item.id === additionId)});
    const batchId=path.split('/additions/batches/')[1];
    if (batchId && batches[batchId]) return route.fulfill({json:{batch_id:batchId,revision:1,expires_at_ms:Date.now()+60000,...batches[batchId]}});
    if (path.endsWith('/log')) return route.fulfill({json:{lines:['Fixture operation log',`Fixture log path: ${path}`],truncated:false}});
    return route.fulfill({json:{lines:[],items:[],batches:[]}});
  });
  await page.goto(`http://127.0.0.1:${vite.httpServer.address().port}/test/mods-browser/fixture.html${state}`);
  await page.getByRole('button',{name:'查看 Example Mod 的详情',exact:true}).first().waitFor();
  t.after(() => assert.deepEqual(errors,[], 'no React/runtime errors'));
  return {page,mutations,reads,operationReads,setTasks:value => {tasks=value;},setAdditionsTasks:value => {additionsTasks=value;}};
}

upgradeCases(fixture, mod, base);

test('duplicate IDs and identical hashes retain separately addressable files', async t => {
  const files = [mod(), mod({file:'example-copy.jar'}), mod({file:'example-next.jar.disabled',enabled:false,version:'2.0',hashes:{sha1:'other',sha512:'other'}})];
  const {page,mutations} = await fixture(t,{mods:files});
  assert.equal(await page.locator('tbody tr').count(),3);
  const row=page.locator('tbody tr').filter({hasText:'example-copy.jar'});
  await row.getByRole('button',{name:'查看 Example Mod 的详情',exact:true}).click();
  const dialog=page.getByRole('dialog',{name:'模组详情'});
  await dialog.getByText('example-copy.jar',{exact:true}).first().waitFor();
  assert.equal(await dialog.getByText('example.jar',{exact:true}).count(),0);
  assert.deepEqual(mutations,[]);
});

test('duplicate badges distinguish top-level collisions from bundled components and aliases', async t => {
  const files = [mod(), mod({file:'older.jar.disabled',enabled:false}), mod({file:'bundle.jar',mod_id:'bundle'})];
  const diagnostic = {operation_id:'fixture', candidates:[], counts:{}, duplicate_groups_schema:2, duplicate_groups:[
    {kind:'mod_id',key:'example',files:[files[0].file,files[1].file],enabled_count:1},
    {kind:'sha512',key:'def',files:[files[0].file,files[1].file],enabled_count:1},
  ], local_facts:[{file:'bundle.jar',provided:[
    {id:'cloth-config',provider_mod_id:'cloth-config',provider_version:'11.1.136',depth:2},
    {id:'cloth-config2',provider_mod_id:'cloth-config',provider_version:'11.1.136',depth:2},
    {id:'bundle_api',provider_mod_id:'bundle',depth:1},
  ]}]};
  const {page,mutations} = await fixture(t,{mods:files,diagnostic});
  const rows=page.locator('tbody tr');
  await rows.filter({hasText:'example.jar'}).getByText('顶层 ID 重复：example · 1/2 份启用').waitFor();
  await rows.filter({hasText:'older.jar.disabled'}).getByText('相同文件 · 1/2 份启用').waitFor();
  const bundle=rows.filter({hasText:'bundle.jar'});
  assert.equal(await bundle.getByText(/顶层 ID 重复|相同文件/).count(),0);
  await bundle.getByRole('button',{name:'查看 Example Mod 的详情',exact:true}).click();
  const dialog=page.getByRole('dialog',{name:'模组详情'});
  await dialog.getByText('内嵌组件与别名（3 项）').click();
  await dialog.getByText('提供的别名：cloth-config2 · 声明者：cloth-config · 11.1.136').waitFor();
  await dialog.getByText('提供的别名：bundle_api').waitFor();
  assert.deepEqual(mutations,[]);
});

test('upgrade chooser switches exact projects and backing out creates no operation', async t => {
  const projects = [{provider:'modrinth',project_id:'mr-example',version_id:'old'},{provider:'curseforge',project_id:'1234',file_id:'25'}];
  const versionQueries=[];
  const {page,mutations} = await fixture(t,{mods:[mod({platforms:projects,upgrade_projects:projects})],respond:url=>{
    if (!url.pathname.startsWith('/api/catalog/mods/')) return undefined;
    if (!url.pathname.endsWith('/versions')) return {project_id:url.pathname.split('/').at(-1),name:'Example Mod'};
    versionQueries.push([url.pathname,url.searchParams.get('game_version'),url.searchParams.get('loader')]);
    return {versions:[{version_id:'new',name:'Example 2',game_versions:['1.21.1'],loaders:['fabric'],release_type:'release'}],pagination:{offset:0,limit:16,returned:1,total:1,has_more:false}};
  }});
  await page.getByRole('button',{name:'查看 Example Mod 的详情',exact:true}).click();
  await page.getByRole('button',{name:'版本升级',exact:true}).click();
  const dialog=page.getByRole('dialog',{name:'版本升级',exact:true});
  await dialog.getByRole('button',{name:'使用此版本升级'}).waitFor();
  await dialog.getByRole('button',{name:'CurseForge',exact:true}).click();
  await dialog.getByRole('button',{name:'使用此版本升级'}).waitFor();
  await dialog.getByRole('button',{name:'返回模组详情'}).click();
  await page.getByRole('dialog',{name:'模组详情',exact:true}).waitFor();
  assert.deepEqual(versionQueries,[['/api/catalog/mods/modrinth/mr-example/versions','1.21.1','fabric'],['/api/catalog/mods/curseforge/1234/versions','1.21.1','fabric']]);
  assert.deepEqual(mutations,[]);
});
test('header exposes maintenance actions with icons and explanatory tooltips, without More', async t => {
  const {page,mutations} = await fixture(t);
  assert.ok(await page.getByRole('heading',{name:'模组管理'}).evaluate(e => e.classList.contains('ui-panel-title')));
  const header=page.locator('section > header');
  assert.ok(await header.evaluate(e => e.classList.contains('ui-page-header')));
  for (const width of [1280,390]) {
    await page.setViewportSize({width,height:900});
    const bounds=await header.evaluate(e => {
      const panel=e.parentElement, h=e.getBoundingClientRect(), p=panel.getBoundingClientRect(), css=getComputedStyle(panel);
      return {left:h.left-p.left,top:h.top-p.top,width:h.width,innerWidth:panel.clientWidth,borderLeft:parseFloat(css.borderLeftWidth),borderTop:parseFloat(css.borderTopWidth)};
    });
    assert.equal(bounds.left,bounds.borderLeft,`flush left at ${width}px`);
    assert.equal(bounds.top,bounds.borderTop,`flush top at ${width}px`);
    assert.equal(bounds.width,bounds.innerWidth,`full-width header at ${width}px`);
  }
  await page.setViewportSize({width:1280,height:900});
  assert.equal(await page.locator('header summary').count(),0);
  for (const name of ['添加模组','检查模组','更新模组信息','清除缓存']) {
    const button=page.getByRole('button',{name,exact:true});
    assert.ok(await button.isVisible());
    assert.equal(await button.locator('svg').count(),1);
    assert.ok(await button.evaluate(e => e.classList.contains('ui-btn')));
  }
  assert.equal(await page.getByRole('button',{name:'清除缓存',exact:true}).locator('.lucide-broom').count(),1);
  assert.match(await page.getByRole('button',{name:'清除缓存',exact:true}).getAttribute('title'),/不删除模组文件/);
  await page.getByRole('button',{name:'更新模组信息',exact:true}).click();
  await page.waitForFunction(() => !document.querySelector('header button:disabled'));
  await page.getByRole('button',{name:'检查模组',exact:true}).click();
  assert.deepEqual(mutations.map(({path,method,header}) => ({path,method,header})),[
    {path:base+'/sync',method:'POST',header:'1'}, {path:base+'/diagnostics',method:'POST',header:'1'},
  ]);
});

test('icon, text and keyboard-accessible detail action open the same details without the old link', async t => {
  const {page,mutations} = await fixture(t);
  const row=page.locator('tbody tr').first();
  assert.equal(await row.getByText('详细介绍与依赖分析',{exact:true}).count(),0);
  const region=row.getByRole('button',{name:'查看 Example Mod 的详细介绍与依赖分析',exact:true});
  for (const target of [region.locator('svg'),region.getByText('Example Mod',{exact:true})]) {
    await target.click();
    await page.getByRole('dialog',{name:'模组详情',exact:true}).waitFor();
    assert.ok(await page.getByText('Local summary',{exact:true}).isVisible());
    await page.keyboard.press('Escape');
  }
  const details=row.getByRole('button',{name:'查看 Example Mod 的详情',exact:true});
  await details.focus(); await page.keyboard.press('Enter');
  await page.getByRole('dialog',{name:'模组详情',exact:true}).waitFor();
  await page.keyboard.press('Escape');
  assert.ok(await details.evaluate(e => e === document.activeElement),'focus returns to details trigger');
  assert.deepEqual(mutations,[]);
  await page.getByRole('textbox',{name:'搜索模组'}).fill('not-present');
  await page.getByText('没有匹配的模组',{exact:true}).waitFor();
  await page.getByRole('textbox',{name:'搜索模组'}).fill('example');
  await page.getByRole('combobox',{name:'筛选模组'}).selectOption('disabled');
  await page.getByText('没有匹配的模组',{exact:true}).waitFor();
});

test('icon-only delete retains accessible name and opens server impact preview, never direct deletion', async t => {
  const {page,mutations} = await fixture(t);
  const del=page.getByRole('button',{name:'删除 Example Mod',exact:true});
  assert.equal((await del.textContent()).trim(),'');
  assert.equal(await del.getAttribute('title'),'删除 Example Mod');
  assert.equal(await del.locator('.lucide-trash-2').count(),1);
  await del.click();
  const dialog=page.getByRole('dialog',{name:'删除模组与反向依赖影响',exact:true});
  await dialog.waitFor();
  await dialog.getByText('Fixture: preview requires a new plan',{exact:true}).waitFor();
  assert.deepEqual(mutations,[{path:base+'/impact/preview',method:'POST',body:{action:'delete',file:'example.jar',cascade_files:[]},header:'1'}]);
});

test('dormant required consumers are informational in delete preview', async t => {
  const {page,mutations} = await fixture(t);
  await page.route('**/mods/impact/preview', route => route.fulfill({json:{
    confirmation_token:'fixture',action:'delete',file:'example.jar',cascade_files:[],dependents:[],
    warnings:[],requires_ack:false,dormant_required_consumers:['sleeping.jar.disabled'],
  }}));
  await page.getByRole('button',{name:'删除 Example Mod',exact:true}).click();
  const dialog=page.getByRole('dialog',{name:'删除模组与反向依赖影响',exact:true});
  await dialog.getByText('sleeping.jar.disabled',{exact:true}).waitFor();
  assert.equal(await dialog.getByRole('checkbox').count(),0);
  assert.equal(await dialog.getByRole('button',{name:'确认删除',exact:true}).isEnabled(),true);
  assert.deepEqual(mutations,[],'preview did not commit or mutate any file');
});

test('clear cache still requires confirmation and cancellation makes no request', async t => {
  const {page,mutations} = await fixture(t);
  const clear=page.getByRole('button',{name:'清除缓存',exact:true});
  await clear.click();
  const dialog=page.getByRole('dialog',{name:'清除识别缓存',exact:true});
  await dialog.getByText('不会删除 JAR 文件，也不会删除历史事件日志。',{exact:true}).waitFor();
  await dialog.getByRole('button',{name:'取消',exact:true}).click();
  assert.deepEqual(mutations,[]);
  await clear.click();
  await dialog.getByRole('button',{name:'确认清理',exact:true}).click();
  await dialog.waitFor({state:'detached'});
  await page.getByText('暂无模组文件',{exact:true}).waitFor();
  assert.deepEqual(mutations.map(({path,method,header})=>({path,method,header})),[{path:base+'/metadata',method:'DELETE',header:'1'}]);
});

test('running and protected mods keep mutation locks while details remain available', async t => {
  const {page,mutations} = await fixture(t,{state:'?state=RUNNING'});
  for (const name of ['添加模组','停用','删除 Example Mod']) assert.ok(await page.getByRole('button',{name,exact:true}).isDisabled());
  assert.equal(await page.getByRole('button',{name:'删除 Example Mod',exact:true}).getAttribute('title'),'需先停止实例');
  assert.ok(await page.getByRole('button',{name:'更新模组信息',exact:true}).isEnabled());
  await page.getByRole('button',{name:'查看 Example Mod 的详情',exact:true}).click();
  await page.getByRole('dialog',{name:'模组详情',exact:true}).waitFor();
  assert.deepEqual(mutations,[]);
});

test('active maintenance keeps its own monitor trigger available but locks file mutations and cache clearing', async t => {
  const {page,mutations} = await fixture(t,{tasks:{sync:task({id:'scan',status:'running',phase:'hashing'})}});
  await page.waitForFunction(() => [...document.querySelectorAll('button')].find(e => e.textContent.trim() === '停用')?.disabled);
  for (const name of ['添加模组','清除缓存','停用','删除 Example Mod']) assert.ok(await page.getByRole('button',{name,exact:true}).isDisabled());
  assert.ok(await maintenanceButton(page,'sync').isEnabled(),'the corresponding action restores monitoring instead of remaining disabled');
  assert.deepEqual(mutations,[]);
});

test('protected file flags independently disable toggle and delete', async t => {
  const {page,mutations} = await fixture(t,{mods:[mod({toggleable:false,deletable:false})]});
  assert.ok(await page.getByRole('button',{name:'停用',exact:true}).isDisabled());
  const del=page.getByRole('button',{name:'删除 Example Mod',exact:true});
  assert.ok(await del.isDisabled());
  assert.equal(await del.getAttribute('title'),'此模组不允许删除');
  assert.deepEqual(mutations,[]);
});

test('enable retains confirmation and disable retains server impact preview', async t => {
  const {page,mutations} = await fixture(t,{mods:[mod(),mod({file:'disabled.jar',name:'Disabled Mod',enabled:false})]});
  await page.getByRole('button',{name:'启用',exact:true}).click();
  const enable=page.getByRole('dialog',{name:'启用模组',exact:true});
  await enable.waitFor();
  assert.deepEqual(mutations,[]);
  await enable.getByRole('button',{name:'取消',exact:true}).click();
  await page.getByRole('button',{name:'停用',exact:true}).click();
  const disable=page.getByRole('dialog',{name:'停用模组与反向依赖影响',exact:true});
  await disable.waitFor();
  await disable.getByText('Fixture: preview requires a new plan',{exact:true}).waitFor();
  assert.deepEqual(mutations,[{path:base+'/impact/preview',method:'POST',body:{action:'disable',file:'example.jar',cascade_files:[]},header:'1'}]);
});

const task = (overrides = {}) => ({id:'task',kind:'sync',status:'succeeded',phase:'finished',total:3,completed:3,hashed:3,failed:0,cancel_requested:false,...overrides});
const maintenanceButton = (page,kind) => page.locator('section > header').getByRole('button',{name:kind === 'sync' ? /^更新模组信息/ : /^检查模组/});
const monitor = page => page.getByRole('dialog');

async function assertCleanHome(page) {
  assert.equal(await page.getByRole('dialog').count(),0,'no monitor is opened automatically');
  assert.equal(await page.locator('.mc-operation-log:visible').count(),0,'no visible operation log on the homepage');
  assert.equal(await page.getByRole('button',{name:/近期记录|收起日志/}).count(),0,'no local history or inline-log controls');
  assert.equal(await page.getByRole('button',{name:/信息同步 ·|依赖分析 ·/}).count(),0,'no routine task cards on the mod homepage');
}
async function minimize(page) {
  await monitor(page).getByRole('button',{name:/^最小化/}).first().click();
  await monitor(page).waitFor({state:'detached'});
  await assertCleanHome(page);
}

// These are UI/API-contract tests: every endpoint is intercepted, no real instance is contacted.
test('routine task history has no homepage cards, inline logs, or automatic monitor', async t => {
  const {page,mutations,reads} = await fixture(t,{
    tasks:{sync:task(),diagnosis:task({id:'diagnosis',kind:'diagnosis',status:'failed',error:'Historical check failure'})},
    additionsTasks:[task({id:'old-upload',kind:'upload_inspect',status:'cancelled'})],
  });
  await assertCleanHome(page);
  assert.equal(await page.getByRole('button',{name:/上传模组检查 ·/}).count(),0);
  assert.equal(await page.getByText('Historical check failure',{exact:true}).count(),0);
  assert.equal(reads.some(path => path.endsWith('/log')),false,'hidden history does not fetch logs');
  assert.deepEqual(mutations,[]);
});

for (const kind of ['sync','diagnosis']) {
  test(`${kind}: corresponding button restores a running operation, minimizes and restores after reload without creating a task`, async t => {
    const running=task({id:`live-${kind}`,log_id:`${kind}-log`,kind,status:'running',phase:kind === 'sync' ? 'hashing' : 'diagnosing',completed:1});
    const {page,mutations,reads} = await fixture(t,{tasks:{[kind]:running}});
    await page.waitForFunction(() => [...document.querySelectorAll('button')].find(e => e.textContent.trim() === '停用')?.disabled);
    await assertCleanHome(page);
    await maintenanceButton(page,kind).click();
    await monitor(page).getByText('Fixture operation log',{exact:false}).waitFor();
    assert.ok(reads.includes(`/api/instances/fixture/mod-scans/${kind}-log/log`));
    assert.match(await monitor(page).innerText(),kind === 'sync' ? /核对文件/ : /依赖分析中/);
    await minimize(page);
    await maintenanceButton(page,kind).click();
    await monitor(page).getByText('Fixture operation log',{exact:false}).waitFor();
    assert.equal(await page.getByRole('dialog').count(),1,'exactly one monitor');
    await minimize(page);
    await page.reload();
    await page.getByRole('button',{name:'查看 Example Mod 的详情',exact:true}).waitFor();
    await assertCleanHome(page);
    await maintenanceButton(page,kind).click();
    await monitor(page).getByText('Fixture operation log',{exact:false}).waitFor();
    assert.deepEqual(mutations,[],'open, minimize, restore and reload never POST a replacement operation or cancellation');
  });

  test(`${kind}: a new operation opens monitoring, repeated recovery creates only one task, completion remains readable`, async t => {
    const running=task({id:`new-${kind}`,log_id:`new-${kind}-log`,kind,status:'running',phase:kind === 'sync' ? 'hashing' : 'diagnosing',completed:1});
    const {page,mutations,setTasks} = await fixture(t,{startTasks:{[kind]:running}});
    await maintenanceButton(page,kind).dblclick();
    await monitor(page).getByText('Fixture operation log',{exact:false}).waitFor();
    await minimize(page);
    await maintenanceButton(page,kind).click();
    await monitor(page).getByText('Fixture operation log',{exact:false}).waitFor();
    setTasks({[kind]:task({...running,status:'succeeded',phase:'finished',completed:3})});
    await monitor(page).getByText(/已完成/).first().waitFor();
    assert.match(await monitor(page).innerText(),kind === 'sync' ? /信息同步 · 已完成/ : /依赖分析 · 已完成/,'completion identifies the operation and its result in user-readable language');
    assert.ok(await monitor(page).getByText('Fixture operation log',{exact:false}).isVisible(),'log remains readable after completion');
    assert.deepEqual(mutations.map(({path,method,header}) => ({path,method,header})),[
      {path:base+(kind === 'sync' ? '/sync' : '/diagnostics'),method:'POST',header:'1'},
    ]);
    await page.keyboard.press('Escape');
    await monitor(page).waitFor({state:'detached'});
    await assertCleanHome(page);
  });
}

test('queued diagnosis restores monitoring during prerequisite sync, then follows analysis progress without another POST', async t => {
  const sync=task({id:'prerequisite',log_id:'prerequisite',status:'running',phase:'syncing',completed:1});
  const diagnosis=task({id:'dependent',log_id:'dependent-log',kind:'diagnosis',status:'queued',phase:'waiting_sync',depends_on:'prerequisite',completed:0});
  const {page,mutations,reads,setTasks}=await fixture(t,{tasks:{sync,diagnosis}});
  await maintenanceButton(page,'diagnosis').click();
  await monitor(page).getByText('Fixture log path: /api/instances/fixture/mod-scans/prerequisite/log',{exact:false}).waitFor();
  await monitor(page).getByText(/等待信息同步/).first().waitFor();
  assert.ok(reads.includes('/api/instances/fixture/mod-scans/prerequisite/log'),'waiting analysis exposes the prerequisite operation log');
  setTasks({sync:task({...sync,status:'succeeded',phase:'finished'}),diagnosis:task({...diagnosis,status:'running',phase:'diagnosing'})});
  await monitor(page).getByText(/依赖分析中/).first().waitFor();
  await monitor(page).getByText('Fixture log path: /api/instances/fixture/mod-scans/dependent-log/log',{exact:false}).waitFor();
  assert.deepEqual(mutations,[]);
});

for (const status of ['failed','cancelled']) {
  test(`an observed ${status} operation retains a readable terminal result in its open dialog`, async t => {
    const running=task({id:'terminal',log_id:'terminal-log',status:'running',phase:'hashing',completed:1});
    const {page,mutations,setTasks}=await fixture(t,{tasks:{sync:running}});
    await maintenanceButton(page,'sync').click();
    await monitor(page).getByText('Fixture operation log',{exact:false}).waitFor();
    setTasks({sync:task({...running,status,phase:'finished',error:status === 'failed' ? 'Fixture metadata source unavailable' : null})});
    await monitor(page).getByText(status === 'failed' ? /失败/ : /已取消/).first().waitFor();
    if (status === 'failed') assert.ok(await monitor(page).getByText('Fixture metadata source unavailable',{exact:true}).isVisible());
    assert.ok(await monitor(page).getByText('Fixture operation log',{exact:false}).isVisible());
    assert.deepEqual(mutations,[]);
  });
}

const criticalCases = [
  {name:'interrupted installation',value:{kind:'install',status:'interrupted',changed_files:['installed.jar']},text:'已实际改动文件：installed.jar'},
  {name:'configuration publication',value:{kind:'install',status:'running',phase:'finalizing'},text:/模组安装/},
  {name:'follow-up analysis failure',value:{kind:'install',refresh_error:'Fixture follow-up analysis failed'},text:/Fixture follow-up analysis failed/},
  {name:'failed recovery',value:{kind:'recovery_accept',status:'failed',error:'Fixture recovery required'},text:'Fixture recovery required'},
  {name:'failed installation',value:{kind:'install',status:'failed',error:'Fixture installation failed'},text:'Fixture installation failed'},
  {name:'unconfirmed upload plan',value:{kind:'upload_inspect',phase:'plan_ready',plan_expires_at_ms:Date.now()+60000},action:'确认安装'},
  {name:'dependency selection',value:{kind:'community_batch',phase:'selection_ready',batch_id:'select'},action:'选择前置模组'},
  {name:'missing files',value:{kind:'community_batch',phase:'awaiting_files',batch_id:'files'},action:'补齐文件'},
  {name:'final review',value:{kind:'community_batch',phase:'final_review',batch_id:'review'},action:'确认安装'},
  {name:'partial file changes',value:{kind:'community_prepare',status:'failed',changed_files:['partial.jar']},text:'已实际改动文件：partial.jar'},
];
for (const {name,value,text,action} of criticalCases) {
  test(`important ${name} remains readable without homepage task cards or implicit resubmission`, async t => {
    const pending=Boolean(action || value.status === 'running');
    const terminal=task({id:'important',...value,...(value.plan_expires_at_ms ? {plan_expires_at_ms:Date.now()+60000} : {})});
    const initial=pending ? terminal : task({id:'important',kind:value.kind,status:'running',phase:'installing',completed:1});
    const {page,mutations,setAdditionsTasks}=await fixture(t,{
      additionsTasks:[initial],
      batches:value.batch_id ? {[value.batch_id]:{phase:value.phase}} : {},
    });
    await assertCleanHome(page);
    await page.locator('section > header').getByRole('button',{name:value.kind === 'recovery_accept' ? /^确认恢复现状/ : /^添加模组/}).click();
    await monitor(page).getByText('Fixture operation log',{exact:false}).waitFor();
    if (!pending) setAdditionsTasks([terminal]);
    if (action) await monitor(page).getByRole('button',{name:action,exact:true}).waitFor();
    if (text) await monitor(page).getByText(text,{exact:typeof text === 'string'}).first().waitFor();
    await minimize(page);
    // An observed terminal result uses the fallback log entry, not a historical task replacing Add Mods.
    const reopen=pending ? page.locator('section > header').getByRole('button',{name:/^添加模组/}) : page.getByRole('button',{name:'查看模组操作日志',exact:true});
    await reopen.click();
    await monitor(page).getByText('Fixture operation log',{exact:false}).waitFor();
    assert.deepEqual(mutations,[],'opening or restoring critical work never silently resubmits installation or recovery');
  });
}

for (const kind of ['install','upload_inspect','community_prepare']) {
  test(`active ${kind} restores via Add Mods after a page reload, without POST or automatic log`, async t => {
    const {page,mutations}=await fixture(t,{additionsTasks:[task({id:'active-addition',log_id:'addition-log',kind,status:'running',phase:'inspecting',completed:1})]});
    await assertCleanHome(page);
    await page.locator('section > header').getByRole('button',{name:/^添加模组/}).click();
    await monitor(page).getByText('Fixture operation log',{exact:false}).waitFor();
    await minimize(page);
    await page.reload();
    await page.getByRole('button',{name:'查看 Example Mod 的详情',exact:true}).waitFor();
    await assertCleanHome(page);
    await page.locator('section > header').getByRole('button',{name:/^添加模组/}).click();
    await monitor(page).getByText('Fixture operation log',{exact:false}).waitFor();
    assert.deepEqual(mutations,[]);
  });
}

test('client-only batch disable still requires a server preview and explicit confirmation', async t => {
  const {page,mutations,reads}=await fixture(t,{
    diagnostic:{operation_id:'report',candidates:['example.jar'],counts:{client:1}},
    disablePreview:{report_id:'report',revision:1,candidate_count:1,cascade_count:0,total_count:1,files:[{file:'example.jar',reason:'client_candidate',causes:[]}],inventory_hash:'fixture-hash',confirmation_token:'fixture-confirmation'},
  });
  await page.getByRole('button',{name:'查看建议',exact:true}).click();
  const preview=page.getByRole('dialog',{name:'确认停用客户端模组',exact:true});
  await preview.getByRole('button',{name:'确认停用 1 个模组',exact:true}).waitFor();
  assert.ok(reads.includes(base+'/disable-clients/preview'));
  assert.deepEqual(mutations,[],'preview does not mutate files');
  await preview.getByRole('button',{name:'取消',exact:true}).click();
  assert.deepEqual(mutations,[],'cancelling preview does not disable any file');
  await page.getByRole('button',{name:'查看建议',exact:true}).click();
  await preview.getByRole('button',{name:'确认停用 1 个模组',exact:true}).click();
  await preview.waitFor({state:'detached'});
  assert.deepEqual(mutations,[{path:base+'/disable-clients',method:'POST',body:{confirmation_token:'fixture-confirmation'},header:'1'}]);
});


test('continuing a dependency batch opens its existing selection, and minimize preserves the same workflow without a new batch', async t => {
  const batch={phase:'selection_ready',instance_id:'fixture',created_at_ms:Date.now(),current_task_id:null,cancel_requested:false,
    selection_complete:true,selection_token:'fixture-selection',
    items:[{item_id:'root',identity:{provider:'modrinth',project_id:'fixture-project',version_id:'fixture-version'},project_id:'fixture-project',declared_version_id:'fixture-version',name:'Fixture batch root',role:'root',selected:true,user_selected:true,locked:true,locked_by:[],metadata_state:'resolved',installed_state:'not_matched',satisfied_by:null,needs_acquisition:true,file_id:null}],
    files:[],environment_checks:[],issues:[],progress:{completed:1,total:1,current_file:null},
    capabilities:{can_select:true,can_acquire:true,can_retry:false,can_upload:false,can_sync_modrinth:false,can_commit:false,can_cancel:true},
    plan:null,execution_task_id:null,changed_files:[],refresh_error:null};
  const {page,mutations,reads}=await fixture(t,{additionsTasks:[task({id:'selection-task',kind:'community_batch',phase:'selection_ready',batch_id:'existing-batch'})],batches:{'existing-batch':batch}});
  await page.locator('section > header').getByRole('button',{name:/^添加模组/}).click();
  await monitor(page).getByRole('button',{name:'选择前置模组',exact:true}).click();
  const selection=page.getByRole('dialog',{name:'选择前置模组',exact:true});
  await selection.getByText('Fixture batch root',{exact:true}).waitFor();
  assert.ok(reads.includes(base+'/additions/batches/existing-batch'));
  await selection.getByRole('button',{name:/^最小化/}).first().click();
  await selection.waitFor({state:'detached'});
  await assertCleanHome(page);
  await page.locator('section > header').getByRole('button',{name:/^添加模组/}).click();
  await selection.getByText('Fixture batch root',{exact:true}).waitFor();
  assert.equal(await page.getByRole('dialog').count(),1);
  assert.deepEqual(mutations,[],'batch continuation/minimize/restore never POSTs create, selection, acquire or cancellation');
});


const mutationKinds = [
  {kind:'mod_enable',label:'启用模组',binding:'event-file'},
  {kind:'mod_disable',label:'停用模组',binding:'event-files'},
  {kind:'mod_delete',label:'删除模组',binding:'result-file'},
  {kind:'mod_impact_disable',label:'联动停用模组',binding:'result-target'},
  {kind:'mod_impact_delete',label:'联动删除模组',binding:'event-files'},
  {kind:'mod_disable_clients',label:'停用客户端模组',binding:'event-file'},
];
const mutationDetail = (kind,{status='running',binding='none',file='example.jar'} = {}) => {
  const id=`public-${kind}`;
  const operation={id,sequence:1,instance_id:'fixture',kind,source_id:`source-${kind}`,context:null,
    status,phase:status === 'running' ? 'executing' : 'blocked',started_at:'2026-11-20T01:00:00Z',updated_at:'2026-11-20T01:00:00Z',finished_at:null,
    progress:{completed:0,total:1,unit:'files'},result:null,blockers:[],cleanup:'retained',
    capabilities:{delete:false,cancel_url:null,resolve_url:null},logs:[{kind:'scan',id:`${id}-log`,owned:true}]};
  const events=[];
  if (binding.startsWith('event-')) events.push({id:1,kind:'mod_changed',created_at:'2026-11-20T01:00:00Z',log_id:null,
    message:'Fixture mutation audit',details:{unified_operation_id:id,...(binding === 'event-files' ? {files:[file]} : {file})}});
  if (binding.startsWith('result-')) operation.result={code:'fixture_partial',payload:{},issues:[],item_results:[binding === 'result-target' ? {target:file} : {file}]};
  // Neither another operation's file event nor a matching filename in prose may bind this operation to a row.
  if (binding === 'none') events.push({id:2,kind:'mod_changed',created_at:'2026-11-20T01:00:00Z',log_id:null,
    message:'Fixture unrelated audit mentions example.jar',details:{unified_operation_id:'different-operation',file:'example.jar'}});
  return {operation,events,events_truncated:false};
};
const publicMutationDialog = page => page.getByRole('dialog',{name:'模组写操作详情与日志',exact:true});

async function restorePublicMutation(t,{detail,entry,rowBound=false}) {
  const {page,mutations,reads,operationReads}=await fixture(t,{mutationDetails:[detail]});
  // Recovery must work from server running/blocked state after a real page reload, not just component-local state.
  await page.reload();
  await page.getByRole('button',{name:'查看 Example Mod 的详情',exact:true}).waitFor();
  const trigger=entry(page);
  await trigger.waitFor();
  await assertCleanHome(page);
  if (rowBound) {
    assert.ok(await trigger.locator('..').evaluate(e => Boolean(e.closest('tbody tr'))),'the actual inventory row owns the recovery button');
  } else {
    assert.ok(await trigger.evaluate(e => Boolean(e.closest('header'))),'unbound operations have a header fallback, not an inferred row binding');
  }
  const logPath=`/api/instances/fixture/mod-scans/${detail.operation.id}-log/log`;
  for (let attempt=0;attempt<2;attempt++) {
    await trigger.click();
    const dialog=publicMutationDialog(page);
    await dialog.getByText(`Fixture log path: ${logPath}`,{exact:false}).waitFor();
    assert.equal(await page.getByRole('dialog').count(),1,'restoring a write operation creates exactly one visible dialog');
    await dialog.getByRole('button',{name:'最小化模组写操作详情与日志',exact:true}).click();
    await dialog.waitFor({state:'detached'});
    await assertCleanHome(page);
  }
  assert.ok(operationReads.includes('running'),'queries the shared running operations API');
  assert.ok(operationReads.includes('blocked'),'queries the shared blocked operations API');
  assert.ok(reads.includes(`/api/instances/fixture/operations/${detail.operation.id}`),'recovers structured operation details');
  assert.ok(reads.includes(logPath),'opens the selected operation log, not a different row or task');
  assert.deepEqual(mutations,[],'refresh, open, minimize and reopen never POST enable, disable, delete, impact, cache-clear or cancellation');
}

for (const [index,{kind,label,binding}] of mutationKinds.entries()) {
  test(`public mutation ${kind}: refresh restores the actual row action and minimizes/reopens without another POST`, async t => {
    const status=index % 2 ? 'blocked' : 'running';
    const detail=mutationDetail(kind,{status,binding});
    const deletion=kind === 'mod_delete' || kind === 'mod_impact_delete';
    await restorePublicMutation(t,{detail,rowBound:true,entry:page => {
      const row=page.locator('tbody tr').filter({has:page.getByRole('button',{name:'查看 Example Mod 的详情',exact:true})});
      return row.getByRole('button',{name:deletion ? '查看 Example Mod 的删除操作' : new RegExp(`^${label} · `),exact:deletion});
    }});
  });

  test(`public mutation ${kind}: unbound fallback survives refresh and minimizes/reopens without POST`, async t => {
    // Exercise both a truly unbound operation and one whose explicit target is no longer in inventory.
    const detail=mutationDetail(kind,{status:index % 2 ? 'running' : 'blocked',binding:index % 2 ? 'event-file' : 'none',file:'removed.jar'});
    await restorePublicMutation(t,{detail,entry:page => page.locator('section > header').getByRole('button',{name:new RegExp(`^${label} · `)})});
  });
}

test('public mutation mod_metadata_clear: refresh restores the cache button and minimizes/reopens without clearing again', async t => {
  await restorePublicMutation(t,{detail:mutationDetail('mod_metadata_clear',{status:'running'}),
    entry:page => page.locator('section > header').getByRole('button',{name:/^清除缓存 · /})});
});

test('old client report separates server policy, unverified files and a real platform issue; rescan is explicit', async t => {
  const local = {source:'file',dependency_id:'cloth-config',kind:'required',status:'client_unverified',verification_scope:'client_files'};
  const item = mod({environment:'client_only', diagnosis:{compatible:false,incompatible_reason:'仅客户端模组',metadata_assessment:{auto_disable:true},dependencies:[
    {mod_id:'cloth-config',kind:'depends',status:'ambiguous_provider',display_status:'client_unverified',verification_scope:'client_files'},
    {mod_id:'modrinth:other',status:'missing'}]}, dependency_relations:{available:true,verification_scope:'client_files',client_inventory_complete:false,
      outgoing:[{...local,source_file:'example.jar',target_file:null,evidence:[local]}],incoming:[]}});
  const {page,mutations} = await fixture(t,{mods:[item]});
  const row=page.locator('tbody tr').first();
  const text=await row.innerText();
  for(const expected of ['仅客户端','服务端不适用 · 建议停用','客户端文件未核验','依赖异常']) assert.ok(text.includes(expected),text);
  assert.doesNotMatch(text,/服务端不兼容|依赖来源不唯一/);
  await page.getByLabel('筛选模组').selectOption('problems');
  await row.getByRole('button',{name:'查看 Example Mod 的详情',exact:true}).click();
  const dialog=page.getByRole('dialog',{name:'模组详情'});
  await dialog.getByText('客户端文件检查',{exact:true}).waitFor();
  assert.doesNotMatch(await dialog.getByRole('row').filter({hasText:'cloth-config'}).innerText(),/未匹配|缺少依赖|依赖来源不唯一/);
  assert.deepEqual(mutations,[]);
  await Promise.all([page.waitForResponse(r => new URL(r.url()).pathname === base+'/diagnostics' && r.request().method() === 'POST'),
    dialog.getByRole('button',{name:'重新检查模组'}).click()]);
  assert.deepEqual(mutations.map(m=>m.path),[base+'/diagnostics']);
});

test('Sodium local client match and exact release mismatch stay distinct in list, filters and evidence', async t => {
  const local={source:'file',verification_scope:'client_files',dependency_id:'sodium',status:'satisfied',status_label:'客户端候选文件版本符合声明',version_range:'~0.5.11',target_version:'0.5.11'};
  const platform={source:'modrinth',dependency_id:'modrinth:Sodium@OtherRelease',status:'version_mismatch',status_label:'已找到对应模组，但版本不符合要求'};
  const mixed={source:'file',source_file:'example.jar',target_file:'sodium.jar',dependency_id:'sodium',kind:'required',status:'mixed',status_label:'来源检查结果不同，请查看证据',evidence:[local,platform]};
  const item=mod({environment:'client',diagnosis:{compatible:false,dependencies:[{mod_id:'sodium',kind:'depends',status:'missing',display_status:'satisfied',verification_scope:'client_files'}]},
    dependency_relations:{verification_scope:'client_files',client_inventory_complete:true,available:true,outgoing:[mixed],incoming:[]}});
  const {page}=await fixture(t,{mods:[item]});
  await page.getByLabel('筛选模组').selectOption('problems');
  const modRow=page.getByRole('row').filter({hasText:'example.jar'});
  assert.match(await modRow.innerText(),/来源检查结果不同/);
  assert.doesNotMatch(await modRow.innerText(),/已核对客户端文件|服务端不兼容|客户端文件依赖异常/);
  await modRow.getByRole('button',{name:'查看 Example Mod 的详情',exact:true}).click();
  const dialog=page.getByRole('dialog',{name:'模组详情'});
  await dialog.getByLabel('筛选依赖').selectOption('problems');
  const group=dialog.getByRole('row').filter({hasText:'状态分歧'});
  await group.getByText(/平台声明核对的是对应发布/).waitFor();
  await group.getByRole('button',{name:/来源证据/}).click();
  const details=dialog.getByRole('row').filter({hasText:'来源证据列表'});
  for(const text of ['客户端文件检查','客户端候选文件版本符合声明','约束：~0.5.11','平台发布关系','modrinth:Sodium@OtherRelease','已找到对应模组，但版本不符合要求'])
    await details.getByText(text,{exact:true}).waitFor();
});

test('client file evidence shows older candidate versions; only a confirmed primary proves its own identity', async t => {
  const edge = (id,status,extra={}) => {
    const ev = {source:'file',dependency_id:id,status,version_range:'>=2.0',verification_scope:'client_files',...extra};
    return {...ev,source_file:'example.jar',target_file:extra.alias_summary?.primary_file ?? null,kind:'required',evidence:[ev]};
  };
  const summary = {primary_id:'api',alias_file_count:1,examples:[{file:'carrier.jar',owner:'different-component',version:'2.1'}]};
  const outgoing=[edge('cloth-config','client_candidates_mixed',{provider_summary:{owner:'cloth-config',file_count:2,matching_files:1,mismatching_files:1,
    examples:[{file:'recent.jar',nested:true,version:'2.3',matches:true},{file:'older.jar',nested:true,version:'1.1',matches:false}]}}),
    edge('api','primary_with_aliases',{alias_summary:{...summary,primary_file:'api.jar',primary_version:'2.2'}}),
    edge('unknown-api','alias_only_unverified',{alias_summary:{...summary,primary_id:'unknown-api'}})];
  const {page}=await fixture(t,{mods:[mod({environment:'client',diagnosis:{compatible:true,dependencies:outgoing.map(e=>({mod_id:e.dependency_id,kind:'depends',
    status:'ambiguous_provider',verification_scope:'client_files',display_status:e.status}))},dependency_relations:{verification_scope:'client_files',client_inventory_complete:true,available:true,outgoing,incoming:[]}})]});
  await page.getByRole('button',{name:'查看 Example Mod 的详情',exact:true}).click();
  const dialog=page.getByRole('dialog',{name:'模组详情'});
  assert.equal(await dialog.getByRole('button',{name:'重新检查模组'}).count(),0);
  const row=dialog.getByRole('row').filter({hasText:'内嵌候选版本不一'});
  await row.getByRole('button',{name:/来源证据/}).click();
  await dialog.getByText('older.jar · 内嵌库版本：1.1（版本不符）',{exact:true}).waitFor();
  await dialog.getByText('recent.jar · 内嵌库版本：2.3（符合要求）',{exact:true}).waitFor();
  const primary=dialog.getByRole('row').filter({hasText:'主 ID 与别名'});
  await primary.getByRole('button',{name:/来源证据/}).click();
  await dialog.getByText('所查标识：api · 独立文件：api.jar · 声明版本：2.2',{exact:true}).waitFor();
  await dialog.getByText('carrier.jar · different-component · 2.1',{exact:true}).waitFor();
  await dialog.getByLabel('筛选依赖').selectOption('problems');
  await row.first().waitFor();
  await dialog.getByRole('row').filter({hasText:'仅别名证据'}).getByText(/不能据此确认所需组件/).waitFor();
  assert.equal(await primary.count(),0);
});

test('shared provider is informational; unrelated ambiguous providers remain in problem filters', async t => {
  const shared = {mod_id:'lib',status:'ambiguous_provider',display_status:'shared_provider'};
  const ambiguous = {mod_id:'other',status:'ambiguous_provider'};
  const outgoing = [shared,ambiguous].map(dep => {
    const evidence = {...(dep === shared && {target_version:'2.3',shared_provider:{provider_mod_id:'lib',file_count:3,
      nested_examples:[{file:'coroutil.jar',version:'2.1'},{file:'other-bundle.jar',version:'2.2'}]}}), source:'file', dependency_id:dep.mod_id, status:dep.display_status ?? dep.status};
    return {...evidence, source_file:'mixed.jar', target_file:dep === shared ? 'lib.jar' : null, kind:'required', evidence:[evidence]};
  });
  const files = [mod({diagnosis:{compatible:true,dependencies:[shared,{...shared,mod_id:'terraform',display_status:'bundled_provider'}]}}),
    mod({file:'mixed.jar',diagnosis:{compatible:true,dependencies:[shared,ambiguous]},
      dependency_relations:{available:true,outgoing,incoming:[]}})];
  const {page,mutations} = await fixture(t,{mods:files});
  await page.getByLabel('筛选模组').selectOption('problems');
  await page.getByTitle('mixed.jar',{exact:true}).waitFor();
  assert.equal(await page.getByTitle('example.jar',{exact:true}).count(),0);
  await page.getByRole('button',{name:'查看 Example Mod 的详情'}).click();
  const dialog = page.getByRole('dialog',{name:'模组详情'});
  const sharedRow = dialog.getByRole('row').filter({hasText:'共享库 · 版本均兼容'});
  await sharedRow.getByText('独立与内嵌来源').waitFor();
  assert.doesNotMatch(await sharedRow.innerText(),/实际版本：|未匹配|缺少依赖/);
  assert.match(await sharedRow.innerText(),/独立文件：lib.jar.*独立文件版本：2.3/);
  await sharedRow.getByRole('button',{name:/来源证据/}).click();
  await dialog.getByText('来源证据列表', {exact:false}).waitFor();
  assert.equal(await dialog.getByText('共享库 · 版本均兼容',{exact:true}).count(),2);
  await dialog.getByText('coroutil.jar · 内嵌库版本：2.1',{exact:true}).waitFor();
  await dialog.getByText('other-bundle.jar · 内嵌库版本：2.2',{exact:true}).waitFor();
  await dialog.getByText('独立文件：lib.jar · 声明版本：2.3',{exact:true}).waitFor();
  await dialog.getByLabel('筛选依赖').selectOption('problems');
  await dialog.getByRole('row').filter({hasText:'other'}).getByText('依赖来源不唯一').waitFor();
  assert.equal(await sharedRow.count(),0);
  assert.deepEqual(mutations,[]);
});

test('verified embedded sources stay visible without a standalone target; mismatching copies have source-level advisories', async t => {
  const embedded = 'embedded_providers', advisory = 'root_matches_nested_mismatch';
  const dep = (mod_id, display_status) => ({mod_id,kind:'depends',status:'ambiguous_provider',display_status});
  const resource = dep('fabric-resource-loader-v0', embedded), cloth = dep('cloth-config', advisory);
  const carrier = (file,version,matches) => ({file,version,matches,nested:true});
  const edge = (dep, file_count, matching_files, examples, target_file=null, target_version=null) => {
    const ev = {source:'file',dependency_id:dep.mod_id,status:dep.display_status,target_version,declared_sides:['both'],
      provider_summary:{owner:dep.mod_id,file_count,matching_files,mismatching_files:file_count-matching_files,examples}};
    return {...ev,source_file:'inspect.jar',target_file,kind:'required',evidence:[ev]};
  };
  const resourceEdge = edge(resource,7,7,[carrier('resource-bundle.jar','1.0',true)]);
  const clothEdge = edge(cloth,3,2,[carrier('FarmAndCharm.jar','11.1.136',true),carrier('WilderNature.jar','8.2.88',false),
    {file:'cloth.jar',version:'11.1.136',matches:true,nested:false}], 'cloth.jar','11.1.136');
  const unresolved = {source:'modrinth',dependency_id:'modrinth:other',status:'unknown',status_label:'平台待核实'};
  const mixed = {...clothEdge,dependency_id:'another-library',target_file:'another.jar',status:'mixed',status_label:'来源检查结果不同',
    evidence:[{...clothEdge.evidence[0],dependency_id:'another-library',provider_summary:{owner:'another-library',file_count:2,matching_files:1,
      mismatching_files:1,examples:[carrier('alternate-bundle.jar','9.0',false)]}},unresolved]};
  const files = [mod({diagnosis:{compatible:true,dependencies:[resource]}}),
    mod({file:'inspect.jar',name:'Inspect',diagnosis:{compatible:true,dependencies:[resource,cloth]},
      dependency_relations:{available:true,outgoing:[resourceEdge,clothEdge,mixed],incoming:[]}}),
    mod({file:'incompatible.jar',diagnosis:{compatible:false,dependencies:[resource]}})];
  const {page} = await fixture(t,{mods:files});
  await page.getByLabel('筛选模组').selectOption('problems');
  await page.getByText('内嵌副本版本提示',{exact:true}).waitFor();
  await page.getByTitle('incompatible.jar',{exact:true}).waitFor();
  assert.equal(await page.getByTitle('example.jar',{exact:true}).count(),0);
  await page.getByRole('button',{name:'查看 Inspect 的详情'}).click();
  const dialog = page.getByRole('dialog',{name:'模组详情'});
  const embeddedRow = dialog.getByRole('row').filter({hasText:'仅内嵌来源'});
  const rootRow = dialog.getByRole('row').filter({hasText:'独立与内嵌来源'});
  await embeddedRow.getByText(resource.mod_id,{exact:true}).waitFor();
  assert.doesNotMatch(await embeddedRow.innerText(),/缺少依赖|未匹配|依赖来源不唯一/);
  assert.match(await rootRow.innerText(),/独立文件：cloth.jar.*独立文件版本：11.1.136/);
  assert.doesNotMatch(await rootRow.innerText(),/实际版本|版本均兼容|依赖来源不唯一/);
  assert.equal(await dialog.getByText('WilderNature.jar',{exact:true}).count(),0);
  await embeddedRow.getByRole('button',{name:/来源证据/}).click();
  await dialog.getByText('共 7 个提供文件（符合要求：7，版本不符：0）',{exact:false}).waitFor();
  await rootRow.getByRole('button',{name:/来源证据/}).click();
  await dialog.getByText('共 3 个提供文件（符合要求：2，版本不符：1）',{exact:false}).waitFor();
  await dialog.getByText('符合要求的独立文件：cloth.jar · 声明版本：11.1.136',{exact:true}).waitFor();
  await dialog.getByText('WilderNature.jar · 内嵌库版本：8.2.88（版本不符）',{exact:true}).waitFor();
  assert.match(await dialog.innerText(),/依赖的是库，不是这些载体模组/);
  await dialog.getByLabel('筛选依赖').selectOption('problems');
  await rootRow.waitFor();
  assert.equal(await embeddedRow.count(),0);
  const mixedRow = dialog.getByRole('row').filter({hasText:'来源检查结果不同'});
  await mixedRow.getByRole('button',{name:/来源证据/}).click();
  await dialog.getByText('平台待核实',{exact:true}).waitFor();
  await dialog.getByText('alternate-bundle.jar · 内嵌库版本：9.0（版本不符）',{exact:true}).waitFor();
});

test('embedded-only disclosure filters and paginates outgoing groups, resetting for another file', async t => {
  const edge = (id, extra = {}) => ({source:'file',source_file:'example.jar',target_file:null,
    dependency_id:id,kind:'required',status:'satisfied',status_label:'正常', ...extra});
  const nested = Array.from({length:9}, (_,i) => edge(`nested_${i}`,{embedded_only:true,
    kind:i===0?'required':'optional', status:'embedded_requirement', evidence:[{source:'file',dependency_id:`nested_${i}`,status:'embedded_requirement',declared_by:['child_a','child_b']}]}));
  const outgoing = [edge('direct',{provided_in_source:true,target_file:'example.jar'}),
    edge('broken',{status:'missing'}),edge('second',{target_file:'second.jar'}), ...nested];
  const second = mod({file:'second.jar',name:'Second',dependency_relations:{available:true,outgoing:[nested[0]],incoming:[]}});
  const {page} = await fixture(t,{mods:[mod({dependency_relations:{available:true,outgoing,incoming:[
    edge('incoming',{embedded_only:true,source_file:'declaring.jar'})]}}), second]});
  await page.getByRole('button',{name:'查看 Example Mod 的详情'}).click();
  const dialog = page.getByRole('dialog',{name:'模组详情'});
  const toggle = dialog.getByRole('button',{name:/仅由内嵌组件声明/});
  const filter = dialog.getByLabel('筛选依赖');
  assert.equal(await toggle.getAttribute('aria-expanded'),'false');
  assert.match(await toggle.innerText(),/9 条/);
  await dialog.getByText('direct',{exact:true}).waitFor();
  assert.equal(await dialog.getByText('nested_0',{exact:true}).count(),0);
  assert.equal(await dialog.getByRole('button',{name:'下一页'}).count(),0);
  await filter.selectOption('required');
  assert.match(await toggle.innerText(),/1 条/);
  await toggle.press('Enter');
  const nestedRow = dialog.getByRole('row').filter({hasText:'nested_0'});
  await nestedRow.getByText('已知提供版本均符合声明',{exact:true}).waitFor();
  assert.doesNotMatch(await nestedRow.innerText(),/独立文件|未匹配|状态分歧|缺少依赖|依赖来源不唯一/);
  await nestedRow.getByRole('button',{name:/来源证据/}).click();
  await dialog.getByText('声明者：child_a、child_b',{exact:true}).waitFor();
  assert.equal(await dialog.getByText('已知提供版本均符合声明',{exact:true}).count(),2);
  await filter.selectOption('problems');
  await dialog.getByText('broken',{exact:true}).waitFor();
  assert.equal(await toggle.count(),0);
  assert.equal(await dialog.getByText('nested_0',{exact:true}).count(),0);
  await filter.selectOption('all');
  await dialog.getByRole('button',{name:'下一页'}).click();
  await dialog.getByText('nested_8',{exact:true}).waitFor();
  await toggle.click();
  await dialog.getByText('direct',{exact:true}).waitFor();
  await dialog.getByRole('button',{name:/反向关系/}).click();
  await dialog.getByText('declaring.jar',{exact:true}).waitFor();
  assert.equal(await toggle.count(),0);
  await dialog.getByRole('button',{name:/^依赖项/}).click();
  await toggle.click();
  await dialog.getByRole('button',{name:'Second',exact:true}).click();
  await dialog.getByText('当前筛选下的依赖均已折叠，可展开查看。').waitFor();
  assert.equal(await toggle.getAttribute('aria-expanded'),'false');
});
