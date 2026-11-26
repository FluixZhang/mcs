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
    const mcRequests = [];
    let failFabricOnce = true;

    await page.route('**/api/server-versions/minecraft**', (route) => {
      const url = new URL(route.request().url());
      const releaseOnly = url.searchParams.get('release_only') !== 'false';
      const includeHistorical = url.searchParams.get('include_historical') === 'true';
      mcRequests.push({ releaseOnly, includeHistorical });
      const supportedRelease = [
        { version: '26.1', channel: 'release', nonstandard: false, reason: 'Mojang 官方正式版', java_major: 25, java_source: 'mojang', has_server_download: true, detail_status: 'ok', supported: true, support_tier: 'supported', bridge_supported: true },
        { version: '1.21.4', channel: 'release', nonstandard: false, reason: 'Mojang 官方正式版', java_major: 21, java_source: 'mojang', has_server_download: true, detail_status: 'ok', supported: true, support_tier: 'supported', bridge_supported: true },
      ];
      const historicalRelease = [
        { version: '1.19.4', channel: 'release', nonstandard: false, reason: 'Mojang 官方正式版', java_major: 17, java_source: 'mojang', has_server_download: true, detail_status: 'ok', supported: false, support_tier: 'historical_unsupported', bridge_supported: false, unsupported_reason: '低于 1.20' },
      ];
      const preview = [
        { version: '25w02a', channel: 'preview', nonstandard: true, raw_type: 'snapshot', reason: 'Mojang 快照版', java_major: 21, java_source: 'mojang', has_server_download: true, detail_status: 'ok', supported: true, support_tier: 'supported', bridge_supported: false },
      ];
      const items = releaseOnly
        ? (includeHistorical ? [...supportedRelease, ...historicalRelease] : supportedRelease)
        : (includeHistorical ? [...supportedRelease, ...preview, ...historicalRelease] : [...supportedRelease, ...preview]);
      return route.fulfill({
        json: {
          generation: 5,
          total: items.length,
          items,
          next_cursor: null,
          policy: { min_mc_version: '1.20', supported_schemes: ['1.20+', '26.x+'] },
          historical_count: historicalRelease.length,
        },
      });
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
            mc_version: '1.19.4',
            mc_release_time: '2023-03-14T13:25:51Z',
            fabric_cutoff_utc: '2023-03-19T13:25:51Z',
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

    // Wait for MC list; 26.1 & 1.21.4 are shown, historical 1.19.4 is hidden by default, NO loader request yet!
    await page.getByRole('button', { name: /Minecraft 26\.1/ }).waitFor();
    await page.getByRole('button', { name: /Minecraft 1\.21\.4/ }).waitFor();
    assert.equal(await page.getByRole('button', { name: /Minecraft 1\.19\.4/ }).count(), 0);
    assert.equal(loaderRequests.length, 0);

    // Select 1.21.4 -> first request returns 503 error (distinct from empty list!)
    await page.getByRole('button', { name: /Minecraft 1\.21\.4/ }).click();
    await page.getByText('读取 FABRIC 列表失败').waitFor();
    await page.getByRole('button', { name: '重试读取' }).click();

    // Retry returns genuine empty Fabric 5-day notice
    await page.getByText(/暂无满足五天规则的 Fabric Loader/).waitFor();
    await page.getByText(/2024-12-08T12:00:00Z/).waitFor();

    // Enable historical versions -> 1.19.4 appears with 历史 badge and remains selectable
    await page.getByLabel(/显示历史版本/).check();
    await page.getByRole('button', { name: /Minecraft 1\.19\.4.*历史/ }).waitFor();
    await page.getByRole('button', { name: /Minecraft 1\.19\.4/ }).click();
    await page.getByRole('button', { name: /0\.16\.10/ }).waitFor();
    const disabledBtn = page.getByRole('button', { name: /0\.14\.0/ });
    assert.ok(await disabledBtn.isDisabled());

    // Toggle off release_only -> backend returns snapshot 25w02a with badge
    await page.getByLabel('只显示正式版').uncheck();
    await page.getByRole('button', { name: /Minecraft 25w02a/ }).waitFor();
    assert.ok(mcRequests.some((r) => !r.includeHistorical) && mcRequests.some((r) => r.includeHistorical));
    assert.deepEqual(session.pageErrors, []);
  } finally {
    await session.close();
  }
});

