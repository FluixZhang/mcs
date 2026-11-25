// Run with PLAYWRIGHT_PATH and CHROMIUM_EXECUTABLE_PATH, as in game-messages-browser.
import test from 'node:test';
import { workspaceSnapshot } from '../workspace-snapshot.mjs';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';
import { createServer } from 'vite';

async function fixture(t) {
  const { chromium } = createRequire(import.meta.url)(process.env.PLAYWRIGHT_PATH || 'playwright');
  const vite = await createServer({configLoader:'runner',cacheDir:'/tmp/events-vite-cache',root:fileURLToPath(new URL('../../', import.meta.url)),logLevel:'error',server:{host:'127.0.0.1',port:0}});
  await vite.listen(); t.after(() => vite.close());
  const browser = await chromium.launch({executablePath:process.env.CHROMIUM_EXECUTABLE_PATH});
  t.after(() => browser.close());
  const page = await browser.newPage(); page.setDefaultTimeout(5000);
  return {page,url:`http://127.0.0.1:${vite.httpServer.address().port}/test/events-browser/fixture.html`};
}

test('reading older lines survives live updates and the same viewport expands fullscreen', async t => {
  const {page,url} = await fixture(t);
  let tick = 0;
  await page.route('**/mod-scans/scan1/log?*', route => route.fulfill({json:{lines:Array.from({length:300},(_,i)=>`line ${i + tick}`),truncated:!!tick++}}));
  await page.goto(url+'?live');
  const view = page.locator('.mc-log-output');
  await page.waitForFunction(() => document.querySelector('.mc-log-output')?.scrollTop > 1000);
  await view.evaluate(e => { e.scrollTop = 120; });
  const original = await view.textContent();
  await page.waitForTimeout(2400); // span two live polls, including implementations that pause polling entirely
  assert.equal(await view.evaluate(e => e.scrollTop),120);
  assert.equal(await view.textContent(),original,'a rolling tail must not replace the lines under the reader');
  await page.getByRole('button',{name:'全屏查看'}).click();
  await page.waitForFunction(() => !!document.fullscreenElement);
  await page.getByRole('button',{name:'退出全屏'}).click();
  await page.waitForFunction(() => !document.fullscreenElement);
});

test('history clear and individual log delete require confirmation and target different resources', async t => {
  const {page,url} = await fixture(t);
  const deletes=[]; let logs=['1700000000000','1700000000001'];
  await page.route('**/api/**', async route => {
    const req=route.request(), path=new URL(req.url()).pathname;
    if(req.method()==='DELETE') {
      deletes.push([path,req.headers()['x-mcs-request']]);
      if(path.includes('/logs/')) { logs=logs.filter(id=>!path.endsWith(id)); return route.fulfill({status:204}); }
      return route.fulfill({json:{cleared_operations:1,cleared_events:2,skipped_operations:0}});
    }
    if(path.endsWith('/logs')) return route.fulfill({json:{logs:logs.map((id,i)=>({id,current:id==='1700000000001',started_at_ms:Number(id),size_bytes:20}))}});
    return route.fulfill({json:{items:[],next_before:null,events:[]}});
  });
  await page.goto(url);
  const clear=page.getByRole('button',{name:'清理历史'}), dialog=page.getByRole('dialog');
  await clear.click(); await dialog.getByRole('button',{name:'取消'}).click(); assert.equal(deletes.length,0);
  await clear.click(); await dialog.getByRole('button',{name:/确认/}).click(); await dialog.waitFor({state:'hidden'});
  await page.getByRole('tab',{name:'运行日志'}).click();
  const logId='1700000000000', base='/api/instances/fixture';
  assert.equal(await page.getByRole('link',{name:`下载运行日志 ${logId}`}).getAttribute('href'),`${base}/logs/${logId}/download`);
  assert.ok(await page.getByRole('button',{name:'删除运行日志 1700000000001'}).isDisabled());
  const del=page.getByRole('button',{name:`删除运行日志 ${logId}`});
  await del.click(); await dialog.getByRole('button',{name:'取消'}).click(); assert.equal(deletes.length,1);
  await del.click(); await dialog.getByRole('button',{name:/确认/}).click(); await del.waitFor({state:'detached'});
  assert.deepEqual(deletes,[[`${base}/operations`,'1'],[`${base}/logs/${logId}`,'1']]);
});

