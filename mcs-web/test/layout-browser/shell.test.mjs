import test from 'node:test';
import assert from 'node:assert/strict';
import { startHarness } from '../file-manager-browser/harness.mjs';

test('instance context, actions and task drawer at desktop and phone widths', async t => {
  const harness = await startHarness();
  t.after(() => harness.close());
  for (const width of [1440, 390]) {
    const session = await harness.openSession({ viewport: { width, height: 900 } });
    try {
      const { page } = session;
      await page.routeWebSocket('**/api/**', () => {});
      await page.route('**/api/**', route => route.fulfill({ json: new URL(route.request().url()).pathname === '/api/instances'
        ? [{ metadata: { id: 'sample', name: '测试实例', state: 'stopped', mc_version: '1.21', modpack_info: { provider: 'modrinth', project_name: '测试整合包', version_name: '1.0' } } }]
        : { items: [], running: 0, blocked: 0, cleanup_pending: 0 } }));
      await page.goto(new URL('/', harness.baseUrl).href);
      const header = page.locator('.workspace-header');
      const selector = header.getByRole('button', { name: '切换实例：测试实例' });
      const create = header.getByRole('button', { name: '新建实例' });
      await selector.waitFor();
      const a = await selector.boundingBox(), b = await create.boundingBox();
      assert.ok(a.x < b.x && b.x + b.width <= width && Math.abs(a.y - b.y) < 8);
      assert.equal(await header.getByText('浏览平台模组').count(), 0);
      assert.equal(await page.locator('#instance-overview, [aria-controls="instance-overview"]').count(), 0);
      await header.getByText('MC 1.21').waitFor();
      await header.locator('summary').click();
      await header.locator('details[open]').waitFor();
      await page.keyboard.press('Escape');
      await create.hover();
      assert.equal(await create.getAttribute('title'), '新建实例');
      await header.getByRole('button', { name: '任务', exact: true }).click();
      await page.getByRole('button', { name: '收起任务面板' }).click();
      assert.equal(await page.locator('#task-drawer').count(), 0);
      await create.click();
      const wizard = page.getByRole('dialog', {name: '新建服务端'});
      assert.equal((await wizard.locator('header').boundingBox()).height, 56);
      assert.ok(await wizard.locator('main').getByRole('navigation', {name: '安装步骤'}).isVisible());
      await wizard.locator('footer').getByRole('button', {name: '取消'}).click();
      await wizard.waitFor({state: 'hidden'});
      assert.deepEqual(session.pageErrors, []);
    } finally { await session.close(); }
  }
});
