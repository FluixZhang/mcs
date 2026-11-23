// Run only through Docker Compose in the approved test service directory.
import test from 'node:test';
import assert from 'node:assert/strict';
import {createRequire} from 'node:module';
import {fileURLToPath} from 'node:url';
import {createServer} from 'vite';
import {startHarness} from '../file-manager-browser/harness.mjs';

async function fixture(t) {
  const {chromium} = createRequire(import.meta.url)(process.env.PLAYWRIGHT_PATH || 'playwright');
  const vite = await createServer({configLoader:'runner',root:fileURLToPath(new URL('../../',import.meta.url)),logLevel:'error',server:{host:'127.0.0.1',port:0},cacheDir:'/tmp/footer-vite-cache'});
  await vite.listen(); t.after(() => vite.close());
  const browser = await chromium.launch({executablePath:process.env.CHROMIUM_EXECUTABLE_PATH,args:['--no-sandbox','--disable-dev-shm-usage']});
  t.after(() => browser.close());
  const page = await browser.newPage({viewport:{width:390,height:740}});
  page.setDefaultTimeout(6000);
  const errors = []; page.on('pageerror',error => errors.push(error.message));
  page.on('console',message => { if(message.type()==='error') console.error(message.text()); });
  t.after(() => assert.deepEqual(errors,[]));
  await page.goto(`http://127.0.0.1:${vite.httpServer.address().port}/test/dialog-footers-browser/fixture.html`);
  await page.getByRole('dialog',{name:'游戏消息设置'}).waitFor();
  return page;
}

async function assertFooter(dialog, names) {
  await dialog.waitFor({state:'visible'});
  assert.equal(await dialog.locator('footer').count(),1,'one footer only');
  for (const name of names) {
    const action = dialog.getByRole('button',{name,exact:true});
    assert.equal(await action.count(),1,`${name} is not duplicated`);
    assert.ok(await action.evaluate(node => node.closest('footer') !== null),`${name} belongs to footer`);
    assert.ok(await action.evaluate(node => node.classList.contains('ui-btn') && !node.classList.contains('ui-btn-sm') && !node.classList.contains('ui-btn-lg')));
    assert.equal(await action.evaluate(node => getComputedStyle(node).getPropertyValue('--btn-height').trim()),'32px');
  }
}

test('configuration footer retains native validation, Enter submit, pending close guard, failure and cancel', async t => {
  const page = await fixture(t), dialog = page.getByRole('dialog'), fields = dialog.getByRole('spinbutton');
  await assertFooter(dialog,['取消','保存设置']);
  assert.equal(await dialog.locator('form button').count(),0);
  assert.ok(await dialog.getByRole('button',{name:'保存设置'}).evaluate(node => node.form === document.querySelector('dialog form')));
  await fields.nth(0).fill('0');
  await dialog.getByRole('button',{name:'保存设置'}).click();
  assert.equal(await page.evaluate(() => window.saveCalls.length),0,'invalid form must not submit');
  await fields.nth(0).fill('12');
  await fields.nth(0).press('Enter');
  await page.waitForFunction(() => window.saveCalls.length === 1);
  assert.equal(await dialog.getByRole('button',{name:'保存中…'}).isDisabled(),true);
  assert.equal(await dialog.getByRole('button',{name:'取消',exact:true}).isDisabled(),true);
  await page.keyboard.press('Escape');
  assert.ok(await dialog.isVisible(),'pending save keeps dialog open');
  await page.evaluate(() => window.completeSave('Fixture save failed'));
  await dialog.getByRole('alert').getByText('Fixture save failed',{exact:true}).waitFor();
  await dialog.getByRole('button',{name:'取消',exact:true}).click();
  await dialog.waitFor({state:'detached'});
  assert.equal(await page.evaluate(() => window.fixtureCloseCount),1);
});

test('configuration footer saves once and the external-link footer returns without navigation', async t => {
  const page = await fixture(t), dialog = page.getByRole('dialog');
  await dialog.getByRole('button',{name:'保存设置'}).click();
  await page.waitForFunction(() => window.saveCalls.length === 1);
  await page.evaluate(() => window.completeSave());
  await dialog.waitFor({state:'detached'});
  const href = page.url();
  await page.evaluate(() => window.openLink());
  await assertFooter(dialog,['返回浏览']);
  assert.equal(await dialog.getByRole('textbox').inputValue(),'https://example.test/mod');
  await dialog.getByRole('button',{name:'返回浏览'}).click();
  await dialog.waitFor({state:'detached'});
  assert.equal(page.url(),href);
});

