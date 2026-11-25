// Run only through Docker Compose in the approved test service directory.
import test from 'node:test';
import assert from 'node:assert/strict';
import {createRequire} from 'node:module';
import {fileURLToPath} from 'node:url';
import {createServer} from 'vite';

async function fixture(t) {
  const {chromium} = createRequire(import.meta.url)(process.env.PLAYWRIGHT_PATH || 'playwright');
  const vite = await createServer({configLoader:'runner',root:fileURLToPath(new URL('../../',import.meta.url)),logLevel:'error',server:{host:'127.0.0.1',port:0},cacheDir:'/tmp/additions-minimize-vite-cache'});
  await vite.listen();
  t.after(() => vite.close());
  const browser = await chromium.launch({executablePath:process.env.CHROMIUM_EXECUTABLE_PATH,args:['--no-sandbox','--disable-dev-shm-usage']});
  t.after(() => browser.close());
  const page = await browser.newPage({viewport:{width:1000,height:800}});
  page.setDefaultTimeout(8000);
  const errors = [];
  page.on('pageerror', error => errors.push(error.message));
  t.after(() => assert.deepEqual(errors, []));
  await page.goto(`http://127.0.0.1:${vite.httpServer.address().port}/test/mod-additions-minimize-browser/fixture.html`);
  await page.waitForFunction(() => typeof window.openFixture === 'function');
  return page;
}

async function minimize(page, draft = false) {
  const dialog = page.getByRole('dialog');
  const button = dialog.locator('header').getByRole('button', {name:/^最小化/});
  assert.equal((await button.innerText()).trim(),'最小化');
  assert.equal(await dialog.getByRole('button',{name:/稍后继续|最小化/}).count(),1);
  if (!draft) assert.equal(await dialog.getByRole('button',{name:/^关闭/}).count(),0);
  await button.click();
  await page.waitForFunction(() => document.querySelector('[data-testid=visibility]').textContent === 'minimized');
  assert.equal(await page.locator('dialog[open]').count(), 0, 'minimized dialog must leave the native modal top layer');
  assert.equal(await page.evaluate(() => window.fixtureEvents.closed), 0, 'minimize is not close');
}

function batch(phase = 'awaiting_files') {
  return {batch_id:'batch',instance_id:'fixture',revision:1,phase,created_at_ms:Date.now(),expires_at_ms:Date.now()+60000,current_task_id:null,cancel_requested:false,selection_complete:true,selection_token:'fixture-selection',items:[],files:[],environment_checks:[],issues:[],progress:{completed:0,total:0,current_file:null},capabilities:{can_select:true,can_acquire:false,can_retry:false,can_upload:true,can_sync_modrinth:false,can_commit:false,can_cancel:true},plan:null,execution_task_id:null,changed_files:[],refresh_error:null};
}

const jar = name => ({name,mimeType:'application/java-archive',buffer:Buffer.from(`fixture ${name}`)});

