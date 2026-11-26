import test from 'node:test';
import assert from 'node:assert/strict';
import { startHarness } from '../file-manager-browser/harness.mjs';

test('active logs use app-consistent toolbar, phase tabs, follow toggle, listbox history, and WorkspaceDialog cancel', async t => {
  const harness = await startHarness();
  t.after(() => harness.close());
  const session = await harness.openSession();
  try {
    const { page } = session;
    await page.goto(new URL('/test/bridge-run-panel-browser/fixture.html', harness.baseUrl).href);
    await page.waitForFunction(() => typeof window.updatePanel === 'function');

    const base = {
      mc_version: '1.20.4',
      loader: 'neoforge',
      loader_version: '20.4.0',
      file: 'bridge.jar',
      artifact_id: 'artifact',
      status: 'completed',
      summary: '',
      checks: [],
    };
    const activeRun = {
      ...base,
      mc_version: '1.21',
      id: 'live',
      status: 'running',
      phase: 'probing',
      log_tail: '[INFO] live tail',
    };
    const oldRun = {
      ...base,
      id: 'old',
      status: 'failed',
      stage_logs: [{ phase: 'launching', lines: ['[ERROR] older stage failure'] }],
      exit_code: 0,
      elapsed_ms: 251,
      checks: [
        { capability: 'hello', revision: 1, status: 'failed', detail: 'no response' },
        { capability: 'players.list', revision: 1, status: 'skipped', detail: 'unsupported protocol' },
      ],
    };
    const runs = [activeRun, { ...base, id: 'recent' }, oldRun];
    const update = (nextRuns, mcVersion = base.mc_version, autoRunIds = []) =>
      page.evaluate(props => window.updatePanel(props), {
        runs: nextRuns,
        mcVersion,
        autoRunIds,
        capabilities: [
          { id: 'hello', label: 'Hello', revision: 2 },
          { id: 'players.list', label: '在线玩家信息', revision: 1 },
        ],
      });

    await update(runs);
    const live = page.getByRole('article', { name: '运行 live' });
    await live.getByText('[INFO] live tail').waitFor();
    await live.getByText('探测 Bridge 能力').waitFor();

    // History listbox selection survives refresh & shows stage logs + capability details
    const history = page.getByRole('region', { name: '历史执行' });
    await history.getByRole('option', { name: /失败/ }).click();
    await history.getByText('退出码 0').waitFor();
    await history.getByText('[ERROR] older stage failure').waitFor();
    await history.getByText('能力检查明细').click();
    await history.getByText(/Hello（修订 2）· 未检查/).waitFor();
    await history.getByText(/在线玩家信息（修订 1） · 未检查：unsupported protocol/).waitFor();

    // Scroll up pauses auto-follow button; clicking resumes follow
    const lines = Array.from({ length: 120 }, (_, i) => `[INFO] 输出 ${i}`);
    const updateStage = nextLines =>
      update([{ ...activeRun, stage_logs: [{ phase: 'probing', lines: nextLines }], log_tail: 'raw tail line' }, ...runs.slice(1)]);
    await updateStage(lines);

    const viewport = live.getByRole('region', { name: 'live 运行日志' });
    const atEnd = el => Math.abs(el.scrollHeight - el.clientHeight - el.scrollTop) < 4;
    assert.ok(await viewport.evaluate(atEnd));

    await viewport.evaluate(el => {
      el.scrollTop = 0;
    });
    const followBtn = live.getByRole('button', { name: '恢复跟随' });
    await followBtn.waitFor();
    assert.equal(await followBtn.getAttribute('aria-pressed'), 'false');

    await updateStage([...lines, '[INFO] 下一行']);
    assert.equal(await viewport.evaluate(el => el.scrollTop), 0);

    await followBtn.click();
    assert.ok(await viewport.evaluate(atEnd));

    // Switch to Raw log tab
    await live.getByRole('tab', { name: '原始服务端日志' }).click();
    await live.getByText('raw tail line').waitFor();

    // Cancel run via WorkspaceDialog (no browser dialog)
    const cancelBtn = page.getByRole('button', { name: '取消验证 live' });
    await update(runs, base.mc_version, ['live']);
    assert.equal(await cancelBtn.count(), 0);
    await update(runs);
    await page.route('**/api/admin/bridge-validation/runs/live/cancel', route => {
      assert.equal(route.request().method(), 'POST');
      assert.equal(route.request().headers()['x-mcs-request'], '1');
      return route.fulfill({ json: { ...activeRun, status: 'cancelling' } });
    });
    await cancelBtn.click();
    const cancelDialog = page.getByRole('dialog', { name: '确认取消验证运行？' });
    await cancelDialog.getByRole('button', { name: '确认取消验证', exact: true }).click();
    await cancelDialog.waitFor({ state: 'hidden' });

    await update([], '');
    await page.getByText('当前无活动验证运行。').waitFor();
    assert.deepEqual(session.pageErrors, []);
  } finally {
    await session.close();
  }
});
