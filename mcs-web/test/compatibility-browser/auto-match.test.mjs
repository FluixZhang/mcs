import test from 'node:test';
import assert from 'node:assert/strict';
import { startHarness } from '../file-manager-browser/harness.mjs';

const line = { mc_version: '1.20.2', loader: 'forge' };
const target = { ...line, loader_version: '48.1.0' };
const artifact = {
  artifact_id: 'forge-file',
  file: 'forge.jar',
  loader: 'forge',
  mc_versions: ['1.21'],
  loader_versions: [],
};

test('Bridge files tab shows direct & optimistic reverse targets; full-MC & scoped auto-match submit configurable options and cancel via dialog', async t => {
  const harness = await startHarness();
  t.after(() => harness.close());
  const session = await harness.openSession({ viewport: { width: 1280, height: 900 } });
  try {
    const { page } = session;
    const writes = [];
    const jobs = [];
    let deleted = false;
    const runs = Array.from({ length: 9 }, (_, i) => ({
      ...target,
      ...artifact,
      id: 'attempt-' + i,
      file: i ? 'candidate-two.jar' : artifact.file,
      checks: [],
      summary: '',
      status: 'failed',
      stage_logs: [{ phase: 'launching', lines: ['attempt output ' + i] }],
    }));
    const catalog = {
      targets: [
        {
          ...target,
          available: true,
          verified_artifact_ids: [artifact.artifact_id],
          optimistic_artifact_ids: [],
        },
        {
          ...line,
          loader_version: '48.0.9',
          available: true,
          verified_artifact_ids: [],
          optimistic_artifact_ids: [artifact.artifact_id],
          optimistic_evidence: [{ artifact_id: artifact.artifact_id, low: '48.0.1', high: '48.1.0' }],
        },
      ],
      artifacts: [artifact],
      sync_jobs: [],
      runs: [],
      capabilities: [],
      auto_match_jobs: jobs,
    };

    await page.route('**/api/mc/versions**', route =>
      route.fulfill({
        json: {
          versions: [
            { id: '1.20.2', type: 'release', supported: true },
            { id: '1.19.4', type: 'release', supported: false },
          ],
          policy: { min_mc_version: '1.20', supported_schemes: ['1.20+', '26.x+'] },
          historical_count: 1,
        },
      }),
    );
    await page.route('**/api/bridge/artifacts?inventory=true', route =>
      route.fulfill({ json: { artifacts: deleted ? [] : [artifact] } }),
    );
    await page.route('**/api/bridge/artifacts/forge-file', route => {
      assert.equal(route.request().method(), 'DELETE');
      deleted = true;
      catalog.targets[0].verified_artifact_ids = [];
      catalog.targets[1].optimistic_artifact_ids = [];
      catalog.targets[1].optimistic_evidence = [];
      return route.fulfill({ json: { removed: true } });
    });

    const api = '**/api/admin/bridge-validation';
    await page.route(api, route => route.fulfill({ json: catalog }));
    await page.route(api + '/activity', route =>
      route.fulfill({ json: { run: null, sync_jobs: [], auto_match_jobs: jobs } }),
    );
    await page.route(api + '/artifacts/forge-file/targets', route =>
      route.fulfill({
        json: {
          artifact_id: artifact.artifact_id,
          targets: [
            { ...target, verification_kind: 'direct' },
            {
              ...line,
              loader_version: '48.0.9',
              verification_kind: 'optimistic',
              optimistic_bounds: { low: '48.0.1', high: '48.1.0' },
            },
          ],
        },
      }),
    );
    await page.route(api + '/auto-match', route => {
      const req = route.request();
      assert.equal(req.headers()['x-mcs-request'], '1');
      const body = req.postDataJSON();
      writes.push(body);
      const job = {
        id: 'job-' + writes.length,
        scope: body.scope ?? 'line',
        mc_version: body.mc_version ?? null,
        loader: body.loader ?? null,
        loader_version: body.loader_version ?? null,
        stop_on_unmatched: body.stop_on_unmatched,
        optimistic_minor_match: body.optimistic_minor_match ?? true,
        optimistic_matched: 2,
        status: 'running',
        total: 4,
        processed: 1,
        matched: 1,
        skipped: 0,
        current_mc_version: '1.20.2',
        current_loader: 'forge',
        current_target: target.loader_version,
        current_run_id: null,
        summary: '',
        effective_options: {
          optimistic_minor_match: body.optimistic_minor_match ?? true,
          stop_on_unmatched: body.stop_on_unmatched ?? true,
          reverify_optimistic: body.reverify_optimistic ?? false,
          sync_catalog_first: body.sync_catalog_first ?? false,
          max_candidates: body.max_candidates ?? 2,
          seed_cleanup_policy: body.seed_cleanup_policy ?? 'after_target',
        },
      };
      jobs.unshift(job);
      return route.fulfill({ status: 202, json: job });
    });
    await page.route(api + '/auto-match/job-*', route => {
      const url = new URL(route.request().url());
      if (url.pathname.endsWith('/cancel')) {
        return route.continue();
      }
      const start = Number(url.searchParams.get('offset'));
      const limit = Number(url.searchParams.get('limit'));
      return route.fulfill({
        json: {
          job: jobs.find(j => url.pathname.endsWith(j.id)),
          runs: runs.slice(start, start + limit),
          total_runs: runs.length,
        },
      });
    });

    await page.goto(new URL('/test/compatibility-browser/fixture.html', harness.baseUrl).href);

    // 1. Switch to Bridge Files tab, open ArtifactTargetsDialog -> shows direct & optimistic
    await page.getByRole('tab', { name: /Bridge 文件/ }).click();
    await page.getByRole('button', { name: '查看 forge-file 的已验证版本' }).click();
    const targetsDialog = page.getByRole('dialog', { name: '已验证的兼容目标' });
    await targetsDialog.getByText('MC 1.20.2 · Forge 48.1.0').waitFor();
    await targetsDialog.getByText('MC 1.20.2 · Forge 48.0.9').waitFor();
    await targetsDialog.getByText('48.0.1 ↔ 48.1.0').waitFor();
    await page.keyboard.press('Escape');

    // 2. Back to Compatibility Catalog -> launch full-MC auto-match with optimistic default ON
    await page.getByRole('tab', { name: /兼容性目录/ }).click();
    await page.getByRole('button', { name: '全量自动匹配' }).click();
    const configDialog = page.getByRole('dialog', { name: '自动匹配 Bridge' });
    const optSwitch = configDialog.getByRole('switch', { name: '小版本乐观匹配' });
    assert.equal(await optSwitch.getAttribute('aria-checked'), 'true');
    await configDialog.getByLabel('测试实例清理策略').selectOption('after_job');
    await configDialog.getByRole('button', { name: '开始匹配' }).click();
    await configDialog.waitFor({ state: 'hidden' });

    assert.equal(writes[0].scope, 'all');
    assert.equal(writes[0].optimistic_minor_match, true);
    assert.equal(writes[0].seed_cleanup_policy, 'after_job');

    // Job appears in AutoMatchPanel with optimistic count
    const tasks = page.getByRole('region', { name: '自动匹配任务' });
    await tasks.getByText('全部受支持 MC (≥ 1.20)').waitFor();
    await tasks.getByText('乐观 2').waitFor();

    // Cancel via WorkspaceDialog (dismiss once, then accept)
    let cancels = 0;
    await page.route(api + '/auto-match/job-1/cancel', route => {
      assert.equal(route.request().method(), 'POST');
      assert.equal(route.request().headers()['x-mcs-request'], '1');
      cancels += 1;
      jobs[0].status = 'cancelling';
      return route.fulfill({ json: jobs[0] });
    });

    await tasks.getByRole('button', { name: '取消任务 job-1' }).click();
    const cancelDialog = page.getByRole('dialog', { name: '确认取消自动匹配任务？' });
    await cancelDialog.getByRole('button', { name: '返回' }).click();
    assert.equal(cancels, 0);

    await tasks.getByRole('button', { name: '取消任务 job-1' }).click();
    await page.getByRole('dialog', { name: '确认取消自动匹配任务？' }).getByRole('button', { name: '确认取消任务' }).click();
    assert.equal(cancels, 1);
    jobs[0].status = 'cancelled';

    // Open attempt details & paginate using listbox options
    await tasks.getByRole('button', { name: '查看任务 job-1 的详情与日志' }).click();
    const detail = page.getByRole('dialog', { name: '自动匹配任务详情' });
    await detail.getByText('attempt output 0', { exact: true }).waitFor();
    await detail.getByRole('listbox', { name: '选择尝试与日志' }).getByRole('option').nth(1).click();
    await detail.getByText('attempt output 1', { exact: true }).waitFor();
    await detail.getByRole('button', { name: '下一页' }).click();
    await detail.getByText('attempt output 8', { exact: true }).waitFor();
    assert.ok(await detail.getByRole('button', { name: '下一页' }).isDisabled());
    await page.keyboard.press('Escape');

    // Delete artifact in Bridge Files tab
    await page.getByRole('tab', { name: /Bridge 文件/ }).click();
    await page.getByRole('button', { name: '删除 forge-file' }).click();
    await page.getByRole('button', { name: '确认删除' }).click();
    await page.getByTestId('bridge-files-empty').waitFor();

    assert.deepEqual(session.pageErrors, []);
  } finally {
    await session.close();
  }
});
