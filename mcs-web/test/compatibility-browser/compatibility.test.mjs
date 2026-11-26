import test from 'node:test';
import assert from 'node:assert/strict';
import { startHarness } from '../file-manager-browser/harness.mjs';

const line = { loader: 'neoforge', mc_version: '1.20.4' };
const target = { ...line, loader_version: '20.4.237' };
const artifact = {
  loader: line.loader,
  mc_versions: [line.mc_version],
  loader_versions: ['>=20.4.200 <=20.4.250'],
  artifact_id: 'candidate',
  file: 'bridge.jar',
};
const other = {
  ...artifact,
  loader_versions: ['20.4.250'],
  artifact_id: 'other',
  file: 'older.jar',
};

const defaultLabConfig = {
  optimistic_minor_match_default: true,
  stop_on_unmatched_default: true,
  seed_cleanup_policy: 'after_target',
  retain_failed_work_dir: false,
  max_retained_work_dirs: 5,
  max_retained_seeds: 0,
  default_max_candidates: 2,
};

const defaultStorage = {
  filesystem: { total_bytes: 100 * 1024 * 1024 * 1024, available_bytes: 50 * 1024 * 1024 * 1024 },
  total_lab_unique_bytes: 250 * 1024 * 1024,
  foundation_cache: { object_count: 10, total_bytes: 100 * 1024 * 1024, reference_count: 20, indexed_at_ms: 1732500000000 },
  seeds: {
    count: 1,
    logical_bytes: 300 * 1024 * 1024,
    unique_bytes: 150 * 1024 * 1024,
    shared_bytes: 150 * 1024 * 1024,
    items: [
      {
        loader: 'neoforge',
        mc_version: '1.20.4',
        loader_version: '20.4.237',
        logical_bytes: 300 * 1024 * 1024,
        unique_bytes: 150 * 1024 * 1024,
        modified_at_ms: 1732500000000,
      },
    ],
  },
  work_dirs: {
    count: 1,
    retained_count: 1,
    orphaned_count: 0,
    total_bytes: 50 * 1024 * 1024,
    items: [
      {
        name: 'mcs-validation-fail-1',
        retained: true,
        mc_version: '1.20.4',
        loader: 'neoforge',
        loader_version: '20.4.237',
        run_id: 'run-fail-1',
        bytes: 50 * 1024 * 1024,
        modified_at_ms: 1732500000000,
      },
    ],
  },
  runtimes: {
    count: 1,
    total_bytes: 50 * 1024 * 1024,
    items: [{ name: 'temurin-21-x64', bytes: 50 * 1024 * 1024 }],
  },
  candidates: { count: 0, total_bytes: 0 },
  journal_bytes: 1024 * 64,
};