for (const managed of [false,true]) test(`local upload selection and in-flight XHR survive minimize; ${managed ? 'status push updates' : 'standalone polling continues'} hidden`, {timeout:25000}, async t => {
  const page = await fixture(t);
  let finishUpload;
  const uploadSeen = new Promise(resolve => { finishUpload = resolve; });
  let posts = 0, polls = 0;
  const task = {id:'inspect-fixture',kind:'upload_inspect',status:'running',phase:'inspecting'};
  await page.route('**/api/**', async route => {
    const request = route.request();
    if (request.method() === 'POST' && request.url().endsWith('/upload')) {
      posts++;
      finishUpload(route);
      return;
    }
    assert.equal(request.method(), 'GET', 'minimize must not send a mutation');
    assert.ok(request.url().endsWith('/tasks/inspect-fixture'));
    polls++;
    await route.fulfill({json:task});
  });
  const seed = {initialMode:'upload', ...(managed ? {taskChangeKey:0,batchChangeKey:0} : {})};
  if (managed) await page.clock.install();
  await page.evaluate(seed => window.openFixture(seed),seed);
  await page.locator('input[type=file]').setInputFiles(jar('local.jar'));
  await page.evaluate(() => { window.originalFileInput = document.querySelector('input[type=file]'); });
  await minimize(page, true); // draft can also be discarded
  assert.ok(await page.evaluate(() => window.originalFileInput.isConnected));
  await page.getByRole('button',{name:'恢复添加模组',exact:true}).click();
  assert.ok(await page.evaluate(() => window.originalFileInput === document.querySelector('input[type=file]')));
  assert.equal(await page.locator('input[type=file]').evaluate(node => node.files[0].name), 'local.jar');
  await page.getByRole('button',{name:'上传并检查',exact:true}).click();
  const uploadRoute = await uploadSeen;
  await minimize(page);
  await uploadRoute.fulfill({json:task});
  // Wait for two real GETs, rather than claiming an unexecuted timer proves continued polling.
  await page.waitForFunction(() => window.fixtureEvents.tasks.includes('inspect-fixture'));
  if (managed) {
    await page.waitForLoadState('networkidle');
    assert.equal(polls,1,'initial task detail GET');
    await page.clock.fastForward(30_000);
    await page.waitForLoadState('networkidle');
    assert.equal(polls,1,'healthy subscription suppresses detail timers while minimized');
    Object.assign(task,{status:'failed',error:'Remote inspection failed'});
    await Promise.all([
      page.waitForResponse(r => r.url().endsWith('/tasks/inspect-fixture')),
      page.evaluate(seed => window.openFixture({...seed,taskChangeKey:1}),seed),
    ]);
  }
  const deadline = Date.now() + 7000;
  while (polls < 2 && Date.now() < deadline) await new Promise(resolve => setTimeout(resolve, 50));
  assert.ok(polls >= 2, 'hidden task receives a second authoritative detail read');
  assert.equal(posts, 1, 'restoring must not replay upload');
  assert.equal(await page.locator('dialog[open]').count(), 0, 'hidden upload-to-task transition must not reopen the dialog');
  await page.getByRole('button',{name:'恢复添加模组',exact:true}).click();
  await page.getByRole('heading',{name:'检查模组',exact:true}).waitFor();
  if (managed) {
    await page.getByText('Remote inspection failed',{exact:true}).waitFor();
    await page.getByRole('dialog').locator('header').getByRole('button',{name:/^关闭/}).click();
    assert.equal(await page.evaluate(() => window.fixtureEvents.closed), 1);
  } else {
    await page.keyboard.press('Escape');
    await page.waitForFunction(() => !document.querySelector('dialog[open]'));
    assert.equal(await page.evaluate(() => window.fixtureEvents.closed), 0);
  }
});

test('batch sequential upload queue continues hidden and restores results without replay or cancellation', {timeout:25000}, async t => {
  const page = await fixture(t), snapshot = batch(), uploads = [];
  let firstSeen, secondSeen;
  const first = new Promise(resolve => { firstSeen = resolve; });
  const second = new Promise(resolve => { secondSeen = resolve; });
  await page.route('**/api/**', async route => {
    const request = route.request();
    if (request.method() === 'GET') return route.fulfill({json:snapshot});
    assert.ok(request.url().endsWith('/batches/batch/files'), 'no cancellation or unrelated mutation');
    const body = request.postData();
    uploads.push(body);
    assert.equal(request.headers()['x-mcs-request'], '1');
    if (uploads.length === 1) firstSeen(route);
    else if (uploads.length === 2) secondSeen(route);
    else assert.fail('upload replayed');
  });
  await page.evaluate(() => window.openFixture({initialBatchId:'batch'}));
  await page.getByRole('heading',{name:'补齐模组文件',exact:true}).waitFor();
  await page.locator('input[type=file][multiple]').setInputFiles([jar('one.jar'),jar('two.jar')]);
  const firstRoute = await first;
  await minimize(page);
  const complete = async route => {
    snapshot.revision++;
    const nonce = /name="client_request_id"\r\n\r\n([^\r]+)/.exec(route.request().postData())?.[1];
    assert.ok(nonce);
    await route.fulfill({json:{request:{client_request_id:nonce,batch_id:'batch',status:'succeeded',message:'Fixture verified'},batch:snapshot}});
  };
  await complete(firstRoute);
  const secondRoute = await second;
  assert.equal(await page.locator('dialog[open]').count(), 0);
  assert.match(uploads[0], /one\.jar/);
  assert.match(uploads[1], /two\.jar/);
  await complete(secondRoute);
  await page.getByRole('button',{name:'恢复添加模组',exact:true}).click();
  await page.getByText('上传结果',{exact:true}).waitFor();
  await page.getByText('two.jar',{exact:true}).waitFor();
  assert.equal(await page.getByText('Fixture verified',{exact:false}).count(), 2);
  assert.equal(uploads.length, 2);
  assert.equal(await page.evaluate(() => window.fixtureEvents.closed), 0);
  assert.equal(await page.getByRole('button',{name:'取消添加',exact:true}).count(), 1, 'explicit cancellation remains available');
});

