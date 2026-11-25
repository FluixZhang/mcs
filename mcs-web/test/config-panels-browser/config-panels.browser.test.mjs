import test from 'node:test';
import assert from 'node:assert/strict';
import { startHarness } from '../file-manager-browser/harness.mjs';

let harness;
test.before(async () => { harness = await startHarness(); });
test.after(async () => { await harness?.close(); });

async function openPanels({ state = 'STOPPED', viewport } = {}) {
  const session = await harness.openSession({ viewport });
  const requests = [];
  let view = {
    revision: 'fixture-revision', java_path: '/fixture/java/bin/java', xms: '1G', xmx: '2G',
    editable: state === 'STOPPED', has_argfile: false, warnings: [],
    rows: [
      { index: 0, value: '-XX:+UseG1GC', kind: 'jvm_flag', editable: true, source: 'user', file: null, line: null, lock_reason: null },
      { index: 1, value: '-jar', kind: 'managed', editable: false, source: 'platform_managed', file: null, line: null, lock_reason: '平台托管' },
      { index: 2, value: 'server.jar', kind: 'managed', editable: false, source: 'platform_managed', file: null, line: null, lock_reason: '平台托管' },
    ],
  };
  await session.page.route('**/api/**', async route => {
    const request = route.request();
    const url = new URL(request.url());
    const body = request.postDataJSON();
    requests.push({ path: url.pathname, method: request.method(), body });
    let json;
    if (url.pathname.endsWith('/properties')) {
      json = { instance_id: 'test-instance', mc_version: '1.20.1', widget_support: { supported: true, reason: '' }, file: { exists: true, size: 1741, modified_ms: 1700000000000 }, entries: [{ key: 'motd', label: '服务器简介', description: 'Server list description', value: 'Fixture' }], unknown_keys: [] };
    } else if (url.pathname.endsWith('/java-runtime')) {
      json = { actual_major: 17, recommended_major: 17, source: 'mojang', warnings: [] };
    } else if (url.pathname.endsWith('/launch-parameters')) {
      if (request.method() === 'PUT') {
        view = { ...view, revision: 'saved-revision', xms: body.xms, xmx: body.xmx, rows: [
          ...body.flags.map((value, index) => ({ index, value, kind: 'jvm_flag', editable: true, source: 'user', file: null, line: null, lock_reason: null })),
          ...view.rows.filter(row => row.kind !== 'jvm_flag'),
        ] };
      }
      json = view;
    } else {
      await route.fulfill({ status: 404, contentType: 'application/json', body: JSON.stringify({ message: 'Unmocked fixture request' }) });
      return;
    }
    await route.fulfill({ contentType: 'application/json', body: JSON.stringify(json) });
  });
  await session.page.goto(new URL(`/test/config-panels-browser/fixture.html?state=${state}`, harness.baseUrl).href);
  await session.page.getByRole('table', { name: 'JVM 调优参数', exact: true }).waitFor();
  await session.page.getByText('该版本没有标记为常用的配置项，请在「全部配置」中查看。').waitFor();
  return { ...session, requests };
}

test('service header groups the view switcher with refresh; JVM refresh is icon-only', async () => {
  const session = await openPanels();
  try {
    const { page } = session;
    const header = page.getByTestId('service-config-panel').locator('.mc-section-header');
    assert.equal(await header.getByRole('heading').innerText(), '服务配置');
    assert.doesNotMatch(await header.innerText(), /server\.properties|MC 版本|KB|修改于|1\.20\.1/);
    const tabs = header.getByRole('tablist');
    assert.deepEqual(await tabs.getByRole('tab').allTextContents(), ['常用配置', '全部配置', '原始文件']);
    await tabs.getByRole('tab', { name: '全部配置' }).click();
    assert.equal(await tabs.getByRole('tab', { selected: true }).innerText(), '全部配置');
    const description = page.getByText('Server list description', { exact: true });
    await description.scrollIntoViewIfNeeded();
    const rect = await description.evaluate(el => {
      const range = document.createRange();
      range.selectNodeContents(el);
      const { x, y, width, height } = range.getBoundingClientRect();
      return { x, y: y + height / 2, width };
    });
    await page.mouse.move(rect.x, rect.y);
    await page.mouse.down();
    await page.mouse.move(rect.x + rect.width, rect.y, { steps: 8 });
    await page.mouse.up();
    assert.equal(await page.evaluate(() => window.getSelection()?.toString()), 'Server list description');
    const serviceRefresh = header.getByRole('button', { name: '刷新', exact: true });
    assert.ok(await serviceRefresh.evaluate(el => el.classList.contains('ui-btn')));
    assert.equal(await serviceRefresh.evaluate(el => el.getBoundingClientRect().height), 32);
    const jvmRefresh = page.getByRole('button', { name: '刷新 JVM 启动参数', exact: true });
    assert.equal((await jvmRefresh.innerText()).trim(), '');
    assert.equal(await jvmRefresh.locator('svg').count(), 1);
    const loaded = session.requests.filter(r => r.path.endsWith('/launch-parameters')).length;
    await jvmRefresh.click();
    await page.waitForFunction(() => !document.querySelector('[aria-label="刷新 JVM 启动参数"]').disabled);
    assert.ok(session.requests.filter(r => r.path.endsWith('/launch-parameters')).length > loaded);
    assert.deepEqual(session.pageErrors, []);
  } finally { await session.close(); }
});