test('unified all-MC tree shows >= 1.20 & 26.x together, distinguishes direct vs optimistic, verifies via context menu, and manages lab settings', async t => {
  const harness = await startHarness();
  t.after(() => harness.close());
  const session = await harness.openSession({ viewport: { width: 1280, height: 900 } });
  try {
    const { page } = session;
    const optimisticTarget = {
      mc_version: '1.20.4',
      loader: 'neoforge',
      loader_version: '20.4.236',
      available: true,
      verified_artifact_ids: [],
      optimistic_artifact_ids: ['candidate'],
      optimistic_evidence: [{ artifact_id: 'candidate', low: '20.4.230', high: '20.4.237' }],
    };
    const directTarget = {
      mc_version: '1.20.2',
      loader: 'neoforge',
      loader_version: '20.2.88',
      available: true,
      verified_artifact_ids: ['candidate'],
      optimistic_artifact_ids: [],
      optimistic_evidence: [],
    };
    const legacyIgnored = {
      mc_version: '1.19.4',
      loader: 'forge',
      loader_version: '45.2.0',
      available: true,
      verified_artifact_ids: [],
    };
    let labConfig = { ...defaultLabConfig };
    let storage = structuredClone(defaultStorage);
    const catalog = {
      targets: [optimisticTarget, directTarget, legacyIgnored],
      sync_jobs: [],
      artifacts: [other, artifact],
      runs: [],
      capabilities: [
        { id: 'handshake', label: '握手', revision: 1 },
        { id: 'telemetry.tps', label: 'TPS 采样', revision: 2 },
      ],
      lab_config: labConfig,
      storage_summary: {
        total_lab_unique_bytes: storage.total_lab_unique_bytes,
        seeds_count: 1,
        seeds_unique_bytes: storage.seeds.unique_bytes,
        work_dirs_count: 1,
        retained_work_dirs_count: 1,
        work_dirs_bytes: storage.work_dirs.total_bytes,
        runtimes_count: 1,
        runtimes_bytes: storage.runtimes.total_bytes,
      },
    };
    const writes = [];
    let rejectVerify = true;
    let activityReads = 0;

    await page.route('**/api/mc/versions**', route =>
      route.fulfill({
        json: {
          versions: [
            { id: '26.1', type: 'release', supported: true },
            { id: '1.20.4', type: 'release', supported: true },
            { id: '1.20.2', type: 'release', supported: true },
            { id: '1.19.4', type: 'release', supported: false },
          ],
          policy: { min_mc_version: '1.20', supported_schemes: ['1.20+', '26.x+'] },
          historical_count: 1,
        },
      }),
    );

    await page.route('**/api/admin/bridge-validation**', async route => {
      const req = route.request();
      const pathname = new URL(req.url()).pathname;
      const tail = pathname.split('/').at(-1);
      if (tail === 'activity') {
        activityReads++;
        const job = catalog.sync_jobs[0];
        if (job?.status === 'running') {
          if (activityReads === 1) job.lines[0] = { loader: 'forge', status: 'completed', count: 0 };
          else {
            job.status = 'completed';
            catalog.targets.push({ ...target, available: true, verified_artifact_ids: [] });
          }
        }
        return route.fulfill({ json: { run: catalog.runs[0] ?? null, sync_jobs: catalog.sync_jobs, auto_match_jobs: [] } });
      }
      if (tail === 'config') {
        if (req.method() === 'PUT') {
          const body = req.postDataJSON();
          writes.push(['config', body]);
          labConfig = { ...labConfig, ...body };
          return route.fulfill({ json: labConfig });
        }
        return route.fulfill({ json: labConfig });
      }
      if (tail === 'storage') {
        return route.fulfill({ json: storage });
      }
      if (tail === 'cleanup') {
        const body = req.postDataJSON();
        writes.push(['cleanup', body]);
        storage = {
          ...storage,
          total_lab_unique_bytes: 100 * 1024 * 1024,
          seeds: { count: 0, logical_bytes: 0, unique_bytes: 0, shared_bytes: 0, items: [] },
        };
        return route.fulfill({
          json: { removed_seeds: 1, removed_work_dirs: 0, removed_runtimes: 0, freed_bytes: 150 * 1024 * 1024, storage },
        });
      }
      if (req.method() === 'GET') {
        return route.fulfill({ json: catalog });
      }
      writes.push([tail, req.postDataJSON()]);
      if (tail === 'sync') {
        catalog.sync_jobs = [
          {
            id: 'sync-1',
            mc_version: '1.20.4',
            scope: 'single',
            status: 'running',
            lines: ['forge', 'fabric', 'neoforge'].map(l => ({ loader: l, status: 'running' })),
          },
        ];
      }
      if (tail === 'verify') {
        if (rejectVerify) {
          rejectVerify = false;
          return route.fulfill({ status: 409, json: { message: '实验环境忙' } });
        }
        catalog.runs = [
          {
            ...target,
            id: 'run-1',
            artifact_id: 'other',
            file: 'older.jar',
            status: 'partial',
            summary: '握手成功，遥测未验证',
            log_tail: '[INFO] probe complete',
            checks: [
              { capability: 'handshake', revision: 1, status: 'passed', detail: '身份一致' },
              { capability: 'telemetry.tps', revision: 1, status: 'passed', detail: '历史修订' },
            ],
          },
        ];
      }
      return route.fulfill({ status: 202, json: {} });
    });

    await page.goto(new URL('/test/compatibility-browser/fixture.html', harness.baseUrl).href);

    // Unified tree contains 26.1, 1.20.4, 1.20.2 together and NEVER 1.19.4
    const tree = page.getByRole('list', { name: 'Bridge 验证目录' });
    await tree.getByRole('button', { name: /^MC 26\.1 / }).first().waitFor();
    await tree.getByRole('button', { name: /^MC 1\.20\.4 / }).first().waitFor();
    await tree.getByRole('button', { name: /^MC 1\.20\.2 / }).first().waitFor();
    assert.equal(await tree.getByText('1.19.4').count(), 0);
    assert.equal(await page.getByText(/≥ 1\.20.*MC/).count(), 0);
    assert.equal(await page.getByText('显示历史版本').count(), 0);

    // Open MC 1.20.4 -> NeoForge -> click optimistic 20.4.236 -> inspect optimistic provenance card
    await tree.getByRole('button', { name: /^MC 1\.20\.4 / }).first().click();
    const neoButtons = tree.locator('button.file-tree-row', { hasText: 'NeoForge' });
    await neoButtons.nth(1).click();
    const optLeaf = tree.locator('button.file-tree-row', { hasText: '20.4.236' });
    await optLeaf.waitFor();
    await optLeaf.click();

    const detailRegion = page.getByRole('region', { name: '目标详情' });
    await detailRegion.getByText('乐观推断兼容').waitFor();
    await detailRegion.getByText('边界 20.4.230 ↔ 20.4.237').waitFor();

    // Sync MC 1.20.4 via MC row context menu, wait for 20.4.237 to appear, verify via context menu
    await tree.getByRole('button', { name: /^MC 1\.20\.4 / }).first().click({ button: 'right' });
    await page.getByRole('menuitem', { name: '同步 MC 1.20.4 目录' }).click();
    const build = tree.locator('button.file-tree-row', { hasText: '20.4.237' });
    await build.waitFor();

    await build.click({ button: 'right' });
    await page.getByRole('menuitem', { name: '验证 Bridge 文件' }).click();
    const dialog = page.getByRole('dialog', { name: '验证 Bridge 文件' });
    await dialog.getByText('eula=true', { exact: true }).waitFor();
    assert.ok(await dialog.getByRole('radio', { name: /bridge\.jar/ }).isChecked());
    await dialog.getByRole('radio', { name: /older\.jar/ }).check();
    await dialog.getByRole('button', { name: '开始实测验证' }).click();
    await dialog.getByRole('alert').filter({ hasText: '实验环境忙' }).waitFor();
    await dialog.getByRole('button', { name: '开始实测验证' }).click();
    await dialog.waitFor({ state: 'hidden' });
    assert.deepEqual(writes.at(-1), ['verify', { ...target, artifact_id: 'other' }]);

    // Run detail is displayed in runs tab with app-consistent logs
    const history = page.getByRole('region', { name: '历史执行' });
    await history.getByText('[INFO] probe complete').waitFor();
    await history.getByText('能力检查明细').click();
    await history.getByText('握手（修订 1） · 通过：身份一致').waitFor();

    // Switch to Lab settings tab -> edit switch -> save -> cleanup seeds via WorkspaceDialog
    await page.getByRole('tab', { name: /验证环境/ }).click();
    const lab = page.getByTestId('bridge-lab-settings');
    await lab.getByText('250.0 MB').waitFor();
    const retainSwitch = lab.getByRole('switch', { name: '验证失败时保留临时工作目录' });
    await retainSwitch.click();
    await lab.getByRole('button', { name: '保存配置' }).click();
    await lab.getByText('已保存验证环境默认配置。').waitFor();
    assert.equal(writes.at(-1)[0], 'config');
    assert.equal(writes.at(-1)[1].retain_failed_work_dir, true);

    await lab.getByRole('button', { name: '清理全部 Seed' }).click();
    const cleanDialog = page.getByRole('dialog', { name: '清理全部 Seed 测试实例？' });
    await cleanDialog.getByRole('button', { name: '确认清理' }).click();
    await cleanDialog.waitFor({ state: 'hidden' });
    await lab.getByText(/清理完成.*释放 150\.0 MB/).waitFor();
    assert.deepEqual(writes.at(-1), ['cleanup', { scope: 'seeds' }]);
    assert.deepEqual(session.pageErrors, []);
  } finally {
    await session.close();
  }
});