test('resumed final review shows optional project titles, with a labelled fallback for unresolved projects', async t => {
  const page = await fixture(t);
  const snapshot = batch('final_review');
  snapshot.items = [{role:'optional', project_id:'OtherMod'}];
  snapshot.plan = {plan_id:'p', confirmation_token:'v1', target_mod:{name:'squaremap'}, dependencies:
    [{id:'KOHu7RCS',name:'Moonrise'}, {id:'OtherMod',name:null}].map(d => ({...d,relation:'optional',state:'unknown',will_install:false})),
    blockers:[], warnings:[], risks:[]};
  await page.route('**/api/**', route => { assert.equal(route.request().method(), 'GET'); return route.fulfill({json:snapshot}); });
  await page.evaluate(() => window.openFixture({loader:'neoforge',initialBatchId:'batch'}));
  const moonrise = page.getByRole('row').filter({hasText:'Moonrise'});
  await moonrise.getByText('不安装',{exact:true}).waitFor();
  assert.equal(await page.getByText('KOHu7RCS',{exact:true}).count(), 0);
  const unknown = page.getByRole('row').filter({hasText:'依赖名称待确认'});
  await unknown.getByText('项目 ID：OtherMod',{exact:true}).waitFor();
});

test('ordinary risk messages with the same code share one acknowledgement', async t => {
  const page = await fixture(t);
  const code = 'dependency_version_unknown';
  const messages = ['无法确认依赖 A 的版本', '无法确认依赖 B 的版本'];
  const snapshot = batch('final_review');
  snapshot.plan = {plan_id:'p', confirmation_token:'v1', target_mod:{}, dependencies:[], blockers:[], warnings:[], risks:messages.map(message => ({code,message}))};
  snapshot.capabilities.can_commit = true;
  await page.route('**/api/**', route => route.fulfill({json:snapshot}));
  await page.evaluate(() => window.openFixture({loader:'neoforge',initialBatchId:'batch'}));
  const confirm = page.getByRole('checkbox', {name: messages.join(' '), exact: true});
  const install = page.getByRole('button',{name:'开始安装',exact:true});
  await confirm.waitFor();
  assert.ok(await install.isDisabled());
  await confirm.check();
  assert.ok(await install.isEnabled());
  await confirm.uncheck();
  assert.ok(await install.isDisabled());
});
for (const source of ['upload', 'community']) {
  test(`${source}: ignoring NeoForge version requires separate confirmation for each plan`, {timeout:35000}, async t => {
    const page = await fixture(t);
    const code = 'neoforge_version_mismatch';
    const plan = {plan_id:'p', confirmation_token:'first', target_mod:{name:'fixture mod'}, dependencies:[],
      blockers:[], warnings:[], risks:[{code,message:'Mod A 要求 NeoForge 21.1.40+'},
        {code,message:'Mod B 要求 NeoForge 21.1.75+'}, {code:'other',message:'另一项风险'}]};
    const snapshot = batch('final_review');
    snapshot.plan = plan;
    snapshot.capabilities.can_commit = true;
    const commits = [];
    await page.route('**/api/**', async route => {
      if (route.request().method() === 'POST') {
        assert.ok(route.request().url().endsWith('/commit'));
        commits.push(route.request().postDataJSON());
        return route.fulfill({json:{id:'installed',kind:'install'}});
      }
      return route.fulfill({json:source === 'community' ? snapshot : {
        id:'inspect',kind:'upload_inspect',phase:'plan_ready',status:'succeeded',plan}});
    });
    await page.evaluate(source => window.openFixture(source === 'upload'
      ? {loader:'neoforge',initialTaskId:'inspect'} : {loader:'neoforge',initialBatchId:'batch'}), source);
    const ignore = page.getByRole('button',{name:'忽略版本不匹配',exact:true});
    const gate = page.getByRole('button',{name:'开始安装',exact:true});
    const otherRisk = page.getByRole('checkbox',{name:'另一项风险'});
    const warning = page.getByRole('dialog',{name:'忽略 NeoForge 版本要求？',exact:true});
    await otherRisk.check();
    assert.ok(await gate.isDisabled());
    await ignore.click();
    for (const risk of plan.risks.filter(r => r.code === code)) {
      await warning.getByText(risk.message,{exact:true}).waitFor();
    }
    await warning.getByRole('button',{name:'取消',exact:true}).click();
    assert.ok(await gate.isDisabled());
    await ignore.click();
    await warning.getByRole('button',{name:'确认忽略',exact:true}).click();
    assert.ok(await gate.isEnabled());
    await page.getByRole('button',{name:'撤销忽略',exact:true}).click();
    assert.ok(await gate.isDisabled());
    await ignore.click();
    // Rotate the reviewed token while the warning is open. No stale confirmation may survive.
    plan.confirmation_token = 'blocked'; plan.blockers.push('Minecraft 版本不匹配'); snapshot.revision++;
    await page.getByText('Minecraft 版本不匹配',{exact:true}).waitFor();
    assert.equal(await warning.count(), 0);
    assert.ok(await ignore.isDisabled());
    assert.ok(await gate.isDisabled());
    plan.confirmation_token = 'latest'; plan.blockers.length = 0; snapshot.revision++;
    await page.getByText('Minecraft 版本不匹配',{exact:true}).waitFor({state:'detached'});
    await page.getByRole('checkbox',{name:'我已重新核对更新后的安装计划内容'}).click();
    await ignore.click();
    await warning.getByRole('button',{name:'确认忽略',exact:true}).click();
    assert.ok(await gate.isDisabled(), 'ignoring NeoForge cannot acknowledge other risks');
    await otherRisk.check();
    assert.deepEqual(commits, []);
    await gate.click();
    await page.waitForFunction(() => window.fixtureEvents.tasks.includes('installed'));
    assert.deepEqual(commits,[{plan_id:'p',confirmation_token:'latest',acknowledge_risks:[code,'other']}]);
  });
}