test('ModpackPicker MC filter defaults to supported >= 1.20 / 26.x+ and reveals legacy via 历史版本 toggle', async (t) => {
  const harness = await startHarness();
  t.after(() => harness.close());
  const session = await harness.openSession({ viewport: { width: 1280, height: 900 } });
  try {
    const { page } = session;
    await page.routeWebSocket('**/api/**', () => {});
    await page.route('**/api/**', (route) => {
      const url = new URL(route.request().url());
      if (url.pathname === '/api/auth/me') return route.fulfill({ json: { sub: 'fixture', username: 'operator' } });
      if (url.pathname === '/api/workspace/snapshot') return route.fulfill({ json: workspaceSnapshot([]) });
      if (url.pathname === '/api/mc/versions') {
        const incHist = url.searchParams.get('include_historical') === 'true';
        const supported = [
          { id: '26.1', type: 'release', url: '', supported: true, support_tier: 'supported', bridge_supported: true },
          { id: '1.21.4', type: 'release', url: '', supported: true, support_tier: 'supported', bridge_supported: true },
        ];
        const historical = [
          { id: '1.19.4', type: 'release', url: '', supported: false, support_tier: 'historical_unsupported', bridge_supported: false },
        ];
        return route.fulfill({
          json: {
            versions: incHist ? [...supported, ...historical] : supported,
            policy: { min_mc_version: '1.20', supported_schemes: ['1.20+', '26.x+'] },
            historical_count: historical.length,
          },
        });
      }
      if (url.pathname === '/api/modpacks/search') {
        return route.fulfill({ json: { hits: [], total: 0 } });
      }
      return route.fulfill({ json: { items: [] } });
    });

    await page.goto(new URL('/', harness.baseUrl).href);
    await page.getByRole('button', { name: /新建/ }).first().click();
    await page.getByRole('button', { name: /社区整合包/ }).click();

    const mcSelect = page.getByLabel('Minecraft 版本');
    await mcSelect.locator('option', { hasText: '26.1' }).waitFor({ state: 'attached' });
    assert.equal(await mcSelect.locator('option', { hasText: '1.19.4' }).count(), 0);

    await page.getByLabel(/历史版本/).check();
    await mcSelect.locator('option', { hasText: '1.19.4 [历史]' }).waitFor({ state: 'attached' });
    assert.deepEqual(session.pageErrors, []);
  } finally {
    await session.close();
  }
});

