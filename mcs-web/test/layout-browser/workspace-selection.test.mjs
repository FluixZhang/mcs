import test from 'node:test';
import assert from 'node:assert/strict';
import { startHarness } from '../file-manager-browser/harness.mjs';
import { workspaceSnapshot } from '../workspace-snapshot.mjs';

test('removing the selected instance by stream cannot discard a file draft or apply an obsolete replacement', async t => {
  const harness = await startHarness(); t.after(() => harness.close());
  const session = await harness.openSession(); t.after(() => session.close());
  const { page } = session;
  page.setDefaultTimeout(7000);
  const row = id => ({ metadata: { id, name: id, state: 'stopped' } });
  let rows = [row('first')];
  await page.addInitScript(() => localStorage.setItem('mcs.selectedInstanceId', 'first'));
  const sockets = new Map(), selections = [];
  await page.routeWebSocket('**/api/**', socket => {
    const url = new URL(socket.url());
    if (url.pathname === '/api/workspace/stream') sockets.set(url.searchParams.get('instance_id'), socket);
  });
  await page.route('**/api/**', route => {
    const url = new URL(route.request().url());
    if (url.pathname.includes('/files')) return route.fallback(); // real FileManager + its scripted API
    if (url.pathname === '/api/auth/me') return route.fulfill({ json: { sub: 'fixture', username: 'operator' } });
    if (url.pathname === '/api/workspace/snapshot') {
      const id = url.searchParams.get('instance_id'); selections.push(id);
      return route.fulfill({ json: workspaceSnapshot(rows, id) });
    }
    return route.fulfill({ json: {} });
  });
  await page.goto(new URL('/', harness.baseUrl).href);
  await page.getByRole('button', { name: '实例文件', exact: true }).click();
  await page.locator('.file-tree-row', { hasText: 'notes.txt' }).click();
  await page.getByRole('button', { name: '编辑', exact: true }).click();
  const editor = page.locator('.file-text-area textarea');
  await editor.fill('unsaved draft');
  const publish = id => {
    rows = [row(id)];
    sockets.get('first').send(JSON.stringify(workspaceSnapshot(rows, 'first')));
  };
  publish('temporary');
  const guard = page.getByRole('dialog', { name: '未保存的修改' });
  await guard.waitFor();
  publish('final');
  assert.equal(await editor.inputValue(), 'unsaved draft');
  assert.ok(await page.getByRole('button', { name: '切换实例：first' }).isVisible());
  await guard.getByRole('button', { name: '放弃并继续' }).click();
  await page.getByRole('button', { name: '切换实例：final' }).waitFor();
  assert.ok(!selections.includes('temporary'), 'do not subscribe to a superseded fallback');
  assert.ok(!session.api.getRequests().some(req => req.method !== 'GET'), 'no implicit file save');
  assert.deepEqual(session.pageErrors, []);
});
