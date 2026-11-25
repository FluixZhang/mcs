import test from 'node:test';
import assert from 'node:assert/strict';
import { startHarness } from '../file-manager-browser/harness.mjs';

const line = { loader: 'neoforge', mc_version: '1.20.4' };
const target = { ...line, loader_version: '20.4.237' };
const artifact = { loader: line.loader, mc_versions: [line.mc_version], loader_versions: ['>=20.4.200 <=20.4.250'], artifact_id: 'candidate', file: 'bridge.jar' };
const other = { ...artifact, loader_versions: ['20.4.250'], artifact_id: 'other', file: 'older.jar' };

test('switch MC roots without mixing targets; synchronize once and verify a file via context menu', async t => {
  const harness = await startHarness(); t.after(() => harness.close());
  const session = await harness.openSession({ viewport: { width: 390, height: 844 } });
  try {
    const { page } = session;
    const foreign = { ...target, mc_version: '1.20.2', loader_version: 'foreign-build', available: true };
    const catalog = { targets: [foreign], sync_jobs: [], artifacts: [other, artifact], runs: [], capabilities: [
      { id: 'handshake', label: '握手', revision: 1 }, { id: 'telemetry.tps', label: 'TPS 采样', revision: 2 },
    ] };
    const writes = [];
    let reject = true, catalogReads = 0, activityReads = 0;
    await page.route('**/api/mc/versions', route => route.fulfill({ json: [{ id: line.mc_version, type: 'release' }] }));
    await page.route('**/api/admin/bridge-validation**', async route => {
      const req = route.request();
      const path = new URL(req.url()).pathname.split('/').at(-1);
      if (path === 'activity') {
        activityReads++;
        const job = catalog.sync_jobs[0];
        if (job?.status === 'running') {
          if (activityReads === 1) job.lines[0] = { loader: 'forge', status: 'completed', count: 0 };
          else { job.status = 'completed'; catalog.targets.push({ ...target, available: true }); }
        }
        return route.fulfill({ json: { run: catalog.runs[0] ?? null, sync_jobs: catalog.sync_jobs } });
      }
      if (req.method() === 'GET') { catalogReads++; return route.fulfill({ json: catalog }); }
      writes.push([path, req.postDataJSON()]);
      if (path === 'sync') catalog.sync_jobs = [{ id: 'sync-1', mc_version: line.mc_version, status: 'running', lines: ['forge', 'fabric', 'neoforge'].map(loader => ({ loader, status: 'running' })) }];
      if (path === 'verify') {
        if (reject) { reject = false; return route.fulfill({ status: 409, json: { message: '实验环境忙' } }); }
        catalog.runs = [{ ...target, id: 'run-1', artifact_id: 'other', file: 'older.jar', status: 'partial', summary: '握手成功，遥测未验证', log_tail: '[INFO] probe complete', checks: [{ capability: 'handshake', revision: 1, status: 'passed', detail: '身份一致' }, { capability: 'telemetry.tps', revision: 1, status: 'passed', detail: '历史修订' }] }];
      }
      return route.fulfill({ status: 202, json: {} });
    });
    await page.goto(new URL('/test/compatibility-browser/fixture.html', harness.baseUrl).href);
    const select = page.getByLabel('MC 版本');
    const loader = page.getByRole('button', { name: 'NeoForge', exact: true });
    const tree = page.getByRole('list', { name: 'Bridge 验证目录' });
    await select.selectOption(foreign.mc_version);
    await loader.click();
    await tree.getByText('foreign-build').waitFor();
    await select.selectOption(line.mc_version);
    await loader.click();
    await tree.getByText('暂无加载器版本').waitFor();
    assert.equal(await tree.getByText('foreign-build').count(), 0);
    assert.equal(await tree.getByText(`MC ${foreign.mc_version}`).count(), 0);
    for (const name of ['Forge', 'Fabric']) await tree.getByRole('button', { name, exact: true }).waitFor();
    await page.getByRole('button', { name: '同步版本列表' }).click();
    const syncing = page.getByRole('button', { name: `正在同步 MC ${line.mc_version}…` });
    await syncing.waitFor();
    await select.selectOption(foreign.mc_version);
    assert.ok(await syncing.isDisabled());
    await select.selectOption(line.mc_version);
    await loader.click();
    const beforePoll = catalogReads;
    await page.getByText('Forge · 已完成 · 0 个版本', { exact: true }).waitFor();
    assert.equal(catalogReads, beforePoll, 'in-progress activity must not rescan inventory');
    const build = page.getByRole('button', { name: '20.4.237', exact: true });
    await build.waitFor(); assert.deepEqual(writes, [['sync', { mc_version: line.mc_version }]]);
    await build.click({ button: 'right' });
    await page.getByRole('menuitem', { name: '验证 Bridge 文件' }).click();
    const dialog = page.getByRole('dialog', { name: '验证 Bridge 文件' });
    await dialog.getByText('eula=true', { exact: true }).waitFor();
    assert.equal(await dialog.getByRole('checkbox').count(), 0);
    assert.ok(await dialog.getByRole('radio', { name: /推荐：清单范围/ }).isChecked());
    await dialog.getByRole('radio', { name: /备选/ }).check();
    await dialog.getByRole('button', { name: '开始验证' }).click();
    await dialog.getByRole('alert').filter({ hasText: '实验环境忙' }).waitFor();
    await dialog.getByRole('button', { name: '开始验证' }).click();
    await dialog.waitFor({ state: 'hidden' });
    assert.deepEqual(writes.slice(-1), [['verify', { ...target, artifact_id: 'other' }]]);
    const history = page.getByRole('region', { name: '历史执行', exact: true });
    await history.getByText(/能力目录：1 \/ 2 项通过/).waitFor();
    await history.getByText('能力检查明细').click();
    await history.getByText('握手（修订 1） · 通过：身份一致').waitFor();
    await history.getByText('TPS 采样（修订 2）· 未检查').waitFor();
    await history.getByText('[INFO] probe complete').waitFor();
    assert.equal(await history.getByText('原始服务端日志（末尾）').count(), 0, 'legacy tail is shown directly, never duplicated');
    catalog.targets.find(t => t.loader_version === target.loader_version).available = false; // A withdrawn build keeps its evidence, not its Verify action.
    catalog.targets.push({ ...target, available: true, loader: 'forge', loader_version: '49.2.0' }, { ...target, available: true, loader: 'fabric', loader_version: '0.16.0' });
    for (const { loader, loader_version } of catalog.targets.filter(t => ['forge','fabric'].includes(t.loader))) {
      catalog.artifacts.push({ ...artifact, loader, loader_versions: [loader_version], artifact_id: `${loader}-candidate`, file: `${loader}.jar` });
    }
    await page.getByRole('button', { name: '刷新目录' }).click();
    await page.getByRole('button', { name: '20.4.237 · 来源已撤回', exact: true }).waitFor();
    assert.equal(await page.getByRole('button', { name: /20\.4\.237.*操作：验证/ }).count(), 0);
    for (const [name, build] of [['Forge', '49.2.0'], ['Fabric', '0.16.0']]) {
      await page.getByRole('button', { name, exact: true }).click();
      await page.getByRole('button', { name: build, exact: true }).waitFor();
      await page.getByRole('button', { name: build, exact: true }).click({ button: 'right' });
      await page.getByRole('menuitem', { name: '验证 Bridge 文件' }).click();
      await dialog.getByText('eula=true', { exact: true }).waitFor();
      assert.equal(await dialog.getByRole('checkbox').count(), 0);
      assert.equal(await dialog.getByRole('radio').count(), 1);
      assert.ok(await dialog.getByRole('radio', { name: new RegExp(`${name.toLowerCase()}\\.jar`) }).isChecked());
      await dialog.getByRole('button', { name: '开始验证' }).click();
      await dialog.waitFor({ state: 'hidden' });
      assert.deepEqual(writes.at(-1), ['verify', { mc_version: line.mc_version, loader: name.toLowerCase(), loader_version: build, artifact_id: `${name.toLowerCase()}-candidate` }]);
    }
    await select.selectOption(foreign.mc_version);
    await loader.click();
    assert.equal(await page.getByText('older.jar', { exact: false }).count(), 0, 'run history must also follow the selected MC');
    await tree.getByText('foreign-build').waitFor();
    assert.deepEqual(session.pageErrors, []);
  } finally { await session.close(); }
});