test('HomePanel bridge dialog distinguishes direct vs optimistic badges and supports manual selection for legacy < 1.20 instances', async (t) => {
  const harness = await startHarness();
  t.after(() => harness.close());
  const session = await harness.openSession({ viewport: { width: 1280, height: 900 } });
  try {
    const { page } = session;
    const installed = [];
    await page.routeWebSocket('**/api/**', () => {});
    await page.route('**/api/**', async (route) => {
      const req = route.request();
      const url = new URL(req.url());
      const p = url.pathname;
      if (p === '/api/auth/me') return route.fulfill({ json: { sub: 'fixture', username: 'operator' } });
      if (p === '/api/workspace/snapshot') {
        const requested = url.searchParams.get('instance_id') || '';
        return route.fulfill({
          json: workspaceSnapshot([
            { metadata: { id: 'modern-1', name: 'Modern Forge', state: 'stopped', mc_version: '1.21.4', loader: 'forge', loader_version: '66.1.4' } },
            { metadata: { id: 'legacy-1', name: 'Legacy 1.19.4', state: 'stopped', mc_version: '1.19.4', loader: 'forge', loader_version: '45.2.0' } },
          ], requested),
        });
      }
      if (p === '/api/instances/modern-1/bridge') {
        return route.fulfill({
          json: { installed: false, enabled: false, artifact_id: null, bridge_version: null, compatible: true, reason: null, mc_supported: true, bridge_supported: true },
        });
      }
      if (p === '/api/instances/modern-1/bridge/recommendations') {
        return route.fulfill({
          json: {
            mc_policy: { supported: true, tier: 'supported', bridge_supported: true, validation_supported: true, min_supported_version: '1.20', reason_code: null, reason: null },
            artifacts: [
              { artifact_id: 'forge-direct', bridge_version: '1.0.0', protocol: 1, loader: 'forge', mc_versions: ['1.21.4'], loader_versions: ['66.1.4'], java_major: 21, sha256: 'a', size: 1024, file: 'direct.jar', verified: true, optimistic_verified: false, verification_kind: 'direct', optimistic_bounds: null, basis: 'verified' },
              { artifact_id: 'forge-opt', bridge_version: '1.0.0', protocol: 1, loader: 'forge', mc_versions: ['1.21.4'], loader_versions: ['66.1.0'], java_major: 21, sha256: 'b', size: 1024, file: 'opt.jar', verified: false, optimistic_verified: true, verification_kind: 'optimistic', optimistic_bounds: { low: '66.1.0', high: '66.1.9' }, basis: 'optimistic_verified' },
            ],
          },
        });
      }
      if (p === '/api/instances/legacy-1/bridge') {
        if (req.method() === 'POST') {
          installed.push(req.postDataJSON());
          return route.fulfill({ json: { artifact_id: 'legacy-forge-manual' } });
        }
        return route.fulfill({
          json: { installed: installed.length > 0, enabled: installed.length > 0, artifact_id: installed[0]?.artifact_id ?? null, bridge_version: '0.9.0', compatible: false, reason: null, mc_supported: false, bridge_supported: false, policy_reason: 'MC 1.19.4 低于 1.20' },
        });
      }
      if (p === '/api/instances/legacy-1/bridge/recommendations') {
        return route.fulfill({
          json: {
            mc_policy: { supported: false, tier: 'historical_unsupported', bridge_supported: false, validation_supported: false, min_supported_version: '1.20', reason_code: 'mc_below_min_supported', reason: 'MC 1.19.4 低于 1.20' },
            artifacts: [],
          },
        });
      }
      if (p === '/api/bridge/artifacts') {
        return route.fulfill({
          json: {
            artifacts: [
              { artifact_id: 'legacy-forge-manual', bridge_version: '0.9.0', protocol: 1, loader: 'forge', mc_versions: ['1.19.4'], loader_versions: ['45.2.0'], java_major: 17, sha256: 'c', size: 2048, file: 'legacy.jar' },
            ],
          },
        });
      }
      return route.fulfill({ json: { items: [], running: 0, blocked: 0, cleanup_pending: 0 } });
    });

    await page.goto(new URL('/', harness.baseUrl).href);
    // 1. Modern instance: check direct vs optimistic badges
    await page.getByRole('button', { name: '安装桥接模组' }).click();
    const dialog = page.getByRole('dialog', { name: '安装桥接模组' });
    await dialog.getByText('✓ 实测').first().waitFor();
    await dialog.getByText(/≈ 乐观 \(66\.1\.0↔66\.1\.9\)/).first().waitFor();
    await dialog.getByRole('button', { name: '返回' }).click();

    // 2. Switch to legacy 1.19.4 instance -> see concise unsupported hint AND manually install from inventory fallback
    await page.getByRole('button', { name: /Modern Forge/ }).click();
    await page.getByRole('button', { name: /Legacy 1\.19\.4/ }).click();
    await page.getByRole('heading', { name: 'Legacy 1.19.4' }).waitFor();
    await page.getByRole('button', { name: '安装桥接模组' }).click();
    const legacyDialog = page.getByRole('dialog', { name: '安装桥接模组' });
    await legacyDialog.getByText(/低于 1\.20，不支持官方 Bridge 自动验证/).waitFor();
    await legacyDialog.getByTestId('bridge-artifact-install-btn').click();
    assert.deepEqual(installed, [{ artifact_id: 'legacy-forge-manual' }]);
    assert.deepEqual(session.pageErrors, []);
  } finally {
    await session.close();
  }
});
