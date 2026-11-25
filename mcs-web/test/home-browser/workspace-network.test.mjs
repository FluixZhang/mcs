import test from 'node:test';
import assert from 'node:assert/strict';
import { startHarness } from '../file-manager-browser/harness.mjs';
import { workspaceSnapshot } from '../workspace-snapshot.mjs';

test('home avoids REST fan-out; metrics run only for a visible running modded instance', async t => {
  const harness = await startHarness(); t.after(() => harness.close());
  const session = await harness.openSession(); t.after(() => session.close());
  const { page } = session;
  page.setDefaultTimeout(7000);
  const id = 'sample', base = `/api/instances/${id}`, metrics = `${base}/metrics`;
  await page.addInitScript(id => localStorage.setItem('mcs.selectedInstanceId', id), id);
  await page.clock.install();
  const calls = [];
  let socket;
  const snapshot = (name, state, loader, overrides) => workspaceSnapshot([
    { metadata: { id, name, state, loader } },
  ], id, overrides);
  await page.routeWebSocket('**/api/**', ws => {
    const url = new URL(ws.url());
    if (url.pathname === '/api/workspace/stream') socket = ws;
    if (url.pathname === '/api/tasks/stream') ws.send(JSON.stringify({ type: 'snapshot', tasks: [] }));
  });
  await page.route('**/api/**', route => {
    const path = new URL(route.request().url()).pathname;
    calls.push(path);
    if (path === '/api/auth/me') return route.fulfill({ json: { sub: 'fixture', username: 'operator' } });
    if (path === '/api/workspace/snapshot') return route.fulfill({ json: snapshot('Initial', 'stopped', 'fabric') });
    if (path === '/api/tasks') return route.fulfill({ json: { tasks: [] } });
    if (path === `${base}/preflight`) return route.fulfill({ json: { checks: [] } });
    if (path === `${base}/bridge`) return route.fulfill({ json: { installed: false } });
    if (path === metrics) return route.fulfill({ json: { telemetry: { online_players: 2 } } });
    return route.fulfill({ status: 404 });
  });
  const chosen = name => page.getByRole('button', { name: `切换实例：${name}`, exact: true });
  const publish = async (name, state, loader, overrides) => {
    socket.send(JSON.stringify(snapshot(name, state, loader, overrides)));
    await chosen(name).waitFor();
  };
  await page.goto(new URL('/', harness.baseUrl).href);
  await chosen('Initial').waitFor();
  assert.equal(new URL(socket.url()).searchParams.get('instance_id'), id);
  await publish('Live', 'stopped', 'fabric', { instance_activity: { running: 0, blocked: 4, cleanup_pending: 0 } });
  await page.getByTestId('home-operation-activity').getByText('阻断待处理 4').waitFor();
  const baseline = calls.length;
  await page.clock.fastForward(16_000);
  assert.deepEqual(calls.slice(baseline), [], 'no idle REST polling while stream is healthy');
  await publish('Vanilla', 'running', 'vanilla');
  await page.clock.fastForward(16_000);
  const ancillary = ['/api/auth/me', '/api/workspace/snapshot', '/api/tasks', `${base}/bridge`, `${base}/preflight`];
  assert.deepEqual(calls.filter(path => !ancillary.includes(path)), [],
    'no legacy instance, activity, lifecycle, history, or stopped/vanilla metrics reads');

  await publish('Modded', 'running', 'fabric');
  await page.getByText('在线 2 人').waitFor();
  await page.getByRole('button', { name: '系统管理', exact: true }).click();
  await page.getByRole('navigation', { name: '系统管理子菜单' }).waitFor();
  const metricCount = () => calls.filter(path => path === metrics).length;
  const paused = metricCount();
  await page.clock.fastForward(16_000);
  assert.equal(metricCount(), paused, 'hidden home underneath admin must not poll metrics');
  await Promise.all([page.waitForResponse(r => new URL(r.url()).pathname === metrics), page.getByRole('button', { name: /返回/ }).click()]);
  assert.deepEqual(session.pageErrors, []);
});
