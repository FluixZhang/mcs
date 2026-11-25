import test from 'node:test';
import assert from 'node:assert/strict';
import { startHarness } from '../file-manager-browser/harness.mjs';

test('active logs follow their run; history stays scoped and selection survives refresh', async t => {
  const harness = await startHarness(); t.after(() => harness.close());
  const session = await harness.openSession();
  try {
    const { page } = session;
    await page.goto(new URL('/test/bridge-run-panel-browser/fixture.html', harness.baseUrl).href);
    await page.waitForFunction(() => typeof window.updatePanel === 'function');
    const base = { mc_version: '1.20.4', loader: 'neoforge', loader_version: '20.4.0', file: 'bridge.jar', artifact_id: 'artifact', status: 'completed', summary: '', checks: [] };
    const active = { ...base, mc_version: '1.21', id: 'live', status: 'running', phase: 'probing', log_tail: 'live tail' };
    const old = { ...base, id: 'old', status: 'failed', stage_logs: [{ phase: 'launching', lines: ['older stage'] }], exit_code: 0, elapsed_ms: 251,
      checks: [{ capability: 'hello', revision: 1, status: 'failed', detail: 'no response' },
        { capability: 'players.list', revision: 1, status: 'skipped', detail: 'unsupported protocol' }] };
    const runs = [active, { ...base, id: 'recent' }, old];
    const update = (runs, mcVersion = base.mc_version, autoRunIds = []) => page.evaluate(props => window.updatePanel(props), {
      runs, mcVersion, autoRunIds, capabilities: [{ id: 'hello', label: 'Hello', revision: 2 }, { id: 'players.list', label: '在线玩家信息', revision: 1 }],
    });
    await update(runs);
    const live = page.getByRole('article', { name: '运行 live' });
    await live.getByText('live tail').waitFor();
    await live.getByText('阶段：检查 Bridge 能力').waitFor();
    const history = page.getByRole('region', { name: '历史执行' });
    const started = await page.evaluate(() => new Date(2026, 3, 1, 0, 4, 5).getTime());
    await update([{ ...active, mc_version: base.mc_version, status: 'failed', stage_logs: [
      { phase: 'launching', started_at_ms: null, lines: [] },
      { phase: 'probing', started_at_ms: started, lines: ['failure detail'] },
    ] }, ...runs.slice(1)]);
    await history.getByRole('heading', { name: /检查 Bridge 能力.*00:04:05/ }).waitFor();
    await history.getByRole('heading', { name: '启动临时服务端', exact: true }).waitFor();
    await history.getByText('failure detail').waitFor();
    await update(runs);
    await history.getByRole('combobox').selectOption('old');
    await history.getByText('退出码：0').waitFor();
    await history.getByText('older stage').waitFor();
    await history.getByRole('heading', { name: '启动临时服务端', exact: true }).waitFor();
    await history.getByText(/0 \/ 2 项通过 · 1 项失败 · 2 项未检查/).waitFor();
    await history.getByText('能力检查明细').click();
    await history.getByText(/Hello（修订 2）· 未检查/).waitFor();
    await history.getByText(/在线玩家信息（修订 1） · 未检查：unsupported protocol/).waitFor();
    await update([{ ...base, id: 'new' }, { ...active, log_tail: 'updated tail' }, ...runs.slice(1)]);
    await live.getByText('updated tail').waitFor();
    assert.equal(await history.getByRole('combobox').inputValue(), 'old');
    const lines = Array.from({ length: 120 }, (_, i) => `输出 ${i}`);
    const updateStage = lines => update([{ ...active, stage_logs: [{ phase: 'probing', lines }] }, ...runs.slice(1)]);
    await updateStage(lines);
    const viewport = live.getByRole('region', { name: 'live 运行日志' });
    const atEnd = el => Math.abs(el.scrollHeight - el.clientHeight - el.scrollTop) < 2;
    assert.ok(await viewport.evaluate(atEnd));
    await viewport.evaluate(el => { el.scrollTop = 0; });
    await live.getByRole('checkbox', { name: '跟随最新日志', checked: false }).waitFor();
    await updateStage([...lines, '下一行']);
    assert.equal(await viewport.evaluate(el => el.scrollTop), 0);
    await live.getByRole('checkbox', { name: '跟随最新日志' }).check();
    assert.ok(await viewport.evaluate(atEnd));
    await update(runs, active.mc_version);
    await history.getByText('此 MC 版本暂无历史执行。').waitFor();
    await live.getByText('live tail').waitFor();
    const cancel = page.getByRole('button', { name: '取消验证 live' });
    await update(runs, base.mc_version, ['live']); assert.equal(await cancel.count(), 0);
    await update([{ ...active, phase: 'publishing' }]); assert.equal(await cancel.count(), 0);
    await update(runs);
    await page.route('**/api/admin/bridge-validation/runs/live/cancel', route => {
      assert.equal(route.request().method(), 'POST'); assert.equal(route.request().headers()['x-mcs-request'], '1');
      return route.fulfill({ json: { ...active, status: 'cancelling' } });
    });
    page.once('dialog', dialog => dialog.accept()); await cancel.click(); assert.ok(await cancel.isDisabled());
    await update([{ ...active, status: 'cancelling' }]); await live.getByText(/· 正在取消$/).waitFor();
    assert.equal(await cancel.count(), 0);
    await update([], '');
    await page.getByText('当前没有活动验证实例。').waitFor();
    await history.getByText('选择 MC 版本以查看历史执行。').waitFor();
    assert.deepEqual(session.pageErrors, []);
  } finally { await session.close(); }
});