for (const source of ['upload', 'community']) {
  test(`${source}: minimizing review retains the plan; only explicit cancel releases it`, {timeout:20000}, async t => {
    const page = await fixture(t);
    const plan = {plan_id:'plan',confirmation_token:'token',target_mod:{name:'fixture'},dependencies:[],
      risks:[{code:'r',message:'风险事项'}],blockers:[],warnings:[]};
    const task = {id:'inspect',kind:'upload_inspect',status:'succeeded',phase:'plan_ready',plan};
    const snapshot = batch('final_review'); snapshot.plan = plan; snapshot.capabilities.can_commit = true;
    let acceptCancel;
    const pending = new Promise(resolve => { acceptCancel = resolve; });
    const writes = [];
    await page.route('**/api/**', async route => {
      const req = route.request();
      if (req.method() === 'GET') return route.fulfill({json:source === 'community' ? snapshot : task});
      writes.push(req.url());
      assert.ok(req.url().endsWith(source === 'community' ? '/batches/batch/cancel' : '/tasks/inspect/cancel'));
      acceptCancel(route);
    });
    await page.evaluate(s => window.openFixture(s === 'upload' ? {initialTaskId:'inspect'} : {initialBatchId:'batch'}),source);
    const cancel = page.getByRole('button',{name:'取消计划',exact:true});
    const install = page.getByRole('button',{name:'开始安装',exact:true});
    const restore = page.getByRole('button',{name:'恢复添加模组'});
    await page.getByRole('checkbox',{name:'风险事项'}).check();
    assert.ok(await install.isEnabled());
    assert.equal(await page.getByRole('button',{name:/关闭/}).count(),0);
    await minimize(page);
    await restore.click();
    await page.keyboard.press('Escape');
    await page.waitForFunction(() => !document.querySelector('dialog[open]'));
    assert.equal(await page.evaluate(() => window.fixtureEvents.closed),0);
    await restore.click();
    assert.ok(await install.isEnabled(), 'same reviewed plan is restored');
    assert.deepEqual(writes, []);
    await cancel.click();
    const route = await pending;
    assert.ok(await install.isDisabled());
    await minimize(page); // in-flight cancellation remains mounted
    if (source === 'community') {
      const nonce = route.request().postDataJSON().client_request_id;
      assert.match(nonce,/^[A-Za-z0-9_-]{16,64}$/);
      snapshot.revision++; snapshot.phase = 'cancelled'; snapshot.plan = null;
      snapshot.capabilities.can_cancel = false; snapshot.capabilities.can_commit = false;
      await route.fulfill({json:{request:{client_request_id:nonce,batch_id:'batch',status:'succeeded'},batch:snapshot}});
    } else {
      assert.equal(route.request().postData(),null);
      task.phase = 'plan_cancelled'; task.plan = null;
      await route.fulfill({json:{id:'inspect',cancelled:true}});
    }
    await restore.click();
    await page.getByText(source === 'community' ? '本次添加已取消。' : '计划已取消，未开始安装。',{exact:true}).waitFor();
    assert.equal(await cancel.count(),0);
    assert.equal(writes.length,1);
  });
}