test('JVM tables retain editing, source attribution, red trash controls and save payload', async () => {
  const session = await openPanels();
  try {
    const { page } = session;
    const flags = page.getByRole('table', { name: 'JVM 调优参数', exact: true });
    const preview = page.getByRole('table', { name: '启动参数预览', exact: true });
    assert.deepEqual(await flags.locator('th').allTextContents(), ['参数', '来源', '操作']);
    assert.deepEqual(await preview.locator('th').allTextContents(), ['参数', '来源']);
    assert.equal(await preview.locator('tbody tr').count(), 2);
    await page.getByRole('textbox', { name: 'JVM 参数 1', exact: true }).fill('-XX:+UseParallelGC');
    assert.match(await flags.innerText(), /用户修改（待保存）/);
    await page.getByRole('button', { name: '添加参数' }).click();
    await page.getByRole('textbox', { name: 'JVM 参数 2', exact: true }).fill('-XX:+AlwaysPreTouch');
    const remove = page.getByRole('button', { name: '删除参数 1', exact: true });
    assert.ok(await remove.evaluate(el => el.classList.contains('ui-btn-danger') && el.classList.contains('ui-btn-icon')));
    assert.deepEqual(await remove.evaluate(el => ({ height: el.getBoundingClientRect().height, width: el.getBoundingClientRect().width, background: getComputedStyle(el).backgroundColor })), { height: 32, width: 32, background: 'rgb(140, 50, 50)' });
    assert.equal(await remove.locator('svg').count(), 1);
    assert.equal((await remove.innerText()).trim(), '');
    await remove.click();
    assert.equal(await flags.locator('tbody tr').count(), 1);
    await page.getByRole('button', { name: '校验并保存', exact: true }).click();
    await page.getByRole('status').filter({ hasText: '已校验并保存' }).waitFor();
    const saved = session.requests.find(r => r.method === 'PUT');
    assert.deepEqual(saved.body.flags, ['-XX:+AlwaysPreTouch']);
    assert.equal(saved.body.revision, 'fixture-revision');
    assert.equal(session.requests.filter(r => /start|stop/.test(r.path)).length, 0);
    assert.deepEqual(session.pageErrors, []);
  } finally { await session.close(); }
});

test('running JVM rows stay read-only and narrow viewport contains table overflow', async () => {
  const session = await openPanels({ state: 'RUNNING', viewport: { width: 390, height: 844 } });
  try {
    const { page } = session;
    assert.equal(await page.getByRole('textbox', { name: 'JVM 参数 1', exact: true }).isDisabled(), true);
    assert.equal(await page.getByRole('button', { name: '删除参数 1', exact: true }).isDisabled(), true);
    assert.equal(await page.getByRole('button', { name: '添加参数' }).isDisabled(), true);
    assert.equal(await page.getByRole('button', { name: '校验并保存', exact: true }).isDisabled(), true);
    assert.ok(await page.getByRole('table', { name: 'JVM 调优参数', exact: true }).evaluate(table => {
      const wrapper = table.parentElement;
      return getComputedStyle(wrapper).overflowX === 'auto' && wrapper.scrollWidth > wrapper.clientWidth;
    }));
    assert.deepEqual(session.pageErrors, []);
  } finally { await session.close(); }
});
