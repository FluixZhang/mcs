import test from 'node:test';
import assert from 'node:assert/strict';
import { startHarness } from '../file-manager-browser/harness.mjs';
import { workspaceSnapshot } from '../workspace-snapshot.mjs';

test('降级持续发现新任务；WS 恢复后忽略旧请求，已移除安装可查回而不重提', {timeout:60000}, async t => {
  const harness = await startHarness(); t.after(() => harness.close());
  const session = await harness.openSession(); t.after(() => session.close());
  const {page} = session;
  const writes = [], byId = [];
  const old = {id:'old', kind:'installation', status:'succeeded', created:1};
  const analysis = {id:'import', kind:'import', status:'succeeded', created:2, result:{name:'Recovered', suggested_id:'recovered'}};
  const install = {id:'install', kind:'installation', status:'running', created:3};
  let stream, acceptedImport = false, acceptedInstall = false, reconcileStatus = 404;
  let notifyPending, notifyFirst;
  const pendingPoll = new Promise(resolve => { notifyPending = resolve; });
  const firstPoll = new Promise(resolve => { notifyFirst = resolve; });
  await page.routeWebSocket('**/api/**', ws => {
    if (new URL(ws.url()).pathname !== '/api/tasks/stream') return;
    if (!stream) ws.close();  // Force REST fallback, beginning with a terminal-only list.
    stream = ws;
  });
  await page.route('**/api/**', route => {
    const req = route.request(), path = new URL(req.url()).pathname;
    if (req.method() !== 'GET') writes.push(path);
    if (path === '/api/auth/me') return route.fulfill({json:{sub:'fixture', username:'operator'}});
    if (path === '/api/workspace/snapshot') return route.fulfill({json:workspaceSnapshot([])});
    if (path === '/api/imports') { acceptedImport = true; return route.fulfill({json:{id:'import'}}); }
    if (path === '/api/installations') { acceptedInstall = true; return route.fulfill({json:{id:'install'}}); }
    if (path === '/api/tasks') {
      if (acceptedInstall) { notifyPending(route); return; }  // In flight during WS snapshot.
      notifyFirst();
      return route.fulfill({json:{tasks:acceptedImport ? [old, analysis] : [old]}});
    }
    if (path === '/api/installations/install') {
      byId.push(path);
      return route.fulfill({status:reconcileStatus, json:reconcileStatus !== 200 ? {} : {...install, status:'succeeded', result:{instance:{id:'recovered', name:'已装实例'}}}});
    }
    return route.fulfill({json:{}});
  });
  await page.goto(new URL('/', harness.baseUrl).href);
  await firstPoll;
  await page.getByTitle('新建实例', {exact:true}).click();
  await page.getByTestId('installer-wizard').locator('input[type=file]').setInputFiles({name:'test.zip', mimeType:'application/zip', buffer:Buffer.from('fixture')});
  await page.getByTestId('eula-checkbox').check(); // Analysis arrived via a later REST list.
  await page.getByRole('button',{name:'确认安装',exact:true}).click();
  const delayed = await pendingPoll;
  stream.send(JSON.stringify({type:'snapshot',tasks:[{...install,status:'blocked'}]}));
  await page.getByText(/需要人工介入：请补齐受限模组/).waitFor();
  await delayed.fulfill({json:{tasks:[{...install,status:'failed',error:'过时的请求'}]}}).catch(() => {});
  assert.equal(await page.getByText('过时的请求').count(), 0);
  assert.deepEqual(byId, [], 'healthy task feed never issues per-id checks');
  stream.send(JSON.stringify({type:'removed',id:'install'}));
  await page.getByText(/找不到任务 install/).waitFor();
  await page.getByRole('button', {name:'关闭',exact:true}).waitFor();
  assert.equal(await page.getByRole('button', {name:'最小化安装向导'}).count(), 0);
  reconcileStatus = 503;
  await page.getByRole('button',{name:'重新读取任务状态'}).click();
  await page.getByText(/暂时无法读取任务 install/).waitFor();
  reconcileStatus = 200;
  await page.getByRole('button',{name:'重新读取任务状态'}).click();
  await page.getByTestId('install-success').getByText(/已装实例（recovered）/).waitFor();
  assert.equal(byId.length, 3);
  assert.deepEqual(writes, ['/api/imports','/api/installations']);
  assert.deepEqual(session.pageErrors, []);
});