test('lost local cancellation response pauses writes until authoritative task status returns', {timeout:20000}, async t => {
  const page = await fixture(t);
  const task = {id:'inspect',kind:'upload_inspect',status:'succeeded',phase:'plan_ready',
    plan:{plan_id:'p',confirmation_token:'t',target_mod:{},dependencies:[],risks:[],blockers:[],warnings:[]}};
  let cancelled = false, writes = 0;
  await page.route('**/api/**',async route => {
    if (route.request().method() === 'GET') return route.fulfill({json:cancelled ? {...task,phase:'plan_submitted',plan:null} : task});
    writes++; cancelled = true; await route.abort();
  });
  await page.evaluate(() => window.openFixture({initialTaskId:'inspect'}));
  await page.getByRole('button',{name:'取消计划',exact:true}).click();
  await page.getByRole('button',{name:'状态核对暂不可用'}).waitFor();
  assert.ok(await page.getByRole('button',{name:'取消计划',exact:true}).isDisabled());
  await page.getByRole('heading',{name:'安装计划已提交',exact:true}).waitFor();
  assert.equal(writes,1);
});

test('community cancel follows can_cancel, independently of blockers, and surfaces a rejected receipt', {timeout:20000}, async t => {
  const page = await fixture(t), snapshot = batch('final_review');
  snapshot.plan = {plan_id:'p', confirmation_token:'t', target_mod:{}, dependencies:[], risks:[], blockers:['依赖冲突'], warnings:[]};
  snapshot.capabilities.can_cancel = false;
  let writes = 0;
  await page.route('**/api/**', async route => {
    if (route.request().method() === 'GET') return route.fulfill({json:snapshot});
    assert.ok(route.request().url().endsWith('/batches/batch/cancel'));
    writes++;
    return route.fulfill({status:409,json:{message:'该请求未获授权'}});
  });
  await page.evaluate(() => window.openFixture({initialBatchId:'batch'}));
  const cancel = page.getByRole('button',{name:'取消计划',exact:true});
  await cancel.waitFor();
  assert.ok(await cancel.isDisabled());
  snapshot.capabilities.can_cancel = true; snapshot.revision++;
  await cancel.click();
  await page.getByText('该请求未获授权',{exact:true}).waitFor();
  assert.ok(await page.getByRole('button',{name:'开始安装',exact:true}).isDisabled());
  assert.equal(writes,1);
});

