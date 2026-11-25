import test from 'node:test';
import assert from 'node:assert/strict';
import { startHarness } from '../file-manager-browser/harness.mjs';

const line = { mc_version: '1.20.2', loader: 'forge' };
const target = { ...line, loader_version: '48.1.0' };
const artifact = { artifact_id: 'forge-file', file: 'forge.jar', loader: 'forge', mc_versions: ['1.21'], loader_versions: [] };

test('merged inventory shows authoritative reverse associations; version and folder matches submit once and reopen persisted logs', async t => {
  const harness = await startHarness(); t.after(() => harness.close());
  const session = await harness.openSession({ viewport: { width: 390, height: 844 } });
  try {
    const { page } = session;
    const writes = [], jobs = []; let deleted = false;
    const runs = Array.from({ length: 9 }, (_, i) => ({ ...target, ...artifact, id: 'attempt-' + i, file: i ? 'candidate-two.jar' : artifact.file,
      checks: [], summary: '', status: 'failed', stage_logs: [{ phase: 'launching', lines: ['attempt output ' + i] }] }));
    const catalog = { targets: [{ ...target, available: true, verified_artifact_ids: [artifact.artifact_id] }], artifacts: [artifact], sync_jobs: [], runs: [], capabilities: [], auto_match_jobs: jobs };
    await page.route('**/api/mc/versions', route => route.fulfill({ json: ['1.19.4','1.20','1.20.1','1.20.2'].map(id => ({ id, type: 'release' })) }));
    await page.route('**/api/bridge/artifacts?inventory=true', route => route.fulfill({ json: { artifacts: deleted ? [] : [artifact] } }));
    await page.route('**/api/bridge/artifacts/forge-file', route => {
      assert.equal(route.request().method(), 'DELETE'); deleted = true; catalog.targets[0].verified_artifact_ids = [];
      return route.fulfill({ json: { removed: true } });
    });
    const api = '**/api/admin/bridge-validation';
    await page.route(api, route => route.fulfill({ json: catalog }));
    await page.route(api + '/activity', route => route.fulfill({ json: { run: null, sync_jobs: [], auto_match_jobs: jobs } }));
    await page.route(api + '/artifacts/forge-file/targets', route => route.fulfill({ json: { artifact_id: artifact.artifact_id, targets: [target] } }));
    await page.route(api + '/auto-match', route => {
      const req = route.request(); assert.equal(req.headers()['x-mcs-request'], '1');
      const body = req.postDataJSON(); writes.push(body);
      const job = { ...line, stop_on_unmatched: body.stop_on_unmatched, id: 'job-' + writes.length, status: 'running', total: 1, processed: 0, matched: 0, skipped: 0, loader_version: body.loader_version ?? null, current_target: target.loader_version, current_run_id: null, summary: '' };
      jobs.unshift(job); return route.fulfill({ status: 202, json: job });
    });
    await page.route(api + '/auto-match/job-*', route => {
      const url = new URL(route.request().url()); const start = Number(url.searchParams.get('offset')), limit = Number(url.searchParams.get('limit'));
      return route.fulfill({ json: { job: jobs.find(j => url.pathname.endsWith(j.id)), runs: runs.slice(start,start+limit), total_runs: runs.length } });
    });
    await page.goto(new URL('/test/compatibility-browser/fixture.html', harness.baseUrl).href);
    await page.getByRole('button', { name: '查看 forge-file 的已验证版本' }).click();
    await page.getByRole('dialog').getByText('MC 1.20.2 · Forge 48.1.0').waitFor(); await page.keyboard.press('Escape');
    assert.deepEqual(await page.getByLabel('MC 版本').locator('option').allTextContents(), ['1.20.2', '1.20.1', '1.20', '1.19.4']);
    await page.getByRole('button', { name: 'Forge', exact: true }).click();
    const submit = async (name, policy) => {
      await page.getByRole('button', { name }).click();
      await page.getByRole('menuitem', { name: '自动匹配 Bridge' }).click();
      const confirm = page.getByRole('dialog', { name: '自动匹配 Bridge' });
      const toggle = confirm.getByRole('checkbox', { name: /遇到未匹配版本时停止/ });
      if (policy === undefined) assert.equal(await toggle.count(), 0);
      else { assert.ok(await toggle.isChecked()); if (!policy) await toggle.uncheck(); }
      await confirm.getByText('eula=true').waitFor(); await confirm.getByRole('button', { name: '开始匹配' }).click();
      await confirm.waitFor({ state: 'hidden' });
    };
    await page.getByRole('button', { name: '48.1.0 · 已匹配 1 个工件', exact: true }).waitFor();
    await submit(/^48\.1\.0 .*操作/); assert.deepEqual(writes, [target]);
    const tasks = page.getByRole('region', { name: '自动匹配任务' });
    await tasks.getByText('当前版本：48.1.0').waitFor();
    jobs[0] = { ...jobs[0], status: 'completed', processed: 1, current_target: null, summary: '未找到完全兼容工件' };
    await tasks.getByText('未找到完全兼容工件').waitFor();
    await submit(/^Forge 操作/, true); assert.deepEqual(writes[1], { ...line, stop_on_unmatched: true });
    Object.assign(jobs[0], { status: 'stopped', current_target: null, stop_reason: 'unmatched', stopped_version: '48.0.9' });
    await tasks.getByText('停止原因：未匹配').waitFor(); await tasks.getByText('停止版本：48.0.9').waitFor();
    await submit(/^Forge 操作/, false); assert.deepEqual(writes[2], { ...line, stop_on_unmatched: false });
    await tasks.getByText('遇到未匹配版本：继续匹配').waitFor();
    const cancel = tasks.getByRole('button', { name: '取消任务 job-3', exact: true });
    assert.equal(await tasks.getByRole('button', { name: '取消任务 job-1' }).count(), 0);
    let cancels = 0;
    await page.route(api + '/auto-match/job-3/cancel', route => {
      assert.equal(route.request().method(), 'POST'); assert.equal(route.request().headers()['x-mcs-request'], '1');
      if (++cancels === 1) return route.fulfill({ status: 503, json: { message: 'temporarily unavailable' } });
      jobs[0].status = 'cancelling'; return route.fulfill({ json: jobs[0] });
    });
    page.once('dialog', d => d.dismiss()); await cancel.click(); assert.equal(cancels, 0);
    page.once('dialog', d => d.accept()); await cancel.click(); await tasks.getByRole('alert').getByText(/temporarily unavailable/).waitFor();
    page.once('dialog', d => d.accept()); await cancel.click(); await tasks.getByText(/· 正在取消$/).waitFor();
    jobs[0].status = 'cancelled'; await tasks.getByText(/· 已取消$/).waitFor(); assert.equal(cancels, 2);
    await page.reload(); await tasks.getByRole('button', { name: '查看任务 job-1 的详情与日志' }).click();
    const detail = page.getByRole('dialog', { name: '自动匹配任务详情' });
    await detail.getByText('attempt output 0', { exact: true }).waitFor();
    await detail.getByLabel('选择尝试与日志').selectOption('attempt-1'); await detail.getByText('attempt output 1', { exact: true }).waitFor();
    await detail.getByRole('button', { name: '下一页' }).click(); await detail.getByText('attempt output 8', { exact: true }).waitFor();
    assert.ok(await detail.getByRole('button', { name: '下一页' }).isDisabled()); await page.keyboard.press('Escape');
    await page.getByRole('button', { name: '删除 forge-file' }).click(); await page.getByRole('button', { name: '确认删除' }).click();
    await page.getByTestId('bridge-files-empty').waitFor();
    await page.getByRole('button', { name: 'Forge', exact: true }).click();
    await page.getByRole('button', { name: '48.1.0', exact: true }).waitFor();
    assert.deepEqual(session.pageErrors, []);
  } finally { await session.close(); }
});