function batch(overrides = {}) {
  return {batch_id:'batch',instance_id:'fixture',revision:1,phase:'selection_ready',created_at_ms:Date.now(),expires_at_ms:Date.now()+60000,current_task_id:null,cancel_requested:false,selection_complete:true,selection_token:'fixture-selection',items:[{item_id:'root',identity:null,project_id:null,declared_version_id:null,name:'Fixture Mod',role:'root',selected:true,user_selected:true,locked:true,locked_by:[],metadata_state:'resolved',installed_state:'not_matched',satisfied_by:null,needs_acquisition:true,file_id:null}],files:[],environment_checks:[],issues:[],progress:{completed:0,total:1,current_file:null},capabilities:{can_select:true,can_acquire:true,can_retry:false,can_upload:true,can_sync_modrinth:false,can_commit:false,can_cancel:true},plan:null,execution_task_id:null,changed_files:[],refresh_error:null,...overrides};
}

async function openBatch(page, snapshot, mutate) {
  await page.getByRole('dialog').getByRole('button',{name:'取消',exact:true}).click();
  await page.route('**/api/**', async route => {
    const req = route.request();
    if (req.method() !== 'GET') return mutate(route,req);
    return route.fulfill({json:snapshot});
  });
  await page.evaluate(() => window.openBatch());
}

test('batch selection and download cancellation actions move into the existing footer without losing payloads', async t => {
  const page = await fixture(t), snapshot = batch();
  const writes = [];
  await openBatch(page,snapshot,async (route,req) => {
    writes.push({url:req.url(),body:req.postDataJSON(),header:req.headers()['x-mcs-request']});
    snapshot.phase = req.url().endsWith('/cancel') ? 'cancelled' : 'acquiring'; snapshot.revision++;
    await route.fulfill({json:{request:{client_request_id:req.postDataJSON().client_request_id,batch_id:'batch',status:'succeeded'},batch:snapshot}});
  });
  const dialog = page.getByRole('dialog');
  await dialog.getByText('Fixture Mod',{exact:true}).waitFor();
  await assertFooter(dialog,['取消添加','开始下载 (1 项)','稍后继续']);
  await dialog.getByRole('button',{name:'开始下载 (1 项)',exact:true}).click();
  await dialog.getByRole('heading',{name:'下载模组'}).waitFor();
  assert.equal(writes[0].header,'1');
  assert.equal(writes[0].body.expected_revision,1);
  assert.equal(writes[0].body.selection_token,'fixture-selection');
  assert.equal(writes[0].body.action,'start');
  await assertFooter(dialog,['取消下载','稍后继续']);
  await dialog.getByRole('button',{name:'取消下载',exact:true}).click();
  await dialog.getByRole('heading',{name:'已取消添加',exact:true}).waitFor();
  await assertFooter(dialog,['关闭','重新选择模组']);
  assert.equal(writes.length,2);
  assert.match(writes[1].url,/\/cancel$/);
});

test('the active file shows byte progress independent of file count, including unknown sizes', async t => {
  const page = await fixture(t), snapshot = batch({phase:'acquiring'});
  snapshot.progress = {completed:0,total:1,current_file:'one.jar',current_file_received_bytes:2_000_000,current_file_total_bytes:4_000_000};
  await openBatch(page,snapshot,() => { throw new Error('unexpected write'); });
  const dialog = page.getByRole('dialog'), bar = dialog.getByRole('progressbar',{name:'当前文件下载进度'});
  await dialog.getByText('已处理 0 / 1 个文件',{exact:true}).waitFor();
  await dialog.getByText('已下载 2.00 MB / 4.00 MB',{exact:true}).waitFor();
  assert.equal(await bar.evaluate(el => el.position),0.5);
  snapshot.progress = {completed:0,total:1,current_file:'one.jar',current_file_received_bytes:3_000_000};
  await dialog.getByText('已下载 3.00 MB · 总大小未知',{exact:true}).waitFor();
  assert.equal(await bar.evaluate(el => el.position),-1);
  snapshot.progress = {completed:0,total:1,current_file:'two.jar'};
  await dialog.getByText('two.jar',{exact:true}).waitFor();
  assert.equal(await bar.count(),0);
  assert.equal(await dialog.getByText(/3.00 MB/).count(),0);
});

