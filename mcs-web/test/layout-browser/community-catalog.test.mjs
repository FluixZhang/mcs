import test from 'node:test';
import { workspaceSnapshot } from '../workspace-snapshot.mjs';
import assert from 'node:assert/strict';
import { startHarness } from '../file-manager-browser/harness.mjs';

test('browse mods without an instance, read the description, then view unfiltered releases', async t => {
  const harness = await startHarness();
  t.after(() => harness.close());
  const session = await harness.openSession();
  const { page } = session;
  try {
    const requests = [];
    const project = { project_id: 'sample', name: '示例模组', categories: [], description: '示例模组的介绍', description_format: 'plaintext' };
    const pagination = { offset: 0, limit: 16, returned: 1, total: 1, has_more: false, max_reachable: null };
    await page.routeWebSocket('**/api/**', () => {});
    await page.route('**/api/**', route => {
      const url = new URL(route.request().url());
      let json = {};
      if (url.pathname === '/api/auth/me') json = { sub: 'fixture', username: 'operator' };
      if (url.pathname === '/api/workspace/snapshot') json = workspaceSnapshot([]);
      if (url.pathname.startsWith('/api/catalog/mods/')) {
        requests.push({ url, method: route.request().method() });
        switch (url.pathname.split('/').pop()) {
          case 'capabilities': json = { available: true, supported_fields: [], sorts: [], loaders: [], limits: {}, category_modes: [], group_fields: [], warnings: [] }; break;
          case 'filters': json = { categories: [], game_versions: [], loaders: [], environments: [], licenses: [], disclosures: [], dictionary_errors: [] }; break;
          case 'search': json = { hits: [project], pagination }; break;
          case 'versions': json = { versions: [], pagination: { ...pagination, returned: 0, total: 0 } }; break;
          default: json = project;
        }
      }
      return route.fulfill({ json });
    });
    await page.goto(new URL('/', harness.baseUrl).href);
    await page.getByRole('button', { name: '浏览三方平台模组' }).click();
    await page.getByRole('button', { name: project.name }).click();
    await page.getByText(project.description, { exact: true }).waitFor();
    assert.equal(requests.some(({ url }) => url.pathname.endsWith('/versions')), false);
    const versionRequest = page.waitForRequest(req => new URL(req.url()).pathname.endsWith('/versions'));
    await page.getByRole('group', { name: '项目详情视图' }).getByRole('button', { name: /版本/ }).click();
    await versionRequest;
    for (const { url, method } of requests) {
      assert.equal(method, 'GET');
      assert.equal([...url.searchParams.keys()].some(key => /game_version|loader|instance/.test(key)), false, url.href);
    }
    assert.deepEqual(session.pageErrors, []);
  } finally { await session.close(); }
});
