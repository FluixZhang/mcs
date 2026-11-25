import test from 'node:test';
import assert from 'node:assert/strict';
import { startHarness } from '../file-manager-browser/harness.mjs';
import { workspaceSnapshot } from '../workspace-snapshot.mjs';

test('installer BaseLoaderPicker: backend release_only toggle, no loader request before MC, Fabric 5-day empty vs 503 error', async (t) => {
  const harness = await startHarness();
  t.after(() => harness.close());
  const session = await harness.openSession({ viewport: { width: 1280, height: 900 } });
  try {
    const { page } = session;
    await page.routeWebSocket('**/api/**', () => {});
    await page.route('**/api/**', (route) => {
      const path = new URL(route.request().url()).pathname;
      if (path === '/api/workspace/snapshot') return route.fulfill({ json: workspaceSnapshot([]) });
      return route.fulfill({ json: { items: [] } });
    });
    await page.route('**/api/auth/me', (route) =>
      route.fulfill({ json: { sub: 'fixture', username: 'operator' } }),
    );

    const loaderRequests = [];
    let failFabricOnce = true;

    await page.route('**/api/server-versions/minecraft**', (route) => {
      const url = new URL(route.request().url());
      const releaseOnly = url.searchParams.get('release_only') !== 'false';
      const items = releaseOnly
        ? [
            { version: '1.21.4', channel: 'release', nonstandard: false, reason: 'Mojang 官方正式版', java_major: 21, java_source: 'mojang', has_server_download: true, detail_status: 'ok' },
            { version: '1.20.1', channel: 'release', nonstandard: false, reason: 'Mojang 官方正式版', java_major: 17, java_source: 'mojang', has_server_download: true, detail_status: 'ok' },
          ]
        : [
            { version: '1.21.4', channel: 'release', nonstandard: false, reason: 'Mojang 官方正式版', java_major: 21, java_source: 'mojang', has_server_download: true, detail_status: 'ok' },
            { version: '25w02a', channel: 'preview', nonstandard: true, raw_type: 'snapshot', reason: 'Mojang 快照版', java_major: 21, java_source: 'mojang', has_server_download: true, detail_status: 'ok' },
          ];
      return route.fulfill({ json: { generation: 5, total: items.length, items, next_cursor: null } });
    });

    await page.route('**/api/server-versions/loaders**', (route) => {
      const url = new URL(route.request().url());
      const mc = url.searchParams.get('mc');
      loaderRequests.push({ mc, loader: url.searchParams.get('loader'), releaseOnly: url.searchParams.get('release_only') });
      if (mc === '1.21.4' && failFabricOnce) {
        failFabricOnce = false;
        return route.fulfill({ status: 503, json: { error: 'catalog_unavailable', message: 'Fabric Meta 暂不可达' } });
      }
      if (mc === '1.21.4') {
        return route.fulfill({
          json: {
            generation: 5,
            answer_rev: 1,
            total: 0,
            items: [],
            next_cursor: null,
            meta: {
              mc_version: '1.21.4',
              mc_release_time: '2024-12-03T12:00:00Z',
              fabric_cutoff_utc: '2024-12-08T12:00:00Z',
              fabric_delay_hours: 120,
              excluded_missing_time_count: 1,
              excluded_before_cutoff_count: 3,
            },
          },
        });
      }
      return route.fulfill({
        json: {
          generation: 5,
          answer_rev: 2,
          total: 2,
          items: [
            { loader: 'fabric', version: '0.16.10', channel: 'release', nonstandard: false, reason: 'Fabric 官方标记为稳定版', installable: true },
            { loader: 'fabric', version: '0.14.0', channel: 'release', nonstandard: false, reason: '旧版', installable: false, uninstallable_reason: '无受支持 installer' },
          ],
          next_cursor: null,
          meta: {
            mc_version: '1.20.1',
            mc_release_time: '2023-06-12T13:25:51Z',
            fabric_cutoff_utc: '2023-06-17T13:25:51Z',
            fabric_delay_hours: 120,
            excluded_missing_time_count: 0,
            excluded_before_cutoff_count: 0,
          },
        },
      });
    });

    await page.goto(new URL('/', harness.baseUrl).href);
    await page.getByRole('button', { name: /新建/ }).first().click();
    await page.getByRole('button', { name: /Fabric/ }).click();

    // Wait for MC list; NO loader request should have been sent before MC is picked!
    await page.getByRole('button', { name: /Minecraft 1\.21\.4/ }).waitFor();
    assert.equal(loaderRequests.length, 0);

    // Select 1.21.4 -> first request returns 503 error (distinct from empty list!)
    await page.getByRole('button', { name: /Minecraft 1\.21\.4/ }).click();
    await page.getByText('读取 FABRIC 列表失败').waitFor();
    await page.getByRole('button', { name: '重试读取' }).click();

    // Retry returns genuine empty Fabric 5-day notice
    await page.getByText(/暂无满足五天规则的 Fabric Loader/).waitFor();
    await page.getByText(/2024-12-08T12:00:00Z/).waitFor();

    // Switch to 1.20.1 -> valid item selectable, installable=false disabled
    await page.getByRole('button', { name: /Minecraft 1\.20\.1/ }).click();
    await page.getByRole('button', { name: /0\.16\.10/ }).waitFor();
    const disabledBtn = page.getByRole('button', { name: /0\.14\.0/ });
    assert.ok(await disabledBtn.isDisabled());

    // Toggle off release_only -> backend returns snapshot 25w02a with badge
    await page.getByLabel('只显示正式版').uncheck();
    await page.getByRole('button', { name: /Minecraft 25w02a/ }).waitFor();
    assert.deepEqual(session.pageErrors, []);
  } finally {
    await session.close();
  }
});
