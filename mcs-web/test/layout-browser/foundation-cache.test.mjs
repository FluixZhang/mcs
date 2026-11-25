import test from 'node:test';
import assert from 'node:assert/strict';
import { startHarness } from '../file-manager-browser/harness.mjs';
import { workspaceSnapshot } from '../workspace-snapshot.mjs';

test('global foundation cache: dedicated browse, page, confirm before clearing, handle busy and refresh', async t => {
  const harness = await startHarness(); t.after(() => harness.close());
  const session = await harness.openSession({ viewport: { width: 390, height: 844 } });
  try {
    const { page } = session;
    await page.routeWebSocket('**/api/**', () => {});
    await page.route('**/api/**', route => route.fulfill({ json: new URL(route.request().url()).pathname === '/api/workspace/snapshot' ? workspaceSnapshot([]) : { items: [] } }));
    await page.route('**/api/auth/me', route => route.fulfill({ json: { sub: 'fixture', username: 'operator' } }));
    let objects = 51, writes = 0, reject = true;
    const reads = [];
    const examplePath = 'libraries/org/example/server/1.0/server-1.0.jar';
    const objectSize = 32 * 1024 ** 2;
    await page.route('**/api/system/foundation-cache**', route => {
      const req = route.request(), url = new URL(req.url());
      if (req.method() === 'GET') {
        const offset = Number(url.searchParams.get('offset')); reads.push(offset);
        assert.equal(url.searchParams.get('limit'), '50');
        return route.fulfill({ json: { offset, limit: 50, object_count: objects, reference_count: 0, total_bytes: objects * objectSize, indexed_at_ms: 1000,
          entries: Array.from({ length: Math.min(50, objects - offset) }, (_, i) => ({ sha256: String(offset + i).padStart(64, '0'), sha1: '0'.repeat(40), size: objectSize, reference_count: 0, example_path: offset + i === 0 ? examplePath : i === 1 ? null : undefined })) } });
      }
      assert.equal(url.pathname, '/api/system/foundation-cache/clear'); assert.equal(req.method(), 'POST'); assert.deepEqual(req.postDataJSON(), { confirm: true });
      assert.equal(req.headers()['x-mcs-request'], '1'); writes++;
      if (reject) { reject = false; return route.fulfill({ status: 409, json: { message: 'foundation_cache_busy' } }); }
      objects = 0; return route.fulfill({ json: { removed_objects: 51, removed_bytes: 51 * objectSize } });
    });
    await page.goto(new URL('/', harness.baseUrl).href);
    await page.getByRole('button', { name: '系统管理', exact: true }).click();
    const menu = page.getByRole('navigation', { name: '系统管理子菜单' });
    await menu.getByRole('button', { name: /^数据管理/ }).click();
    await page.getByRole('heading', { name: '数据管理', exact: true }).waitFor();
    assert.equal(await page.getByText('清空基础缓存').count(), 0); assert.deepEqual(reads, []);
    await menu.getByRole('button', { name: /^服务端基础缓存/ }).click();
    const table = page.getByRole('table', { name: '缓存对象' });
    await table.getByText(examplePath, { exact: true }).waitFor();
    assert.equal(await table.getByText(/示例路径/).count(), 1);
    await page.getByText(/1\.59 GiB（1,711,276,032 字节）/).waitFor();
    await page.getByRole('button', { name: '下一页' }).click();
    await page.getByText('第 2 页').waitFor(); assert.deepEqual(reads.slice(-2), [0, 50]);
    const clear = page.getByRole('button', { name: '清空基础缓存' }); await clear.click();
    const dialog = page.getByRole('dialog', { name: '清空服务端基础缓存？' });
    await dialog.getByRole('button', { name: '取消' }).click(); assert.equal(writes, 0);
    await clear.click(); await dialog.getByRole('button', { name: '确认清空' }).click();
    await dialog.getByRole('alert').getByText('缓存正在使用中，请稍后重试。').waitFor(); assert.equal(writes, 1);
    await dialog.getByRole('button', { name: '确认清空' }).click();
    await page.getByText('暂无缓存对象。').waitFor(); assert.ok(await clear.isDisabled());
    assert.equal(writes, 2); assert.deepEqual(reads.slice(-3), [0, 50, 0]); assert.deepEqual(session.pageErrors, []);
  } finally { await session.close(); }
});
