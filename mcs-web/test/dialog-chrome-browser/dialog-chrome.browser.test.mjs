import test from 'node:test';
import assert from 'node:assert/strict';
import { startHarness } from '../file-manager-browser/harness.mjs';

let harness;
test.before(async () => { harness = await startHarness(); });
test.after(async () => { await harness?.close(); });

async function openFixture(view, viewport) {
  const session = await harness.openSession({ viewport });
  const writes = [];
  await session.page.route('**/api/**', async route => {
    const request = route.request();
    const path = new URL(request.url()).pathname;
    if (request.method() !== 'GET') {
      writes.push({ path, method: request.method(), body: request.postDataJSON() });
      return route.fulfill({ status: 400, json: { message: 'fixture rejected write' } });
    }
    if (path.endsWith('/properties/raw')) return route.fulfill({ json: { content: 'motd=fixture\n', size: 13, modified_ms: 1700000000, line_count: 1 } });
    if (path.endsWith('/properties')) return route.fulfill({ json: { instance_id: 'fixture', mc_version: '1.21', widget_support: { supported: true }, file: { exists: true }, entries: [], unknown_keys: [] } });
    if (path.endsWith('/bridge')) return route.fulfill({ json: { installed: true, enabled: true, compatible: true, artifact_id: 'fixture-bridge', bridge_version: '1' } });
    if (path === '/api/bridge/artifacts') return route.fulfill({ json: { artifacts: [] } });
    if (path.endsWith('/metrics')) return route.fulfill({ json: { state: 'STOPPED' } });
    return route.fulfill({ json: { items: [], next_before: null } });
  });
  await session.page.goto(new URL(`/test/dialog-chrome-browser/fixture.html?view=${view}`, harness.baseUrl).href);
  return { ...session, writes };
}

async function assertChrome(dialog) {
  await dialog.waitFor();
  const header = dialog.locator('.mc-dialog-header');
  assert.equal(await header.count(), 1);
  assert.equal(await header.locator('.mc-dialog-title').count(), 1);
  assert.equal(await dialog.locator('.mc-dialog-body').count(), 1);
  assert.equal(await dialog.locator('.mc-dialog-footer').count(), 1);
  assert.equal(await header.getByRole('button').count(), 1);
  const close = header.getByRole('button');
  assert.deepEqual(await close.evaluate(el => ({
    width: el.getBoundingClientRect().width, height: el.getBoundingClientRect().height,
    standard: el.classList.contains('ui-btn') && el.classList.contains('ui-btn-icon'),
  })), { width: 32, height: 32, standard: true });
  for (const button of await dialog.locator('.mc-dialog-footer button').all()) {
    assert.deepEqual(await button.evaluate(el => ({
      height: el.getBoundingClientRect().height,
      standard: el.classList.contains('ui-btn') && !el.classList.contains('ui-btn-sm') && !el.classList.contains('ui-btn-lg'),
    })), { height: 32, standard: true });
  }
  const bounds = await dialog.evaluate(el => {
    const rect = el.getBoundingClientRect();
    const footer = el.querySelector('.mc-dialog-footer').getBoundingClientRect();
    return { left: rect.left, right: rect.right, width: innerWidth, bottom: footer.bottom, height: innerHeight,
      bodyOverflow: el.querySelector('.mc-dialog-body').scrollWidth - el.querySelector('.mc-dialog-body').clientWidth };
  });
  assert.ok(bounds.left >= 0 && bounds.right <= bounds.width, JSON.stringify(bounds));
  assert.ok(bounds.bottom <= bounds.height, JSON.stringify(bounds));
  assert.ok(bounds.bodyOverflow <= 1, JSON.stringify(bounds));
  return header.evaluate(el => el.getBoundingClientRect().height);
}

