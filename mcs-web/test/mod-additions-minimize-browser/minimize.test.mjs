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

async function minimize(page, footer = false) {
  const dialog = page.getByRole('dialog');
  await dialog.locator(footer ? 'footer' : 'header').getByRole('button', {name: /最小化/}).click();
  await page.waitForFunction(() => document.querySelector('[data-testid=visibility]').textContent === 'minimized');
  assert.equal(await page.locator('dialog[open]').count(), 0, 'minimized dialog must leave the native modal top layer');
  assert.equal(await page.evaluate(() => window.fixtureEvents.closed), 0, 'minimize is not close');
}

function batch(phase = 'awaiting_files') {
  return {batch_id:'batch',instance_id:'fixture',revision:1,phase,created_at_ms:Date.now(),expires_at_ms:Date.now()+60000,current_task_id:null,cancel_requested:false,selection_complete:true,selection_token:'fixture-selection',items:[],files:[],environment_checks:[],issues:[],progress:{completed:0,total:0,current_file:null},capabilities:{can_select:true,can_acquire:false,can_retry:false,can_upload:true,can_sync_modrinth:false,can_commit:false,can_cancel:true},plan:null,execution_task_id:null,changed_files:[],refresh_error:null};
}

const jar = name => ({name,mimeType:'application/java-archive',buffer:Buffer.from(`fixture ${name}`)});

test('local upload selection and in-flight XHR survive minimize; task polling continues hidden', {timeout:25000}, async t => {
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
  await page.evaluate(() => window.openFixture({initialMode:'upload'}));
  await page.locator('input[type=file]').setInputFiles(jar('local.jar'));
  await page.evaluate(() => { window.originalFileInput = document.querySelector('input[type=file]'); });
  await minimize(page);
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
  const deadline = Date.now() + 7000;
  while (polls < 2 && Date.now() < deadline) await new Promise(resolve => setTimeout(resolve, 50));
  assert.ok(polls >= 2, 'hidden task keeps polling');
  assert.equal(posts, 1, 'restoring must not replay upload');
  assert.equal(await page.locator('dialog[open]').count(), 0, 'hidden upload-to-task transition must not reopen the dialog');
  await page.getByRole('button',{name:'恢复添加模组',exact:true}).click();
  await page.getByRole('heading',{name:'准备安装计划',exact:true}).waitFor();
  await page.getByRole('dialog').locator('footer').getByRole('button',{name:'关闭',exact:true}).click();
  assert.equal(await page.evaluate(() => window.fixtureEvents.closed), 1);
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
  await page.getByText('需要人工介入补齐文件',{exact:true}).waitFor();
  await page.locator('input[type=file][multiple]').setInputFiles([jar('one.jar'),jar('two.jar')]);
  const firstRoute = await first;
  await minimize(page, true);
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
  await page.getByText('本次上传处理结果：',{exact:true}).waitFor();
  await page.getByText('two.jar',{exact:true}).waitFor();
  assert.equal(await page.getByText('Fixture verified',{exact:false}).count(), 2);
  assert.equal(uploads.length, 2);
  assert.equal(await page.evaluate(() => window.fixtureEvents.closed), 0);
  assert.equal(await page.getByRole('button',{name:'取消批次并排空',exact:true}).count(), 1, 'explicit cancellation remains available');
});