test('sync cancellation waits for the current loader and does not start a match', async t => {
  const harness = await startHarness(); t.after(() => harness.close());
  const session = await harness.openSession(); t.after(() => session.close());
  const { page } = session;
  const job = { id: 'sync-2', mc_version: line.mc_version, status: 'running', lines: [{ loader: 'forge', status: 'running' }, { loader: 'fabric', status: 'pending' }] };
  const catalog = { targets: [], runs: [], artifacts: [], capabilities: [], sync_jobs: [job] };
  const api = '**/api/admin/bridge-validation'; const writes = [];
  await page.route('**/api/mc/versions', route => route.fulfill({ json: [{ id: line.mc_version, type: 'release' }] }));
  await page.route(api + '**', route => {
    const req = route.request();
    if (req.method() === 'POST') {
      writes.push(new URL(req.url()).pathname); assert.equal(req.headers()['x-mcs-request'], '1'); assert.equal(req.postData(), null);
      job.status = 'cancelling'; return route.fulfill({ json: job });
    }
    return route.fulfill({ json: req.url().endsWith('/activity') ? { run: null, sync_jobs: [job] } : catalog });
  });
  await page.goto(new URL('/test/compatibility-browser/fixture.html', harness.baseUrl).href);
  page.once('dialog', async dialog => { assert.match(dialog.message(), /30 秒/); await dialog.accept(); });
  const cancel = page.getByRole('button', { name: '取消同步 sync-2' }); await cancel.click();
  const stopping = page.getByRole('button', { name: `正在取消同步 MC ${line.mc_version}…` });
  await stopping.waitFor(); assert.ok(await stopping.isDisabled()); assert.equal(await cancel.count(), 0);
  job.status = 'cancelled'; job.lines[0].status = 'completed'; job.lines[1].status = 'cancelled';
  await page.getByText('同步任务 sync-2 · 已取消').waitFor(); await page.getByText('Fabric · 已取消').waitFor();
  assert.ok(await page.getByRole('button', { name: '同步版本列表' }).isEnabled());
  assert.deepEqual(writes, ['/api/admin/bridge-validation/sync/sync-2/cancel']); assert.deepEqual(session.pageErrors, []);
});