test('bridge selector folds nonmatching MC builds again on reopen', async () => {
  const session = await openFixture('home', { width: 1280, height: 800 });
  try {
    const { page } = session;
    const artifacts = [['other', '1.22', '0.1.20'], ['older', '1.21', '0.1.9'], ['latest', '>=1.20 <1.22', '0.1.10']]
      .map(([artifact_id, spec, bridge_version]) => ({ artifact_id, mc_versions: [spec], bridge_version, loader: 'fabric' }));
    await page.route('**/api/bridge/artifacts', route => route.fulfill({ json: { artifacts } }));
    const open = page.getByRole('button', { name: /管理已安装桥接模组|安装桥接模组/ });
    await open.click();
    const toggle = page.getByRole('button', { name: /显示其他 MC 版本/ });
    await toggle.waitFor();
    const ids = () => page.getByTestId('bridge-artifact-option').evaluateAll(rows => rows.map(row => row.dataset.artifactId));
    assert.deepEqual(await ids(), ['latest', 'older']);
    await toggle.click();
    assert.deepEqual(await ids(), ['latest', 'older', 'other']);
    await page.getByRole('button', { name: '返回', exact: true }).click();
    await open.click();
    await toggle.waitFor();
    assert.deepEqual(await ids(), ['latest', 'older']);
  } finally { await session.close(); }
});
for (const viewport of [{ width: 1280, height: 800 }, { width: 390, height: 844 }]) {
  test(`Home bridge/delete dialogs use shared chrome and preserve cancel/error actions (${viewport.width}px)`, async () => {
    const session = await openFixture('home', viewport);
    try {
      const { page } = session;
      await page.getByTestId('bridge-replace-open-btn').click();
      const bridge = page.getByTestId('bridge-selector-dialog');
      const height = await assertChrome(bridge);
      assert.doesNotMatch(await bridge.locator('.mc-dialog-header').innerText(), /mcs-bridge-companion/);
      assert.match(await bridge.locator('.mc-dialog-body').innerText(), /mods\/mcs-bridge-companion.jar/);
      assert.ok(await bridge.getByTestId('bridge-modal-uninstall-btn').evaluate(el => el.classList.contains('mc-btn-red')));
      await bridge.locator('.mc-dialog-footer').getByRole('button', { name: '关闭', exact: true }).click();
      await page.getByRole('button', { name: '删除实例', exact: true }).click();
      const deletion = page.getByRole('dialog', { name: '删除实例', exact: true });
      assert.equal(await assertChrome(deletion), height);
      assert.ok(await deletion.getByRole('button', { name: '确认删除' }).evaluate(el => el.classList.contains('mc-btn-red')));
      await deletion.getByRole('button', { name: '取消' }).click();
      assert.equal(session.writes.length, 0);
      await page.getByRole('button', { name: '删除实例', exact: true }).click();
      await deletion.getByRole('button', { name: '确认删除' }).click();
      await deletion.getByText('fixture rejected write').waitFor();
      assert.equal(session.writes.length, 1);
      assert.equal(session.writes[0].method, 'DELETE');
      await deletion.locator('.mc-dialog-header').getByRole('button').click();
      assert.deepEqual(session.pageErrors, []);
    } finally { await session.close(); }
  });

  test(`Task detail keeps long label in body, focus trap and restoration (${viewport.width}px)`, async () => {
    const session = await openFixture('task', viewport);
    try {
      const { page } = session;
      const trigger = page.getByRole('button', { name: /^查看任务详情/ });
      await trigger.click();
      const dialog = page.getByRole('dialog', { name: '任务详情', exact: true });
      await assertChrome(dialog);
      assert.equal(await dialog.locator('.mc-dialog-header .mc-dialog-title').innerText(), '任务详情');
      assert.match(await dialog.locator('#task-detail-label').innerText(), /超长实例与任务名称/);
      assert.ok(await dialog.evaluate(el => document.activeElement === el));
      await page.keyboard.press('Shift+Tab');
      assert.ok(await dialog.locator('.mc-dialog-footer button').evaluate(el => document.activeElement === el));
      await page.keyboard.press('Tab');
      assert.ok(await dialog.locator('.mc-dialog-header button').evaluate(el => document.activeElement === el));
      await page.keyboard.press('Escape');
      await dialog.waitFor({ state: 'hidden' });
      assert.ok(await trigger.evaluate(el => document.activeElement === el));
      assert.deepEqual(session.pageErrors, []);
    } finally { await session.close(); }
  });

  test(`Raw config confirmation keeps danger action, cancellation and rejected payload (${viewport.width}px)`, async () => {
    const session = await openFixture('service', viewport);
    try {
      const { page } = session;
      await page.getByRole('button', { name: '原始文件', exact: true }).click();
      await page.getByRole('textbox', { name: 'server.properties 原始内容' }).fill('motd=edited\n');
      await page.getByRole('button', { name: '保存', exact: true }).click();
      const dialog = page.getByRole('dialog', { name: '确认保存原始文件', exact: true });
      await assertChrome(dialog);
      assert.ok(await dialog.getByRole('button', { name: '确认保存' }).evaluate(el => el.classList.contains('ui-btn-danger')));
      await dialog.getByRole('button', { name: '取消' }).click();
      assert.equal(session.writes.length, 0);
      await page.getByRole('button', { name: '保存', exact: true }).click();
      await dialog.getByRole('button', { name: '确认保存' }).click();
      await dialog.getByText('fixture rejected write').waitFor();
      assert.deepEqual(session.writes, [{ path: '/api/instances/fixture/properties/raw', method: 'PUT', body: { content: 'motd=edited\n' } }]);
      await dialog.locator('.mc-dialog-header').getByRole('button').click();
      assert.deepEqual(session.pageErrors, []);
    } finally { await session.close(); }
  });

  test(`Transfer diff keeps native focus, full path and semantic resolution colors (${viewport.width}px)`, async () => {
    const session = await openFixture('transfer', viewport);
    try {
      const { page } = session;
      const trigger = page.getByRole('button', { name: '打开差异' });
      await trigger.click();
      const dialog = page.getByRole('dialog', { name: '文本差异对比', exact: true });
      await assertChrome(dialog);
      assert.equal(await dialog.locator('.mc-dialog-title').innerText(), '文本差异对比');
      assert.match(await dialog.locator('#transfer-diff-dialog-path').innerText(), /deep-directory\/.+server.properties/);
      await dialog.getByRole('button', { name: '设为覆盖', exact: true }).click();
      assert.ok(await dialog.getByRole('button', { name: '设为覆盖', exact: true }).evaluate(el => el.classList.contains('mc-btn-green')));
      await dialog.getByRole('button', { name: '设为取消剪切', exact: true }).click();
      assert.ok(await dialog.getByRole('button', { name: '设为取消剪切', exact: true }).evaluate(el => el.classList.contains('mc-btn-green')));
      await page.keyboard.press('Escape');
      await dialog.waitFor({ state: 'hidden' });
      assert.ok(await trigger.evaluate(el => document.activeElement === el));
      assert.equal(await page.getByLabel('所选策略').innerText(), 'skip');
      assert.equal(session.writes.length, 0);
      assert.deepEqual(session.pageErrors, []);
    } finally { await session.close(); }
  });
}
