import test from 'node:test';
import assert from 'node:assert/strict';
import { startHarness } from '../file-manager-browser/harness.mjs';
import { workspaceSnapshot } from '../workspace-snapshot.mjs';

test('workspace snapshots supersede late GET, protect dialogs, scope switches, pause hidden metrics and recover from disconnect', async t => {
  const harness = await startHarness(); t.after(() => harness.close());
  const session = await harness.openSession(); t.after(() => session.close());
  const { page } = session; page.setDefaultTimeout(6000);
  await page.addInitScript(() => localStorage.setItem('mcs.selectedInstanceId', 'A'));
  const rows = ['A', 'B'].map(id => ({metadata:{id, name:id, state:'running', loader:'fabric'}}));
  const frame = (id, name, extra) => workspaceSnapshot(rows.map(row => row.metadata.id !== id ? row :
    {metadata:{...row.metadata, name}}), id, extra);
  const sockets = new Map(), gets = [], metrics = [], legacy = [], writes = [];
  const late = Promise.withResolvers();
  await page.routeWebSocket('**/api/**', ws => {
    const url = new URL(ws.url());
    if (url.pathname !== '/api/workspace/stream') return;
    const id = url.searchParams.get('instance_id'); sockets.set(id, ws);
    ws.send(JSON.stringify(frame(id, `${id}-live`)));
  });
  await page.route('**/api/**', async route => {
    const req = route.request(), url = new URL(req.url()), path = url.pathname;
    if (req.method() !== 'GET') writes.push(path);
    if (path === '/api/auth/me') return route.fulfill({json:{sub:'operator',username:'operator'}});
    if (path === '/api/workspace/snapshot') {
      const id = url.searchParams.get('instance_id'); gets.push(id);
      if (id === 'A') await late.promise;
      return route.fulfill({json:frame(id,`${id}-rest`)});
    }
    if (/\/metrics$/.test(path)) metrics.push(path);
    if (path === '/api/instances' || path === '/api/operations/activity' || path.endsWith('/operations')) legacy.push(path);
    return route.fulfill({json:{items:[],delay_options:[30],delay_seconds:30}});
  });
  await page.goto(new URL('/', harness.baseUrl).href, {waitUntil:'domcontentloaded'});
  const button = name => page.getByRole('button',{name,exact:true});
  const heading = name => page.getByRole('heading',{name,exact:true});
  await heading('A-live').waitFor(); late.resolve();
  await button('重启').click(); await button('立刻重启').waitFor();
  sockets.get('A').send(JSON.stringify(frame('A','A-updated',{lifecycle_operation:{kind:'lifecycle_restart',phase:'countdown'}})));
  await page.getByRole('dialog').waitFor({state:'hidden'}); assert.ok(await button('重启').isDisabled());
  await button('切换实例：A-updated').click(); await page.locator('[data-instance-id="B"]').click();
  await heading('B-live').waitFor(); assert.ok(await button('重启').isEnabled());
  assert.equal(await page.getByText(/倒计时中，暂不能/).count(),0);
  await page.clock.install();
  async function hidden(value) {
    await page.evaluate(value => {
      Object.defineProperty(document, 'hidden', {configurable:true,value});
      document.dispatchEvent(new Event('visibilitychange'));
    },value);
  }
  await hidden(true); const before = [gets.length, metrics.length];
  await page.clock.fastForward(20000); assert.deepEqual([gets.length, metrics.length], before);
  await Promise.all([page.waitForResponse(r => r.url().endsWith('/metrics')), hidden(false)]);
  await heading('B-live').waitFor();
  sockets.get('B').close({code:1001,reason:'test disconnect'});
  await heading('B-rest').waitFor(); await page.clock.fastForward(1500); await heading('B-live').waitFor();
  const liveGets = gets.length; await page.clock.fastForward(20000); assert.equal(gets.length,liveGets);
  assert.deepEqual(legacy,[]); assert.deepEqual(writes,[]); assert.deepEqual(session.pageErrors,[]);
});

test('first visit without a remembered instance consumes one default snapshot, not a second subscription for the resolved id', async t => {
  const harness = await startHarness(); t.after(() => harness.close());
  const session = await harness.openSession(); t.after(() => session.close());
  const { page } = session;
  const reads = [], scopes = [], snapshot = workspaceSnapshot([{ metadata:{ id:'first', name:'First', state:'stopped' } }]);
  let socket;
  await page.routeWebSocket('**/api/**', ws => {
    const url = new URL(ws.url());
    if (url.pathname === '/api/workspace/stream') { scopes.push(url.searchParams.get('instance_id')); socket = ws; }
  });
  await page.route('**/api/**', route => {
    const url = new URL(route.request().url());
    if (url.pathname === '/api/workspace/snapshot') { reads.push(url.searchParams.get('instance_id')); return route.fulfill({ json:snapshot }); }
    return route.fulfill({ json:url.pathname === '/api/auth/me' ? { sub:'operator',username:'operator' } : {} });
  });
  await page.goto(new URL('/', harness.baseUrl).href, {waitUntil:'domcontentloaded'});
  await page.getByRole('heading',{name:'First',exact:true}).waitFor();
  socket.send(JSON.stringify(workspaceSnapshot([{metadata:{id:'first',name:'Pushed',state:'stopped'}}])));
  await page.getByRole('heading',{name:'Pushed',exact:true}).waitFor();
  assert.deepEqual(reads,['']); assert.deepEqual(scopes,['']);
});
