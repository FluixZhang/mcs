// Runtime: Docker Compose in the approved test service; see PLAYWRIGHT_PATH / CHROMIUM_EXECUTABLE_PATH.
import test from 'node:test';
import assert from 'node:assert/strict';
import {createRequire} from 'node:module';
import {fileURLToPath} from 'node:url';
import {createServer} from 'vite';
import {clientBatchCases} from './client-batch-cases.mjs';
import {mockModStatus} from './status-stream.mjs';
import {statusCases} from './status-cases.mjs';
import {upgradeCases} from './upgrade-cases.mjs';

const base = '/api/instances/fixture/mods';
const mod = (overrides = {}) => ({
  file:'example.jar', name:'Example Mod', mod_id:'example', version:'1.0', authors:['Fixture Author'],
  description:'Local summary', enabled:true, size:1024, is_bridge:false, toggleable:true, deletable:true,
  platforms:[], hashes:{sha1:'abc',sha512:'def'}, environment:'both', ...overrides,
});
async function fixture(t, {mods = [mod()], state = '', tasks = {}, additionsTasks = [], batches = {}, startTasks = {}, diagnostic = null, disablePreview = null, mutationDetails = [], respond = null, clock = false} = {}) {
  const {chromium} = createRequire(import.meta.url)(process.env.PLAYWRIGHT_PATH || 'playwright');
  // Keep concurrent implementation edits from hot-reloading an in-flight browser assertion.
  const vite = await createServer({configLoader:'runner',root:fileURLToPath(new URL('../../',import.meta.url)),logLevel:'error',server:{host:'127.0.0.1',port:0,hmr:false,watch:null},cacheDir:'/tmp/mods-vite-cache'});
  await vite.listen(); t.after(() => vite.close());
  const browser = await chromium.launch({executablePath:process.env.CHROMIUM_EXECUTABLE_PATH,args:['--no-sandbox','--disable-dev-shm-usage']});
  t.after(() => browser.close());
  const page = await browser.newPage(); page.setDefaultTimeout(10000);
  const mutations = [], reads = [], errors = [], operationReads = [];
  page.on('pageerror', error => errors.push(error.message));
  const stream = await mockModStatus(page);
  if (clock) await page.clock.install();
  let inventory = mods;
  await page.route('**/api/**', async route => {
    const req = route.request(), path = new URL(req.url()).pathname;
    if (req.method() !== 'GET') {
      mutations.push({path,method:req.method(),body:req.postDataJSON(),header:req.headers()['x-mcs-request']});
      if (path.endsWith('/metadata')) {inventory=[]; stream.change('fixture','inventory','mutations'); return route.fulfill({json:{log_id:"clear-log",unified_operation_id:"clear-id"}});}
      const kind = path === base+'/sync' ? 'sync' : path === base+'/diagnostics' ? 'diagnosis' : null;
      if (kind && startTasks[kind]) {
        tasks = {...tasks, [kind]:startTasks[kind]};
        stream.change('fixture','sync');
        return route.fulfill({json:startTasks[kind]});
      }
      if (path.endsWith('/cancel')) {
        for (const [key,value] of Object.entries(tasks)) {
          if (path === base+`/operations/${value.id}/cancel`) tasks = {...tasks,[key]:{...value,cancel_requested:true}};
        }
        stream.change('fixture','sync');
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
  return {page,mutations,reads,operationReads,stream,
    setTasks:(value,notify=true) => {tasks=value; if (notify) stream.change('fixture','sync');},
    setAdditionsTasks:value => {additionsTasks=value; stream.change('fixture','tasks');}};
}

upgradeCases(fixture, mod, base);
statusCases(fixture, mod, base);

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
  await rows.filter({hasText:'example.jar'}).getByText('本地模组重复：顶层 ID example · 1/2 份启用').waitFor();
  await rows.filter({hasText:'older.jar.disabled'}).getByText('本地模组重复：文件内容相同 · 1/2 份启用').waitFor();
  const bundle=rows.filter({hasText:'bundle.jar'});
  assert.equal(await bundle.getByText(/本地模组重复/).count(),0);
  await bundle.getByRole('button',{name:'查看 Example Mod 的详情',exact:true}).click();
  const dialog=page.getByRole('dialog',{name:'模组详情'});
  await dialog.getByText('内嵌组件与别名（3 项）').click();
  await dialog.getByText('提供的别名：cloth-config2 · 声明者：cloth-config · 11.1.136').waitFor();
  await dialog.getByText('提供的别名：bundle_api').waitFor();
  assert.deepEqual(mutations,[]);
});

test('a CurseForge-only file opens its description and exact upgrade project without a Modrinth release', async t => {
  const cf = {provider:'curseforge',project_id:'1234',file_id:'25'};
  const {page,mutations} = await fixture(t,{mods:[mod(),mod({file:'expandeddelight.jar',name:'Expanded Delight',mod_id:'expandeddelight',
    platforms:[],upgrade_projects:[cf],diagnosis:{compatible:true},dependency_relations:{available:true,outgoing:[],incoming:[]}})],respond:url=>{
    if (url.pathname === base+'/expandeddelight.jar/description' && url.searchParams.get('provider') === 'curseforge') return {body:'CurseForge 项目介绍',format:'html'};
    if (url.pathname === '/api/catalog/mods/curseforge/1234') return {project_id:'1234',name:'Expanded Delight'};
    if (url.pathname === '/api/catalog/mods/curseforge/1234/versions') return {versions:[{version_id:'26',name:'Next version',game_versions:['1.21.1'],loaders:['fabric']}],pagination:{offset:0,limit:16,returned:1,total:1,has_more:false}};
  }});
  const row=page.getByRole('row').filter({hasText:'expandeddelight.jar'});
  await row.getByRole('cell',{name:'未在 modrinth 找到模组信息。',exact:true}).waitFor();
  await row.getByRole('button',{name:'查看 Expanded Delight 的详情'}).click();
  const details=page.getByRole('dialog',{name:'模组详情',exact:true});
  await details.getByRole('button',{name:'模组详细介绍'}).click();
  const description=page.getByRole('dialog',{name:'模组详细介绍',exact:true});
  await description.getByText('CurseForge 项目介绍',{exact:true}).waitFor();
  await description.getByRole('button',{name:'返回模组信息'}).click();
  await details.getByRole('button',{name:'版本升级',exact:true}).click();
  const versions=page.getByRole('dialog',{name:'版本升级',exact:true});
  await versions.getByText('Next version',{exact:true}).waitFor();
  assert.deepEqual(mutations,[]);
  const posted=page.waitForRequest(r=>r.url().endsWith('/mods/upgrades') && r.method()==='POST');
  await versions.getByRole('button',{name:'使用此版本升级'}).click();
  assert.deepEqual((await posted).postDataJSON(),{file:'expandeddelight.jar',sha512:'def',provider:'cf',project_id:'1234',version_id:'26'});
});

test('a catalog-only CurseForge project opens directly, but upgrading still requires manual binding', async t => {
  const projectPath='/api/catalog/mods/curseforge/1234';
  const {page,mutations,reads} = await fixture(t,{mods:[mod({catalog_projects:[{provider:'curseforge',project_id:'1234'}]})],respond:url=>{
    if (url.pathname === projectPath) return {project_id:'1234',name:'Catalog title',description:'Catalog project description',description_format:'html'};
    if (url.pathname === projectPath+'/versions') return {versions:[{version_id:'26',name:'Next version',game_versions:['1.21.1'],loaders:['fabric']}],pagination:{offset:0,limit:16,returned:1,total:1,has_more:false}};
  }});
  await page.getByRole('button',{name:'查看 Example Mod 的详情'}).click();
  await page.getByRole('button',{name:'模组详细介绍'}).click();
  const catalog=page.getByRole('dialog').filter({has:page.getByText('Catalog project description',{exact:true})});
  await catalog.getByRole('button',{name:'返回模组信息'}).click();
  await page.getByRole('button',{name:'版本升级',exact:true}).click();
  await page.getByRole('button',{name:'使用此版本升级'}).click();
  const confirm=page.getByRole('dialog',{name:'确认对应项目'});
  await confirm.getByText('CurseForge · 1234',{exact:true}).waitFor();
  assert.ok(!reads.includes('/api/catalog/mods/search'));
  assert.deepEqual(mutations,[]);
  const posted=page.waitForRequest(r=>r.url().endsWith('/mods/upgrades') && r.method()==='POST');
  await confirm.getByRole('button',{name:'确认并升级'}).click();
  assert.deepEqual((await posted).postDataJSON(),{file:'example.jar',sha512:'def',provider:'cf',project_id:'1234',version_id:'26',manual_project:true});
});

test('an unlinked file can browse a CurseForge description without associating a project', async t => {
  const target={project_id:'1234',name:'Expanded Delight',categories:[],authors:[],description:'社区模组介绍',description_format:'html'};
  const pagination={offset:0,limit:16,returned:1,total:1,has_more:false};
  const {page,mutations} = await fixture(t,{mods:[mod(),mod({file:'expandeddelight.jar',name:'Expanded Delight',mod_id:'expandeddelight'})],respond:url=>{
    if (!url.pathname.startsWith('/api/catalog/mods/')) return;
    if (url.pathname.endsWith('/capabilities')) return {available:true,supported_fields:[],group_fields:[],category_modes:[],loaders:[],limits:{limit:16}};
    if (url.pathname.endsWith('/filters')) return {dictionary_errors:[],loaders:[],game_versions:[]};
    if (url.pathname.endsWith('/search')) return {hits:url.searchParams.get('q') === 'Expanded Delight' && url.searchParams.get('provider') === 'curseforge' ? [target] : [],pagination};
    if (url.pathname === '/api/catalog/mods/curseforge/1234') return target;
  }});
  await page.getByRole('button',{name:'查看 Expanded Delight 的详情'}).click();
  await page.getByRole('button',{name:'模组详细介绍'}).click();
  await page.getByRole('button',{name:'查看详情',exact:true}).click();
  await page.getByText('社区模组介绍',{exact:true}).waitFor();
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
  for (const name of ['添加模组','更新模组信息','模组信息分析','清除缓存']) {
    const button=page.getByRole('button',{name,exact:true});
    assert.ok(await button.isVisible());
    assert.equal(await button.locator('svg').count(),1);
    assert.ok(await button.evaluate(e => e.classList.contains('ui-btn')));
  }
  assert.equal(await maintenanceButton(page,'sync').evaluate(e => e.nextElementSibling?.textContent.trim()),'模组信息分析');
  assert.equal(await page.getByRole('button',{name:'清除缓存',exact:true}).locator('.lucide-broom').count(),1);
  assert.match(await page.getByRole('button',{name:'清除缓存',exact:true}).getAttribute('title'),/不删除模组文件/);
  await page.getByRole('button',{name:'更新模组信息',exact:true}).click();
  await page.waitForFunction(() => !document.querySelector('header button:disabled'));
  await page.getByRole('button',{name:'模组信息分析',exact:true}).click();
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
    unknown:['平台依赖信息不完整，无法排除其他模组依赖此文件'],
  }}));
  await page.getByRole('button',{name:'删除 Example Mod',exact:true}).click();
  const dialog=page.getByRole('dialog',{name:'删除模组与反向依赖影响',exact:true});
  await dialog.getByText('sleeping.jar.disabled',{exact:true}).waitFor();
  await dialog.getByText('平台依赖信息不完整，无法排除其他模组依赖此文件',{exact:true}).waitFor();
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
  assert.equal(await page.getByRole('dialog').count(),0,'clearing and refreshing does not open a result or log dialog');
  assert.deepEqual(mutations.map(({path,method,header})=>({path,method,header})),[{path:base+'/metadata',method:'DELETE',header:'1'}]);
});