test('batch selection disabled state and terminal recovery guard survive footer extraction', async t => {
  const page = await fixture(t), snapshot = batch();
  snapshot.capabilities.can_acquire = false;
  await openBatch(page,snapshot,() => {throw new Error('unexpected write');});
  const dialog = page.getByRole('dialog');
  await dialog.getByText('Fixture Mod',{exact:true}).waitFor();
  assert.equal(await dialog.getByRole('button',{name:'开始下载 (1 项)',exact:true}).isDisabled(),true);
  snapshot.phase = 'recovery_required'; snapshot.changed_files = ['fixture.jar'];
  await page.evaluate(() => window.openBatch());
  await dialog.getByRole('heading',{name:'请先恢复实例',exact:true}).waitFor();
  await assertFooter(dialog,['返回模组列表']);
  assert.equal(await dialog.getByRole('button',{name:'重新选择模组',exact:true}).count(),0);
  await dialog.getByRole('button',{name:'返回模组列表',exact:true}).click();
  await dialog.waitFor({state:'detached'});
});

test('pending-file cancellation is in the footer while file-level upload actions stay in the body', async t => {
  const page = await fixture(t), snapshot = batch({phase:'awaiting_files'}), writes = [];
  await openBatch(page,snapshot,async (route,req) => {
    writes.push(req.url());
    return route.fulfill({status:409,json:{message:'Fixture cancel rejected'}});
  });
  const dialog = page.getByRole('dialog');
  await dialog.getByRole('heading',{name:'补齐模组文件',exact:true}).waitFor();
  await assertFooter(dialog,['取消添加','稍后继续']);
  assert.equal(await dialog.locator('footer input[type=file]').count(),0);
  assert.equal(await dialog.locator('input[type=file][multiple]').count(),1);
  await dialog.getByRole('button',{name:'取消添加',exact:true}).click();
  await dialog.getByText('Fixture cancel rejected',{exact:true}).waitFor();
  assert.equal(writes.length,1);
  assert.match(writes[0],/\/cancel$/);
});

test('missing files offer only the available download actions, and retry targets that file', async t => {
  const page = await fixture(t), snapshot = batch({phase:'awaiting_files'}), writes = [];
  snapshot.capabilities.can_retry = true;
  snapshot.files = [{file_id:'missing',filename:'fixture.jar',identity:{provider:'modrinth'},state:'awaiting_file',
    expected_hashes:{sha1:'example-hash'},allowed_methods:['official_download','upload_exact']}];
  await openBatch(page,snapshot,async (route,req) => {
    const body = req.postDataJSON();
    writes.push(body);
    snapshot.phase = 'acquiring';
    snapshot.revision++;
    return route.fulfill({json:{request:{client_request_id:body.client_request_id,batch_id:'batch',status:'succeeded'},batch:snapshot}});
  });
  const dialog = page.getByRole('dialog');
  await dialog.getByText('fixture.jar',{exact:true}).waitFor();
  assert.equal(await dialog.getByRole('button',{name:/从 Modrinth/}).count(),0);
  assert.equal(await dialog.locator('input[type=file]').count(),1,'one file picker matches uploaded files');
  assert.equal(await dialog.getByText('SHA-1: example-hash',{exact:true}).isVisible(),false);
  await dialog.getByRole('button',{name:'重试下载',exact:true}).click();
  await dialog.getByRole('heading',{name:'下载模组',exact:true}).waitFor();
  assert.equal(writes.length,1);
  assert.equal(writes[0].action,'retry');
  assert.deepEqual(writes[0].file_ids,['missing']);
});

test('FileManager unsaved and create confirmations use one footer and retain their callbacks', async t => {
  const harness = await startHarness(); t.after(() => harness.close());
  const session = await harness.openSession(); t.after(() => session.close());
  const {page,api,pageErrors} = session;
  await page.locator('.file-tree-row',{hasText:'notes.txt'}).first().click();
  await page.getByRole('button',{name:'编辑',exact:true}).click();
  await page.locator('.file-text-area textarea').fill('Footer unsaved fixture');
  await page.locator('.file-tree-row',{hasText:'server.properties'}).first().click();
  const dialog = page.getByRole('dialog',{name:'未保存的修改'});
  await assertFooter(dialog,['留在此处','放弃并继续','保存并继续']);
  await dialog.getByRole('button',{name:'留在此处',exact:true}).click();
  assert.equal(await page.locator('.file-text-area textarea').inputValue(),'Footer unsaved fixture');
  await page.locator('.file-tree-row',{hasText:'server.properties'}).first().click();
  await dialog.getByRole('button',{name:'保存并继续',exact:true}).click();
  await dialog.waitFor({state:'detached'});
  assert.ok(api.getRequests().some(r => r.method==='PUT' && r.body.content==='Footer unsaved fixture'));
  assert.deepEqual(pageErrors,[]);
});