test('sync cancellation uses WorkspaceDialog (no window.confirm) and offline MC fallback still enforces >= 1.20.2', async t => {
  const harness = await startHarness();
  t.after(() => harness.close());
  const session = await harness.openSession({ viewport: { width: 1280, height: 900 } });
  try {
    const { page } = session;
    const job = {
      id: 'sync-2',
      mc_version: '1.20.4',
      scope: 'all',
      mc_versions_total: 2,
      mc_versions_completed: 0,
      current_mc_version: '1.20.4',
      status: 'running',
      lines: [
        { loader: 'forge', status: 'running' },
        { loader: 'fabric', status: 'pending' },
      ],
    };
    const catalog = {
      targets: [],
      runs: [],
      artifacts: [{ ...artifact, mc_versions: ['1.17.1', '1.20.4'] }],
      capabilities: [],
      sync_jobs: [job],
    };
    const writes = [];
    await page.route('**/api/mc/versions**', route => route.fulfill({ status: 503, json: {} }));
    await page.route('**/api/admin/bridge-validation**', route => {
      const req = route.request();
      if (req.method() === 'POST') {
        writes.push(new URL(req.url()).pathname);
        assert.equal(req.headers()['x-mcs-request'], '1');
        job.status = 'cancelling';
        return route.fulfill({ json: job });
      }
      return route.fulfill({
        json: req.url().endsWith('/activity')
          ? { run: null, sync_jobs: [job], auto_match_jobs: [] }
          : catalog,
      });
    });

    await page.goto(new URL('/test/compatibility-browser/fixture.html', harness.baseUrl).href);
    await page.getByText(/官方 MC 列表不可用/).waitFor();
    // 1.17.1 is excluded even in offline artifact fallback; 1.20.4 stays visible
    const tree = page.getByRole('list', { name: 'Bridge 验证目录' });
    await tree.locator('button.file-tree-row', { hasText: 'MC 1.20.4' }).waitFor();
    assert.equal(await tree.getByText('1.17.1').count(), 0);

    await page.getByRole('button', { name: '取消同步 sync-2' }).click();
    const confirmDialog = page.getByRole('dialog', { name: '确认取消目录同步？' });
    await confirmDialog.getByRole('button', { name: '确认取消同步', exact: true }).click();
    await confirmDialog.waitFor({ state: 'hidden' });
    assert.deepEqual(writes, ['/api/admin/bridge-validation/sync/sync-2/cancel']);

    job.status = 'cancelled';
    await page.getByRole('button', { name: '同步全部目录' }).waitFor();
    assert.deepEqual(session.pageErrors, []);
  } finally {
    await session.close();
  }
});
