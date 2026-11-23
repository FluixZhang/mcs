import test from 'node:test';
import assert from 'node:assert/strict';
import { startHarness } from '../file-manager-browser/harness.mjs';

let harness;
test.before(async () => { harness = await startHarness(); });
test.after(async () => { await harness?.close(); });

async function openPages(viewport = { width: 1280, height: 1000 }) {
  const session = await harness.openSession({ viewport });
  const requests = [];
  let settings = { enabled: true, time: '01:00', delay_seconds: 30, delay_options: [10, 30, 60, 300, 600], timezone: 'Asia/Shanghai' };
  await session.page.route('**/api/**', async route => {
    const req = route.request(), path = new URL(req.url()).pathname;
    requests.push({ path, method: req.method(), body: req.postDataJSON() });
    let json;
    if (path.endsWith('/restart-settings')) {
      if (req.method() === 'PUT') settings = { ...settings, ...req.postDataJSON() };
      json = settings;
    } else if (path.endsWith('/world/status')) {
      json = { instance_state: 'stopped', runtime_evidence: 'none', installed: false, data_ready: false, dimensions: [] };
    } else if (path.endsWith('/backups/settings')) {
      json = { enabled: false, interval_minutes: 180, max_storage_gb: 10, max_count: 5 };
    } else if (path.endsWith('/backups')) {
      json = { items: [], total_bytes: 0 };
    } else if (path.endsWith('/operations')) {
      json = { items: [] };
    } else if (path.endsWith('/files')) {
      json = { entries: [] };
    } else {
      return route.fulfill({ status: 404, json: { message: 'Unmocked fixture request' } });
    }
    await route.fulfill({ json });
  });
  await session.page.goto(new URL('/test/management-pages-browser/fixture.html', harness.baseUrl).href);
  await session.page.getByRole('textbox', { name: '倒计时开始时间' }).waitFor();
  await session.page.getByText('暂无备份', { exact: true }).waitFor();
  await session.page.getByText('暂无世界存档', { exact: true }).waitFor();
  return { ...session, requests };
}

test('management headers share height, dark background, border and left title/right actions', async () => {
  const session = await openPages();
  try {
    const headers = await session.page.locator('.ui-page-header').evaluateAll(elements => elements.map(el => {
      const style = getComputedStyle(el), title = el.querySelector('.ui-panel-title');
      return { height: el.getBoundingClientRect().height, background: style.backgroundColor,
        border: style.borderBottomWidth, title: title.textContent.trim(), icon: !!title.querySelector('svg'),
        titleRight: title.getBoundingClientRect().right, actionLeft: el.lastElementChild.getBoundingClientRect().left };
    }));
    assert.deepEqual(headers.map(h => h.title), ['世界管理', '备份管理', '每日重启']);
    for (const header of headers) {
      assert.equal(header.height, 50);
      assert.equal(header.background, headers[0].background);
      assert.notEqual(header.background, 'rgba(0, 0, 0, 0)');
      assert.equal(header.border, '2px');
      assert.ok(header.icon);
      assert.ok(header.actionLeft > header.titleRight);
    }
    const widths = await session.page.locator('.restart-settings-panel').evaluate(el => ({
      panel: el.getBoundingClientRect().width, available: el.parentElement.clientWidth - 32,
      form: el.querySelector('form').getBoundingClientRect().width,
    }));
    assert.equal(widths.panel, widths.available);
    assert.ok(widths.form <= 832 && widths.form < widths.panel);
    const refreshed = session.page.waitForResponse(response => new URL(response.url()).pathname.endsWith('/world/status'));
    await session.page.getByRole('button', { name: '刷新世界和地图', exact: true }).click();
    assert.equal((await refreshed).status(), 200);
    assert.deepEqual(session.pageErrors, []);
  } finally { await session.close(); }
});

test('header save preserves time validation, normalization, countdown and disabled schedule', async () => {
  const session = await openPages();
  try {
    const page = session.page, save = page.getByRole('button', { name: '保存设置', exact: true });
    const time = page.getByRole('textbox', { name: '倒计时开始时间' });
    assert.ok(await save.isDisabled());
    await time.fill('25:00');
    assert.ok(await save.isDisabled());
    await page.getByText('请输入 00:00–23:59 的有效时间').waitFor();
    await time.fill('2'); await time.blur();
    assert.equal(await time.inputValue(), '02:00');
    await page.getByText('5 分钟', { exact: true }).click();
    await save.click(); await page.getByText('已保存', { exact: true }).waitFor();
    assert.deepEqual(session.requests.filter(r => r.method === 'PUT').map(r => r.body), [{ enabled: true, time: '02:00', delay_seconds: 300 }]);
    await page.getByText('启用每日重启', { exact: true }).click();
    assert.equal(await time.count(), 0);
    await save.click(); await page.getByText('已保存', { exact: true }).waitFor();
    assert.deepEqual(session.requests.filter(r => r.method === 'PUT').at(-1).body, { enabled: false, time: '02:00', delay_seconds: 300 });
    assert.deepEqual(session.pageErrors, []);
  } finally { await session.close(); }
});

test('narrow management pages wrap actions and schedule without horizontal overflow', async () => {
  const session = await openPages({ width: 390, height: 844 });
  try {
    const page = session.page;
    assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
    const grid = await page.locator('.restart-settings-schedule').evaluate(el => ({
      first: el.children[0].getBoundingClientRect().bottom, second: el.children[1].getBoundingClientRect().top,
    }));
    assert.ok(grid.second > grid.first);
    for (const name of ['刷新世界和地图', '创建备份', '保存设置']) {
      const box = await page.getByRole('button', { name, exact: true }).boundingBox();
      assert.ok(box.x >= 0 && box.x + box.width <= 390);
    }
    assert.deepEqual(session.pageErrors, []);
  } finally { await session.close(); }
});
