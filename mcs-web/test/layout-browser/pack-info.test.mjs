import test from 'node:test';
import { workspaceSnapshot } from '../workspace-snapshot.mjs';
import assert from 'node:assert/strict';
import { startHarness } from '../file-manager-browser/harness.mjs';

const origin = { provider: 'modrinth', project_id: 'project', project_name: 'Sample Pack', version_id: 'v2', version_name: '2.0' };
const installations = [
  ['source', '当前实例名称', 'v2', '2.0'],
  ['duplicate', '同版本第二个实例', 'v2', '2.0'],
  ['older', '旧版本实例', 'v1', '1.0'],
].map(([instance_id, instance_name, version_id, version_name]) => ({
  instance_id, instance_name, version_id, version_name,
  mc_version: '1.20.1', loader: 'forge', loader_version: '47.4.0', state: 'stopped', current: instance_id === 'source',
}));

for (const viewport of [{ width: 1440, height: 1000 }, { width: 390, height: 844 }]) {
  test(`整合包信息居中且保留同版本多个实例 ${viewport.width}`, async t => {
    const harness = await startHarness();
    t.after(() => harness.close());
    const session = await harness.openSession({ viewport });
    t.after(() => session.close());
    const { page } = session;
    const writes = [];
    await page.routeWebSocket('**/api/**', () => {});
    await page.route('**/api/**', route => {
      const request = route.request(), path = new URL(request.url()).pathname;
      if (request.method() !== 'GET') writes.push(path);
      const json = {
        '/api/workspace/snapshot': workspaceSnapshot([{ metadata: { id: 'source', name: '原实例', state: 'stopped', mc_version: '1.20.1', modpack_info: origin } }]),
        '/api/instances/source/modpack/installations': { scope: 'project', installations },
      }[path] ?? { items: [] };
      return route.fulfill({ json });
    });
    await page.route('**/api/auth/me', route => route.fulfill({json:{sub:'fixture',username:'operator'}}));
    await page.goto(new URL('/', harness.baseUrl).href);
    const trigger = page.getByTitle('查看整合包信息', { exact: true });
    await trigger.click();
    const dialog = page.getByRole('dialog', { name: '整合包信息', exact: true });
    const list = dialog.getByTestId('installed-modpack-list');
    await list.getByText('同版本第二个实例', { exact: true }).waitFor();
    assert.equal(await list.locator('li').count(), 3);
    assert.equal(await list.locator('[data-instance-id="source"]').count(), 1);
    assert.equal(await list.locator('[data-instance-id="duplicate"]').count(), 1);
    assert.equal(await list.locator('[data-instance-id="older"]').count(), 1);
    assert.equal((await list.locator('li dl > div:first-child dd').allTextContents()).filter(text => text.startsWith('2.0')).length, 2);
    const bounds = await dialog.boundingBox();
    assert.ok(bounds);
    assert.ok(Math.abs(bounds.x + bounds.width / 2 - viewport.width / 2) <= 2);
    assert.ok(Math.abs(bounds.y + bounds.height / 2 - viewport.height / 2) <= 2);
    assert.ok(bounds.width <= viewport.width - 16);
    assert.ok(bounds.height <= viewport.height - 16);
    if (viewport.width > 1000) assert.ok(bounds.width >= 900, 'desktop information dialog must be larger than the old popover');
    assert.ok(await dialog.evaluate(node => node.scrollWidth <= node.clientWidth), 'dialog must not overflow horizontally');
    await page.keyboard.press('Escape');
    await dialog.waitFor({ state: 'hidden' });
    assert.equal(await trigger.evaluate(node => document.activeElement === node), true);
    assert.deepEqual(writes, []);
    assert.deepEqual(session.pageErrors, []);
  });
}

test('已安装版本读取失败明确报错并可重试，不伪造空列表', async t => {
  const harness = await startHarness();
  t.after(() => harness.close());
  const session = await harness.openSession();
  t.after(() => session.close());
  const { page } = session;
  let failed = true;
  await page.routeWebSocket('**/api/**', () => {});
  await page.route('**/api/**', route => {
    const path = new URL(route.request().url()).pathname;
    if (path === '/api/instances/source/modpack/installations') return route.fulfill(failed
      ? { status: 503, json: { error: 'application_unavailable' } }
      : { json: { scope: 'project', installations } });
    return route.fulfill({ json: path === '/api/workspace/snapshot'
      ? workspaceSnapshot([{ metadata: { id: 'source', name: '原实例', state: 'stopped', mc_version: '1.20.1', modpack_info: origin } }])
      : { items: [] } });
  });
  await page.route('**/api/auth/me', route => route.fulfill({json:{sub:'fixture',username:'operator'}}));
  await page.goto(new URL('/', harness.baseUrl).href);
  await page.getByTitle('查看整合包信息', { exact: true }).click();
  const list = page.getByTestId('installed-modpack-list');
  await list.getByRole('alert').waitFor();
  assert.match(await list.getByRole('alert').innerText(), /HTTP 503/);
  assert.equal(await list.getByText('没有可显示的已安装实例。').count(), 0);
  failed = false;
  await list.getByRole('button', { name: '重试', exact: true }).click();
  await list.getByText('旧版本实例', { exact: true }).waitFor();
  assert.equal(await list.locator('li').count(), 3);
  assert.deepEqual(session.pageErrors, []);
});