test('offline official list falls back to history; idle probe discovers external run, then tails it without re-reading inventory', async t => {
  const harness = await startHarness(); t.after(() => harness.close());
  const session = await harness.openSession();
  try {
    const { page } = session;
    const base = { ...target, id: 'archived', status: 'failed', stage_logs: [{ phase: 'launching', lines: ['archived output'] }], file: 'old.jar', artifact_id: 'old', summary: '', checks: [] };
    const catalog = { targets: [], artifacts: [{ ...artifact, mc_versions: ['1.17.1', '>=1.18'] }], capabilities: [], sync_jobs: [], runs: [base] };
    let latest = base, reads = 0;
    await page.route('**/api/mc/versions', route => route.fulfill({ status: 503, json: {} }));
    await page.route('**/api/admin/bridge-validation', route => { reads++; return route.fulfill({ json: catalog }); });
    await page.route('**/api/admin/bridge-validation/activity', route => route.fulfill({ json: { run: latest, sync_jobs: [] } }));
    await page.goto(new URL('/test/compatibility-browser/fixture.html', harness.baseUrl).href);
    await page.getByText(/仅显示本地目录中的版本/).waitFor();
    await page.getByRole('button', { name: `MC ${line.mc_version}`, exact: true }).waitFor();
    assert.deepEqual(await page.getByLabel('MC 版本').locator('option').allTextContents(), [line.mc_version, '1.17.1']);
    latest = { ...base, mc_version: '1.21.1', id: 'external', status: 'running', phase: 'preparing_exact_seed', stage_logs: [{ phase: 'preparing_exact_seed', lines: ['starting'] }], log_tail: '[stdout] JVM starting' };
    catalog.runs.unshift(latest);
    const live = page.getByRole('region', { name: '活动验证实例', exact: true });
    await live.getByText('starting', { exact: true }).waitFor({ timeout: 18000 });
    assert.equal(await page.getByLabel('MC 版本').inputValue(), line.mc_version);
    assert.equal(reads, 2);
    const rawLabel = '原始服务端日志（末尾）';
    assert.equal(await live.getByText('[stdout] JVM starting').count(), 0);
    await live.getByText(rawLabel).click();
    await live.getByText('[stdout] JVM starting').waitFor();
    await live.getByRole('heading', { name: '准备指定版本的服务端' }).waitFor();
    latest = { ...latest, phase: 'probing', log_tail: '[stderr] server error', stage_logs: [...latest.stage_logs, { phase: 'probing', lines: ['hello from external'] }] };
    await live.getByText('hello from external', { exact: true }).waitFor();
    await live.getByText('[stderr] server error').waitFor();
    assert.equal(reads, 2);
    latest = { ...latest, status: 'failed', phase: 'failed', stage_logs: [...latest.stage_logs, { phase: 'stopping', lines: ['final output'] }] };
    catalog.runs[0] = latest;
    await live.getByText('当前没有活动验证实例。').waitFor();
    await page.getByLabel('MC 版本').selectOption(latest.mc_version);
    const history = page.getByRole('region', { name: '历史执行', exact: true });
    await history.getByText('final output').waitFor();
    await history.getByText(rawLabel).click();
    await history.getByText('[stderr] server error').waitFor();
    await history.getByText('starting').waitFor();
    await page.getByLabel('MC 版本').selectOption(base.mc_version);
    await history.getByText('archived output').waitFor();
    assert.deepEqual(session.pageErrors, []);
  } finally { await session.close(); }
});
