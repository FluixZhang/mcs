import test from 'node:test';
import assert from 'node:assert/strict';
import { startHarness } from '../file-manager-browser/harness.mjs';
import { workspaceSnapshot } from '../workspace-snapshot.mjs';

test('system admin: server metadata section sync, cancel, catalog inspector, and cross-section navigation', async (t) => {
  const harness = await startHarness();
  t.after(() => harness.close());
  const session = await harness.openSession({ viewport: { width: 1280, height: 900 } });
  try {
    const { page } = session;
    await page.routeWebSocket('**/api/**', () => {});
    await page.route('**/api/**', (route) => {
      const path = new URL(route.request().url()).pathname;
      if (path === '/api/workspace/snapshot') {
        return route.fulfill({ json: workspaceSnapshot([]) });
      }
      if (path === '/api/config') {
        return route.fulfill({
          json: {
            groups: [
              {
                id: 'server_metadata',
                label: '服务端版本元数据',
                entries: [
                  {
                    key: 'sync_enabled',
                    label: '启用元数据自动同步',
                    type: 'boolean',
                    value: true,
                    default: true,
                    source: 'default',
                    mutable: true,
                  },
                ],
              },
            ],
          },
        });
      }
      return route.fulfill({ json: { items: [] } });
    });
    await page.route('**/api/auth/me', (route) =>
      route.fulfill({ json: { sub: 'fixture', username: 'admin' } }),
    );

    let syncCalls = 0;
    let cancelCalls = 0;
    let syncing = false;
    const mcQueries = [];

    await page.route('**/api/system/server-metadata/status', (route) =>
      route.fulfill({
        json: {
          active_generation: {
            id: 12,
            prism_sha: 'abcdef1234567890',
            parser_version: '1',
            status: 'active',
            published_at: 1732500000,
            created_at: 1732500000,
          },
          sources: [
            {
              source_name: 'prism',
              commit_sha: 'abcdef1234567890',
              last_succeeded_at: 1732500000,
            },
            {
              source_name: 'mojang',
              fingerprint: '1122334455667788',
              last_succeeded_at: 1732500000,
            },
          ],
          latest_run: {
            run_id: 'meta-sync-1',
            status: 'succeeded',
            stage: 'complete',
            trigger: 'startup',
            started_at: 1732499990,
            finished_at: 1732500000,
            bytes_read: 1024,
            entries_read: 400,
            supplemental_fetched: 10,
            prism_not_modified: true,
            published_generation_id: 12,
          },
          active_run: syncing
            ? {
                run_id: 'meta-sync-2',
                status: 'running',
                stage: 'stream_prism',
                trigger: 'manual',
                started_at: 1732500100,
                bytes_read: 512,
                entries_read: 50,
                supplemental_fetched: 0,
                prism_not_modified: false,
              }
            : null,
          active_task_id: syncing ? 'meta-task-2' : null,
          component_counts: [
            { component_uid: 'net.minecraft', total: 100, with_release_time: 100 },
            { component_uid: 'net.minecraftforge', total: 80, with_release_time: 80 },
          ],
          mc_detail_stats: { total: 100, ok: 90, no_server: 0, pending: 10, fetch_failed: 0 },
          provider_answer_stats: { total: 5, listed: 4, empty_or_unsupported: 1, fetch_failed: 0 },
          feature_flags: {
            sync_enabled: true,
            use_local_catalog: true,
            use_manifest_installer: true,
            sync_interval_secs: 21600,
          },
        },
      }),
    );

    await page.route('**/api/system/server-metadata/sync', (route) => {
      syncCalls += 1;
      syncing = true;
      return route.fulfill({
        status: 202,
        json: { task_id: 'meta-task-2', run_id: 'meta-sync-2', joined: syncCalls > 1 },
      });
    });

    await page.route('**/api/system/server-metadata/sync/*/cancel', (route) => {
      cancelCalls += 1;
      syncing = false;
      return route.fulfill({ status: 409, json: { error: 'sync_already_committed', message: '目录已进入提交，无法取消' } });
    });

    await page.route('**/api/server-versions/minecraft**', (route) => {
      const url = new URL(route.request().url());
      const relOnly = url.searchParams.get('release_only');
      const incHist = url.searchParams.get('include_historical') === 'true';
      mcQueries.push({ relOnly, incHist });
      const supported = [
        { version: '1.21.1', channel: 'release', nonstandard: false, reason: 'Mojang 官方正式版', java_major: 21, java_source: 'mojang', has_server_download: true, detail_status: 'ok', supported: true, support_tier: 'supported', bridge_supported: true },
      ];
      const preview = [
        { version: '24w14a', channel: 'preview', nonstandard: true, raw_type: 'snapshot', reason: 'Mojang 快照版', java_major: 21, java_source: 'mojang', has_server_download: true, detail_status: 'ok', supported: true, support_tier: 'supported', bridge_supported: false },
      ];
      const historical = [
        { version: '1.20.1', channel: 'release', nonstandard: false, reason: 'Mojang 官方正式版', java_major: 17, java_source: 'mojang', has_server_download: true, detail_status: 'ok', supported: false, support_tier: 'historical_unsupported', bridge_supported: false },
      ];
      const items = [
        ...supported,
        ...(relOnly === 'false' ? preview : []),
        ...(incHist ? historical : []),
      ];
      return route.fulfill({
        json: {
          generation: 12,
          total: items.length,
          items,
          next_cursor: null,
          historical_count: historical.length,
        },
      });
    });

    await page.route('**/api/server-versions/loaders**', (route) =>
      route.fulfill({
        json: {
          generation: 12,
          answer_rev: 3,
          total: 1,
          items: [
            {
              loader: 'neoforge',
              version: '21.1.1',
              release_time: '2024-08-09T10:00:00Z',
              channel: 'release',
              nonstandard: false,
              reason: '按常规纯数字分段编号判断为正式版',
              installable: true,
            },
          ],
          next_cursor: null,
          meta: {
            mc_version: '1.21.1',
            mc_release_time: '2024-08-08T12:24:45Z',
            fabric_cutoff_utc: '2024-08-13T12:24:45Z',
            fabric_delay_hours: 120,
            excluded_missing_time_count: 1,
            excluded_before_cutoff_count: 2,
          },
        },
      }),
    );

    await page.goto(new URL('/', harness.baseUrl).href);
    await page.getByRole('button', { name: '系统管理', exact: true }).click();
    const menu = page.getByRole('navigation', { name: '系统管理子菜单' });
    await menu.getByRole('button', { name: /^服务端版本元数据/ }).click();

    await page.getByRole('heading', { name: '服务端版本元数据', exact: true }).waitFor();
    await page.getByText('Generation #12', { exact: true }).first().waitFor();
    await page.getByText('21.1.1').waitFor();
    await page.getByText('2024-08-13T12:24:45Z').waitFor();

    // Historical 1.20.1 is hidden by default until 显示历史版本 is toggled on
    assert.equal(await page.getByLabel('检视 Minecraft 版本').locator('option', { hasText: '1.20.1' }).count(), 0);
    await page.getByLabel(/显示历史版本/).check();
    await page.waitForFunction(() => document.body.innerText.includes('1.20.1 [历史]'));

    // Toggle release_only in inspector -> sends release_only=false to backend
    await page.getByLabel('只显示正式版（后端筛选）').uncheck();
    await page.waitForFunction(() => document.body.innerText.includes('24w14a'));
    assert.ok(mcQueries.some((q) => q.relOnly === 'true') && mcQueries.some((q) => q.relOnly === 'false'));
    assert.ok(mcQueries.some((q) => !q.incHist) && mcQueries.some((q) => q.incHist));

    // Trigger manual sync and verify cancel button + 409 notice
    await page.getByRole('button', { name: '立即同步' }).click();
    await page.getByRole('button', { name: '取消同步' }).waitFor();
    assert.equal(syncCalls, 1);

    await page.getByRole('button', { name: '取消同步' }).click();
    await page.getByText('目录已进入提交，无法取消').waitFor();
    assert.equal(cancelCalls, 1);

    // Cross-navigate to System Config pre-filtered to server_metadata
    await page.getByRole('button', { name: '配置开关与源' }).click();
    await page.getByRole('heading', { name: '系统配置', exact: true }).waitFor();
    await page.getByText('启用元数据自动同步').waitFor();
    assert.deepEqual(session.pageErrors, []);
  } finally {
    await session.close();
  }
});