test('clear cache keeps a failed confirmation visible and allows retry', async t => {
  const {page} = await fixture(t);
  await page.route('**/mods/metadata', route => route.fulfill({status:409,json:{message:'清理失败：文件状态已变化'}}),{times:1});
  await page.getByRole('button',{name:'清除缓存',exact:true}).click();
  const dialog=page.getByRole('dialog',{name:'清除识别缓存'});
  const confirm=dialog.getByRole('button',{name:'确认清理'});
  await confirm.click();
  await dialog.getByRole('alert').filter({hasText:'清理失败：文件状态已变化'}).waitFor();
  await confirm.click();
  await page.getByText('暂无模组文件',{exact:true}).waitFor();
  assert.equal(await page.getByRole('dialog').count(),0);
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
const maintenanceButton = (page,kind) => page.locator('section > header').getByRole('button',{name:kind === 'sync' ? /^更新模组信息/ : /^模组信息分析/});
const monitor = page => page.getByRole('dialog');

async function assertCleanHome(page) {
  assert.equal(await page.getByRole('dialog').count(),0,'no monitor is opened automatically');
  assert.equal(await page.locator('.mc-operation-log:visible').count(),0,'no visible operation log on the homepage');
  assert.equal(await page.getByRole('button',{name:/近期记录|收起日志/}).count(),0,'no local history or inline-log controls');
  assert.equal(await page.getByRole('button',{name:/更新模组信息 · 已完成|模组信息分析 · 已完成/}).count(),0,'no routine task cards on the mod homepage');
}
async function minimize(page) {
  await monitor(page).getByRole('button',{name:/^最小化/}).first().click();
  await monitor(page).waitFor({state:'detached'});
  await assertCleanHome(page);
}

// These are UI/API-contract tests: every endpoint is intercepted, no real instance is contacted.
test('routine task history has no homepage cards, inline logs, or automatic monitor', async t => {
  const {page,mutations,reads} = await fixture(t,{
    tasks:{sync:task(),diagnosis:task({id:'diagnosis',kind:'diagnose',status:'failed',error:'Historical check failure'})},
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
    const running=task({id:`live-${kind}`,log_id:`${kind}-log`,kind:kind === 'sync' ? 'sync' : 'diagnose',status:'running',phase:kind === 'sync' ? 'hashing' : 'diagnosing',completed:1});
    const {page,mutations,reads} = await fixture(t,{tasks:{[kind]:running}});
    await page.waitForFunction(() => [...document.querySelectorAll('button')].find(e => e.textContent.trim() === '停用')?.disabled);
    await assertCleanHome(page);
    await maintenanceButton(page,kind).click();
    await monitor(page).getByText('Fixture operation log',{exact:false}).waitFor();
    assert.ok(await page.getByRole('dialog',{name:kind === 'sync' ? '更新模组信息日志' : '模组信息分析日志',exact:true}).isVisible());
    assert.ok(reads.includes(`/api/instances/fixture/mod-scans/${kind}-log/log`));
    assert.match(await monitor(page).innerText(),kind === 'sync' ? /核对文件/ : /正在分析模组信息/);
    assert.equal(await monitor(page).getByRole('button',{name:/^关闭/}).count(),0);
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
    const running=task({id:`new-${kind}`,log_id:`new-${kind}-log`,kind:kind === 'sync' ? 'sync' : 'diagnose',status:'running',phase:kind === 'sync' ? 'hashing' : 'diagnosing',completed:1});
    const {page,mutations,setTasks} = await fixture(t,{startTasks:{[kind]:running}});
    await maintenanceButton(page,kind).dblclick();
    await monitor(page).getByText('Fixture operation log',{exact:false}).waitFor();
    await minimize(page);
    await maintenanceButton(page,kind).click();
    await monitor(page).getByText('Fixture operation log',{exact:false}).waitFor();
    setTasks({[kind]:task({...running,status:'succeeded',phase:'finished',completed:3})});
    await monitor(page).getByText(/已完成/).first().waitFor();
    assert.match(await monitor(page).innerText(),kind === 'sync' ? /更新模组信息 · 已完成/ : /模组信息分析 · 已完成/,'completion identifies the operation and its result in user-readable language');
    assert.ok(await monitor(page).getByText('Fixture operation log',{exact:false}).isVisible(),'log remains readable after completion');
    assert.deepEqual(mutations.map(({path,method,header}) => ({path,method,header})),[
      {path:base+(kind === 'sync' ? '/sync' : '/diagnostics'),method:'POST',header:'1'},
    ]);
    assert.equal(await monitor(page).getByRole('button',{name:/^关闭/}).count(),0);
    await page.keyboard.press('Escape');
    await monitor(page).waitFor({state:'detached'});
    await assertCleanHome(page);
    await page.getByRole('button',{name:'查看模组操作日志',exact:true}).click();
    await monitor(page).getByText(/已完成/).first().waitFor();
    assert.equal(mutations.length,1,'restoring the finished log does not submit another operation');
  });
}

test('analysis cancellation uses the maintenance endpoint for the backend diagnose task kind', async t => {
  const {page,mutations} = await fixture(t,{tasks:{diagnosis:task({id:'analysis',kind:'diagnose',status:'running',phase:'diagnosing'})}});
  await maintenanceButton(page,'diagnosis').click();
  await monitor(page).getByRole('button',{name:'取消',exact:true}).click();
  await monitor(page).getByText('模组信息分析 · 正在取消',{exact:true}).waitFor();
  assert.deepEqual(mutations.map(({path,method}) => ({path,method})),[{path:base+'/operations/analysis/cancel',method:'POST'}]);
});

test('queued diagnosis restores monitoring during prerequisite sync, then follows analysis progress without another POST', async t => {
  const sync=task({id:'prerequisite',log_id:'prerequisite',status:'running',phase:'syncing',completed:1});
  const diagnosis=task({id:'dependent',log_id:'dependent-log',kind:'diagnose',status:'queued',phase:'waiting_sync',depends_on:'prerequisite',completed:0});
  const {page,mutations,reads,setTasks}=await fixture(t,{tasks:{sync,diagnosis}});
  await maintenanceButton(page,'diagnosis').click();
  await monitor(page).getByText('Fixture log path: /api/instances/fixture/mod-scans/prerequisite/log',{exact:false}).waitFor();
  await monitor(page).getByText(/等待更新模组信息/).first().waitFor();
  assert.ok(reads.includes('/api/instances/fixture/mod-scans/prerequisite/log'),'waiting analysis exposes the prerequisite operation log');
  setTasks({sync:task({...sync,status:'succeeded',phase:'finished'}),diagnosis:task({...diagnosis,status:'running',phase:'diagnosing'})});
  await monitor(page).getByText(/正在分析模组信息/).first().waitFor();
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

clientBatchCases(fixture, mod, base);

test('continuing a dependency batch opens its existing selection, and minimize preserves the same workflow without a new batch', async t => {
  const batch={phase:'selection_ready',instance_id:'fixture',created_at_ms:Date.now(),current_task_id:null,cancel_requested:false,
    selection_complete:true,selection_token:'fixture-selection',
    items:[{item_id:'root',identity:{provider:'modrinth',project_id:'fixture-project',version_id:'fixture-version'},project_id:'fixture-project',declared_version_id:'fixture-version',name:'Fixture batch root',role:'root',selected:true,user_selected:true,locked:true,locked_by:[],metadata_state:'resolved',installed_state:'not_matched',satisfied_by:null,needs_acquisition:true,file_id:null}],
    files:[],environment_checks:[],issues:[],progress:{completed:1,total:1,current_file:null},
    capabilities:{can_select:true,can_acquire:true,can_retry:false,can_upload:false,can_sync_modrinth:false,can_commit:false,can_cancel:true},
    plan:null,execution_task_id:null,changed_files:[],refresh_error:null};
  const {page,mutations,reads,stream}=await fixture(t,{additionsTasks:[task({id:'selection-task',kind:'community_batch',phase:'selection_ready',batch_id:'existing-batch'})],batches:{'existing-batch':batch}});
  await page.locator('section > header').getByRole('button',{name:/^添加模组/}).click();
  await monitor(page).getByRole('button',{name:'选择前置模组',exact:true}).click();
  const selection=page.getByRole('dialog',{name:'选择前置模组',exact:true});
  await selection.getByText('Fixture batch root',{exact:true}).waitFor();
  assert.ok(reads.includes(base+'/additions/batches/existing-batch'));
  await selection.getByRole('button',{name:/^最小化/}).first().click();
  await selection.waitFor({state:'detached'});
  await assertCleanHome(page);
  await page.waitForLoadState('networkidle');
  const batchPath=base+'/additions/batches/existing-batch';
  const initialReads=reads.filter(path=>path===batchPath).length;
  batch.revision=2; batch.items[0].name='Remote batch rename';
  const changed=page.waitForResponse(r=>new URL(r.url()).pathname === batchPath);
  stream.change('fixture','batch');
  await changed;
  await page.locator('section > header').getByRole('button',{name:/^添加模组/}).click();
  await selection.getByText('Remote batch rename',{exact:true}).waitFor();
  assert.equal(reads.filter(path=>path===batchPath).length,initialReads+1,'parent and minimized dialog must not both fetch the same batch');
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
    assert.equal(await dialog.getByRole('button',{name:/^关闭/}).count(),0);
    if (attempt === 0) await page.keyboard.press('Escape');
    else await dialog.getByRole('button',{name:'最小化模组写操作详情与日志',exact:true}).click();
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

test('status stream: a remote file mutation binds the row and the same detail dialog follows completion', async t => {
  const details=[];
  const {page,mutations,stream}=await fixture(t,{mutationDetails:details});
  await page.waitForLoadState('networkidle');
  const detail=mutationDetail('mod_disable',{binding:'event-file'});
  details.push(detail);
  stream.change('fixture','mutations');
  await page.locator('tbody tr').getByRole('button',{name:/^停用模组 · /}).click();
  const dialog=publicMutationDialog(page);
  await dialog.getByText(/Fixture operation log/).waitFor();
  assert.ok(await page.getByRole('button',{name:'添加模组',exact:true}).isDisabled());
  Object.assign(detail.operation,{status:'finished',phase:'finished',result:{code:'success',payload:{},issues:[],item_results:[]}});
  stream.change('fixture','mutations','inventory');
  await dialog.getByTestId('operation-result-section').waitFor();
  assert.equal(await dialog.getByRole('button',{name:/^关闭/}).count(),0);
  await dialog.getByRole('button',{name:'最小化模组写操作详情与日志',exact:true}).click();
  await page.waitForFunction(()=>[...document.querySelectorAll('button')].find(el=>el.textContent.trim() === '停用')?.disabled === false);
  await page.getByRole('button',{name:'查看模组写操作结果',exact:true}).click();
  await dialog.getByTestId('operation-result-section').waitFor();
  assert.deepEqual(mutations,[]);
});

test('public mutation mod_metadata_clear: refresh restores the cache button and minimizes/reopens without clearing again', async t => {
  await restorePublicMutation(t,{detail:mutationDetail('mod_metadata_clear',{status:'running'}),
    entry:page => page.locator('section > header').getByRole('button',{name:/^清除缓存 · /})});
});

test('inventory actions stay on one line inside their cell, including an active mutation', async t => {
  const second = mod({file:'other.jar',name:'Other Mod',mod_id:'other'});
  const {page} = await fixture(t,{mods:[mod(),second],mutationDetails:[mutationDetail('mod_disable_clients',{binding:'event-file'})]});
  for (const width of [390,1440]) {
    await page.setViewportSize({width,height:800});
    for (const [name,toggle] of [['Example Mod','停用客户端模组 · 进行中'],['Other Mod','停用']]) {
      const cell = page.getByRole('cell').filter({has:page.getByRole('button',{name:`删除 ${name}`,exact:true})});
      for (const label of [`查看 ${name} 的详情`,toggle,`删除 ${name}`]) {
        await cell.getByRole('button',{name:label,exact:true}).waitFor();
      }
      const {bounds,buttons} = await cell.evaluate(td => ({
        bounds:td.getBoundingClientRect().toJSON(),
        buttons:[...td.querySelectorAll('button')].map(button => button.getBoundingClientRect().toJSON()),
      }));
      const context = `${name} at ${width}px`;
      assert.equal(buttons.length,3,context);
      for (const [i,rect] of buttons.entries()) {
        assert.ok(rect.width > 0 && rect.height > 0,`visible: ${context}`);
        assert.ok(rect.left >= bounds.left - 1 && rect.right <= bounds.right + 1 &&
          rect.top >= bounds.top - 1 && rect.bottom <= bounds.bottom + 1,`inside action cell: ${context}`);
        assert.ok(Math.abs(rect.top - buttons[0].top) <= 1,`same row: ${context}`);
        if (i) assert.ok(rect.left >= buttons[i-1].right,`no overlap: ${context}`);
      }
    }
  }
});

test('disabled inventory rows have a distinct background and retain their status text', async t => {
  const {page} = await fixture(t,{mods:[mod(),mod({file:'off.jar.disabled',name:'Off Mod',mod_id:'off',enabled:false})]});
  const backgrounds = [];
  for (const [name,status] of [['Example Mod','已启用'],['Off Mod','已停用']]) {
    const row = page.getByRole('row').filter({has:page.getByRole('button',{name:`查看 ${name} 的详情`,exact:true})});
    await row.getByRole('cell',{name:status,exact:true}).waitFor();
    backgrounds.push(await row.evaluate(tr => getComputedStyle(tr).backgroundColor));
  }
  assert.notEqual(backgrounds[1],backgrounds[0],'the whole row, not just its status text, distinguishes disabled mods');
});

test('environment cells keep client and server guidance on distinct unwrapped lines', async t => {
  const cases = [
    ['client_only', {}, '仅客户端模组'],
    ['server', {}, '仅服务端模组'],
    ['both', {}, '客户端和服务端均可用'],
    ['client', {enabled:false}, '仅客户端模组', '仅客户端模组已停用'],
    ['client', {diagnosis:{metadata_assessment:{required_by:[{file:'server.jar'}]}}}, '仅客户端模组', '服务端依赖，建议保留'],
    ['client', {diagnosis:{metadata_assessment:{filter_deferred:true}}}, '仅客户端模组'],
    ['server_only_client_optional', {}, '服务端为主'],
  ];
  const {page} = await fixture(t,{mods:cases.map(([environment, overrides], i) =>
    mod({file:`side-${i}.jar`,name:i ? `Side ${i}` : 'Example Mod',environment,...overrides}))});
  for (const width of [1280,390]) {
    await page.setViewportSize({width,height:800});
    for (const [i, [,,...labels]] of cases.entries()) {
      const cell = page.getByRole('row').filter({has:page.getByRole('button',{name:`查看 ${i ? `Side ${i}` : 'Example Mod'} 的详情`,exact:true})}).getByRole('cell').nth(2);
      await cell.waitFor();
      assert.deepEqual((await cell.innerText()).trim().split(/\n+/),labels);
      assert.ok(await cell.evaluate(td => {
        const bounds = td.getBoundingClientRect();
        return [...td.querySelectorAll('span > span')].every(span => {
          const range = document.createRange(); range.selectNodeContents(span);
          const rects = range.getClientRects();
          return rects.length === 1 && rects[0].left >= bounds.left && rects[0].right <= bounds.right;
        });
      }),`unwrapped inside environment column at ${width}px: ${labels}`);
    }
  }
});

test('client mods show platform dependency issues without descriptor or client verification warnings', async t => {
  const local = {source:'file',dependency_id:'descriptor_only',kind:'required',status:'client_unverified',status_label:'客户端文件未核验'};
  const platform = {source:'modrinth',dependency_id:'modrinth:P7dR8mSH@XheZ9iGK',kind:'required',status:'release_id_mismatch',status_label:'本地版本与指定版本的发布 ID 不同',target_release_id:'rvI2dfzR',requested_version:'0.86.1+1.20.1',local_release_version:'0.92.12+1.20.1'};
  const project = {source:'curseforge',dependency_id:'curseforge:123',status:'project_match',status_label:'已安装；未指定版本'};
  const report = rows => ({available:true,verification_scope:'client_files',client_inventory_complete:false,incoming:[],outgoing:rows});
  const mods = [mod({version:'2.4',verified_modrinth_release:{version_number:'1.20.1-fabric-2.4'},environment:'client_only',diagnosis:{compatible:false,incompatible_reason:'仅客户端模组',metadata_assessment:{auto_disable:true}},
    dependency_relations:report([...Array.from({length:19},(_,i)=>({...platform,kind:'incompatible',status:'unknown',dependency_id:`modrinth:b${i}`,dependency_name:`Borderless ${i}`})),{...platform,kind:'incompatible',target_file:'conflict.jar',status:'conflict'},local,{...local,status:'mixed',source_file:'example.jar',target_file:'installed.jar',evidence:[local,project,platform]}])}),
    mod({file:'second.jar',name:'Other',environment:'client_only',mod_id:'other',verified_modrinth_release:{version_number:'1.0'},diagnosis:{compatible:true},dependency_relations:report([])})];
  const {page,mutations,reads}=await fixture(t,{mods});
  const table=page.locator('table').first();
  await table.getByRole('row').filter({has:page.getByRole('button',{name:'查看 Other 的详情'})}).getByRole('cell').nth(3).getByText('考虑禁用客户端模组',{exact:true}).waitFor();
  assert.doesNotMatch(await table.innerText(),/客户端文件未核验|已核对客户端文件/);
  await page.getByLabel('筛选模组').selectOption('problems');
  assert.equal(await table.getByRole('button',{name:'查看 Other 的详情'}).count(),1);
  assert.match(await table.innerText(),/本地依赖与 Modrinth 声明的发布版本不一致：installed\.jar（要求 0\.86\.1\+1\.20\.1，本地 0\.92\.12\+1\.20\.1）/);
  await table.getByRole('button',{name:'查看 Example Mod 的详情',exact:true}).click();
  const dialog=page.getByRole('dialog',{name:'模组详情'});
  await dialog.getByLabel('筛选依赖').selectOption('problems');
  assert.ok(!reads.includes('/api/mods/modrinth/versions'));
  const requests = [];
  page.on('request', req => requests.push(req.url()));
  await dialog.getByText('版本 1.20.1-fabric-2.4',{exact:true}).waitFor();
  assert.match(await table.innerText(), /1.20.1-fabric-2.4/);
  assert.equal(await dialog.getByRole('list',{name:'分析问题'}).getByRole('listitem').count(),2);
  await dialog.getByRole('button',{name:'冲突项检测 (1 项冲突 / 20 条声明)'}).click();
  await dialog.getByText('Borderless 0',{exact:true}).waitFor();
  await dialog.getByLabel('筛选依赖').selectOption('problems');
  await dialog.getByText('已启用声明中列出的冲突模组',{exact:true}).waitFor();
  assert.doesNotMatch(await dialog.innerText(), /Borderless 0/);
  await dialog.getByRole('button',{name:'依赖项 (1 条关系)'}).click();
  const evidence=dialog.getByRole('table');
  for (const text of ['Modrinth','Modrinth 指定版本：0.86.1+1.20.1','本地版本：0.92.12+1.20.1','本地文件对应的是另一个发布版本']) await evidence.getByText(text,{exact:true}).waitFor();
  assert.deepEqual(requests,[], 'switching relation views only reads report fields');
  for (const contents of [await dialog.innerText(), ...(await dialog.locator('[title]').evaluateAll(nodes=>nodes.map(n=>n.title)))])
    assert.doesNotMatch(contents,/modrinth:|curseforge:|XheZ9iGK|rvI2dfzR|P7dR8mSH|发布 ID/);
  assert.doesNotMatch(await dialog.innerText(),/descriptor_only|客户端文件未核验|客户端文件检查|重新检查模组|状态分歧|本地声明/);
  await dialog.getByRole('button',{name:/反向关系/}).click();
  await dialog.getByText('无符合当前筛选条件的反向关系。').waitFor();
  assert.deepEqual(mutations,[]);
});

test('an unmatched mod shows one short message in its list row and detail view', async t => {
  const {page} = await fixture(t, {mods:[mod({diagnosis:{compatible:true},dependency_relations:{available:true,outgoing:[],incoming:[]}})]});
  const label = '未在 modrinth 找到模组信息。';
  await page.getByRole('cell',{name:label,exact:true}).waitFor();
  await page.getByRole('button',{name:'查看 Example Mod 的详情',exact:true}).click();
  await page.getByRole('dialog',{name:'模组详情'}).getByText(label,{exact:true}).waitFor();
});

test('single pinned declarations show requested and local versions from the report without requests', async t => {
  const pin = {source:'modrinth',kind:'required',status:'release_id_mismatch',status_label:'旧标签',source_file:'example.jar',dependency_id:'modrinth:P7dR8mSH@XheZ9iGK',target_file:'api.jar',target_release_id:'rvI2dfzR',target_version:'older-fallback',requested_version:'0.86.1+1.20.1',local_release_version:'0.92.12+1.20.1'};
  const missing = {...pin,dependency_id:'modrinth:WrongParent@XheZ9iGK',target_file:null,requested_version:null,local_release_version:null,target_version:null,target_release_id:null};
  const {page,reads}=await fixture(t,{mods:[mod({dependency_relations:{available:true,incoming:[],outgoing:[{...pin,evidence:[pin]},missing]}})]});
  await page.getByRole('button',{name:'查看 Example Mod 的详情',exact:true}).click();
  const dialog=page.getByRole('dialog',{name:'模组详情'});
  for (const label of ['Modrinth 指定版本：0.86.1+1.20.1','Modrinth 指定版本：未获取版本号，请同步模组信息','本地版本：0.92.12+1.20.1'])
    await dialog.getByText(label,{exact:true}).waitFor();
  assert.ok(!reads.includes('/api/mods/modrinth/versions'));
  assert.doesNotMatch(await dialog.innerText(),/XheZ9iGK|rvI2dfzR|P7dR8mSH|WrongParent|older-fallback|modrinth:|发布 ID/);
});

test('reverse relation keeps the target version unknown without cached labels', async t => {
  const rel={source:'modrinth',source_file:'upstream.jar',target_file:'example.jar',kind:'required',dependency_id:'modrinth:P7dR8mSH@XheZ9iGK',target_release_id:'rvI2dfzR',status:'release_id_mismatch',status_label:'旧标签'};
  const {page,reads}=await fixture(t,{mods:[mod({dependency_relations:{available:true,incoming:[rel],outgoing:[]}}),mod({file:'upstream.jar',name:'Upstream',version:'wrong-source-version'})]});
  const path='/api/mods/modrinth/versions';
  await page.getByRole('button',{name:'查看 Example Mod 的详情',exact:true}).click();
  const dialog=page.getByRole('dialog',{name:'模组详情'});
  assert.ok(!reads.includes(path));
  await dialog.getByRole('button',{name:/反向关系/}).click();
  await dialog.getByText('Modrinth 指定版本：未获取版本号，请同步模组信息',{exact:true}).waitFor();
  await dialog.getByText('本地版本：未获取版本号，请同步模组信息',{exact:true}).waitFor();
  assert.ok(!reads.includes(path));
  assert.doesNotMatch(await dialog.innerText(),/wrong-source-version|XheZ9iGK|rvI2dfzR|P7dR8mSH/);
});