test('lifecycle evidence is readable in the list, operation detail and historical timeline', async t => {
  const {page, url} = await fixture(t);
  const op = {
    id:'op-example', sequence:7, instance_id:'fixture', kind:'lifecycle_restart', source_id:'source',
    status:'running', phase:'countdown', started_at:'1000', updated_at:'2000', finished_at:null,
    context:{action:'restart', actor:'scheduler', scheduled:true, delay_seconds:300, trigger:'daily', run_id:'old-run'}, progress:null, result:null, blockers:[], logs:[],
    cleanup:'retained', capabilities:{delete:false, cancel_url:null, resolve_url:null},
  };
  const event = {
    id:9, kind:'lifecycle_announcement', created_at:'2000', log_id:null, message:'Recorded milestone',
    details:{remaining_seconds:30},
  };
  await page.route('**/api/**', route => {
    const path = new URL(route.request().url()).pathname;
    assert.ok(!path.endsWith('/activity'), 'panel activity comes from the workspace');
    const json = path.endsWith('/events') ? [event] : path.endsWith('/op-example')
      ? {operation:op, events:[event], events_truncated:false} : {items:[op], next_before:null};
    return route.fulfill({json});
  });
  await page.addInitScript(snapshot => { window.fixtureSnapshot = snapshot; }, workspaceSnapshot([{id:'fixture'}], 'fixture', {
    instance_activity:{running:1,blocked:0,cleanup_pending:0}, recent_operations:[op],
  }));
  await page.goto(url);
  await page.getByTestId('events-panel').getByText('进行中 1', {exact:true}).waitFor();
  const search = page.getByRole('textbox', {name:'搜索操作记录'});
  await search.fill('每日');
  const row = page.locator('[data-operation-id="op-example"]');
  await row.waitFor();
  assert.match(await row.innerText(), /重启实例/);
  assert.match(await row.innerText(), /5 分钟/);
  const events = page.getByTestId('operation-events-section');
  await events.getByText('记录时剩余 30 秒').waitFor();
  assert.ok(await events.getByText('Recorded milestone').isVisible());
  await page.getByRole('tab', {name:'历史事件流'}).click();
  await page.getByRole('textbox', {name:'搜索历史事件'}).fill('30 秒');
  await page.getByRole('button', {name:/记录时剩余 30 秒/}).click();
  assert.ok(await page.locator('.mc-panel-sub.select-text').getByText('Recorded milestone', {exact:true}).isVisible());
});

test('mod history uses installer labels while retaining diagnostic identifiers on request', async t => {
  const {page,url} = await fixture(t);
  const op = {
    id:'install-example', sequence:1, instance_id:'fixture', kind:'mod_install_batch', source_id:'batch-example',
    status:'blocked', phase:'awaiting_files', started_at:'1000', updated_at:'2000', finished_at:null,
    context:{batch_id:'batch-example'}, progress:{completed:1,total:2,unit:'files'}, result:null,
    blockers:[{code:'missing_files',payload:{file_ids:['example.jar']}}], logs:[], cleanup:'retained',
    capabilities:{delete:false,cancel_url:null,resolve_url:'/api/instances/fixture/mods/additions/batches/batch-example'},
  };
  const event = {id:1,kind:'mod_add_acquire',message:'example.jar',created_at:'2000',log_id:null,details:{}};
  await page.route('**/api/**', route => {
    const path = new URL(route.request().url()).pathname;
    return route.fulfill({json:path.endsWith('/install-example') ? {operation:op, events:[event], events_truncated:false}
      : {items:[op], next_before:null}});
  });
  await page.goto(url);
  const detail = page.getByTestId('operation-detail-view');
  await detail.getByRole('button',{name:'补齐文件'}).waitFor();
  const text = await detail.innerText();
  assert.match(text,/下载模组文件/);
  assert.match(text,/1 \/ 2 个文件/);
  assert.doesNotMatch(text,/mod_add_acquire|file_ids|batch-example|批次/);
  await detail.getByText('记录信息',{exact:true}).click();
  assert.match(await detail.innerText(),/安装编号：batch-example/);
});

test('history outside the workspace preview reconciles in foreground and explicit refresh drops cached pages', async t => {
  const {page,url} = await fixture(t); await page.clock.install();
  const op = sequence => ({id:`history-${sequence}`, sequence, instance_id:'fixture', kind:'run', status:'finished',
    started_at:'1000', updated_at:'1100', finished_at:'1100', phase:'completed', context:{}, progress:null, result:null,
    blockers:[], logs:[], cleanup:'retained', capabilities:{delete:false,cancel_url:null,resolve_url:null}});
  let latest = 9, heads = 0;
  await page.route('**/api/**', route => {
    const url = new URL(route.request().url());
    if (url.pathname.endsWith('/operations')) {
      if (url.searchParams.has('before')) return route.fulfill({json:{items:[op(1)],next_before:null}});
      heads++; return route.fulfill({json:{items:[op(latest)],next_before:latest}});
    }
    return route.fulfill({json:{operation:op(Number(url.pathname.split('-').pop())),events:[],events_truncated:false}});
  });
  await page.goto(url); const row = seq => page.locator(`[data-operation-id="history-${seq}"]`);
  await row(9).waitFor(); await page.getByRole('button',{name:'加载更早操作记录'}).click(); await row(1).waitFor();
  latest = 10;
  await page.clock.fastForward(31000); await row(10).waitFor(); assert.ok(await row(1).isVisible());
  await page.getByLabel('刷新',{exact:true}).click(); await row(1).waitFor({state:'detached'});
  await page.evaluate(() => { Object.defineProperty(document,'hidden',{configurable:true,value:true}); document.dispatchEvent(new Event('visibilitychange')); });
  const baseline = heads; await page.clock.fastForward(61000); assert.equal(heads,baseline);
});