test('stream-backed manual batch is read once, then on batch changes only (including while minimized)', {timeout:20000}, async t => {
  const page = await fixture(t);
  let reads = 0;
  const snapshot = batch('awaiting_files');
  await page.route('**/api/**', async route => {
    assert.ok(route.request().url().endsWith('/batches/batch'));
    reads++;
    await route.fulfill({json:snapshot});
  });
  const update = (batchChangeKey, taskChangeKey) => page.evaluate(seed => window.openFixture(seed),
    {initialBatchId:'batch',batchChangeKey,taskChangeKey});
  await update(1,1);
  await page.getByRole('heading',{name:'补齐模组文件',exact:true}).waitFor();
  await minimize(page);
  await update(1,2);
  await page.waitForTimeout(3400); // crosses old phase timer
  assert.equal(reads,1);
  snapshot.phase = 'final_review'; snapshot.revision++;
  snapshot.plan = {plan_id:'p',confirmation_token:'t',target_mod:{},dependencies:[],risks:[],blockers:[],warnings:[]};
  await update(2,2);
  await page.getByRole('button',{name:'恢复添加模组',exact:true}).click();
  await page.getByRole('heading',{name:'确认安装',exact:true}).waitFor();
  assert.equal(reads,2);
});

test('task invalidation during upload-inspect GET is not lost; plan changes reset acknowledgements', {timeout:20000}, async t => {
  const page = await fixture(t);
  const update = taskChangeKey => page.evaluate(seed => window.openFixture(seed),
    {initialTaskId:'inspect',taskChangeKey,batchChangeKey:1});
  const task = {id:'inspect',kind:'upload_inspect',status:'running',phase:'inspecting'};
  const plan = {plan_id:'p',confirmation_token:'t',target_mod:{},dependencies:[],risks:[{code:'risk',message:'安装风险一'}],blockers:[],warnings:[]};
  let reads = 0, first;
  const pending = new Promise(resolve => { first = resolve; });
  await page.route('**/api/**', async route => {
    assert.ok(route.request().url().endsWith('/tasks/inspect'));
    if (++reads === 1) return first(route);
    await route.fulfill({json:{...task,status:'succeeded',phase:'plan_ready',plan}});
  });
  await update(1);
  const route = await pending;
  await update(2);
  await route.fulfill({json:task});
  const risk = page.getByRole('checkbox',{name:'安装风险一'});
  await risk.check();
  await page.waitForTimeout(3300);
  assert.equal(reads,2);
  plan.confirmation_token = 'new-token';
  await update(3);
  await page.getByText('我已重新核对更新后的安装计划内容').waitFor();
  assert.equal(await risk.isChecked(),false);
  assert.equal(reads,3);
});

test('recovery detail stays paused off-page and catches up once when the page resumes', {timeout:18000}, async t => {
  const page = await fixture(t);
  let reads = 0;
  const task = {id:'recover',kind:'recovery_accept',status:'running',phase:'recovering'};
  await page.route('**/api/**', async route => {
    assert.equal(route.request().method(),'GET');
    assert.ok(route.request().url().endsWith('/tasks/recover'));
    reads++;
    await route.fulfill({json:task});
  });
  const update = (streamPaused,taskChangeKey) => page.evaluate(seed => window.openFixture(seed),
    {initialTaskId:'recover',streamPaused,taskChangeKey});
  await update(false,1);
  await page.getByRole('heading',{name:'确认模组恢复'}).waitFor();
  await update(true,undefined); // disabling the WS is not an invitation to poll
  await page.waitForTimeout(1800);
  assert.equal(reads,1);
  task.status = 'succeeded';
  await update(false,2);
  await page.waitForFunction(() => window.fixtureEvents.closed === 1);
  assert.equal(reads,2);
});

test('inspection read errors keep retrying when minimized; a terminal read error can be closed', async t => {
  const page = await fixture(t);
  let reads = 0;
  await page.route('**/api/**', route => {
    assert.equal(route.request().method(),'GET');
    return route.fulfill({status:++reads === 1 ? 503 : 404,json:{message:reads === 1 ? '请稍后重试' : '任务已不存在'}});
  });
  const update = key => page.evaluate(taskChangeKey => window.openFixture({initialTaskId:'inspect',taskChangeKey}),key);
  await update(1);
  await page.getByRole('alert').waitFor();
  await minimize(page);
  await Promise.all([page.waitForResponse(r => r.status() === 404),update(2)]);
  await page.getByRole('button',{name:'恢复添加模组'}).click();
  const dialog = page.getByRole('dialog');
  await dialog.locator('header').getByRole('button',{name:/^关闭/}).click();
  assert.equal(await page.evaluate(() => window.fixtureEvents.closed),1);
  assert.equal(reads,2);
});
