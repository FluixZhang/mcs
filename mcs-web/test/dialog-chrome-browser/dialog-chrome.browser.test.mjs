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

test('任务弹窗在窄屏仅显示一个带文字的最小化按钮，点击或 Escape 均可恢复草稿', async () => {
  const session = await openFixture('resumable', { width: 360, height: 740 });
  try {
    const { page } = session;
    const reopen = page.getByRole('button', { name: '查看操作' });
    const dialog = page.getByRole('dialog', { name: '操作进度' });
    await reopen.click();
    const minimize = dialog.locator('header').getByRole('button', { name: '最小化操作进度' });
    assert.equal(await minimize.innerText(), '最小化');
    assert.equal(await dialog.getByRole('button').count(), 1);
    assert.equal(await dialog.locator('footer').count(), 0);
    await dialog.getByLabel('任务草稿').fill('保留现场');
    for (const hide of [() => minimize.click(), () => page.keyboard.press('Escape')]) {
      await hide();
      await dialog.waitFor({ state: 'hidden' });
      assert.ok(await reopen.evaluate(el => el === document.activeElement));
      await reopen.click();
      assert.equal(await dialog.getByLabel('任务草稿').inputValue(), '保留现场');
    }
    assert.deepEqual(session.pageErrors, []);
  } finally { await session.close(); }
});
test('bridge picker offers a verified wildcard only for the current target', async () => {
  const session = await openFixture('home', { width: 1280, height: 800 });
  try {
    const { page } = session;
    const base = { mc_versions: ['1.21'], loader_versions: ['*'], bridge_version: '0.3.1', loader: 'fabric' };
    await page.route('**/bridge/recommendations', route => route.fulfill({ json: { artifacts: [
      { ...base, artifact_id: 'exact-pass', verified: true, basis: 'verified' },
      { ...base, artifact_id: 'untested', verified: false, basis: 'validation_candidate' },
    ] } }));
    const open = page.getByRole('button', { name: /管理已安装桥接模组|安装桥接模组/ });
    await open.click();
    const rows = page.getByTestId('bridge-artifact-option');
    await rows.first().waitFor();
    assert.deepEqual(await rows.evaluateAll(items => items.map(el => el.dataset.artifactId)), ['exact-pass']);
    const recommended = page.getByRole('region', { name: '智能推荐' });
    await recommended.getByText('untested · 验证候选，尚未验证').waitFor();
  } finally { await session.close(); }
});
for (const viewport of [{ width: 1280, height: 800 }, { width: 390, height: 844 }]) {
  test(`Home bridge/delete dialogs use shared chrome and preserve cancel/error actions (${viewport.width}px)`, async () => {
    const session = await openFixture('home', viewport);
    try {
      const { page } = session;
      await page.getByRole('button', { name: '管理已安装桥接模组' }).click();
      const bridge = page.getByRole('dialog', { name: '管理已安装桥接模组' });
      const height = await assertChrome(bridge);
      assert.doesNotMatch(await bridge.locator('.mc-dialog-header').innerText(), /fixture-bridge/);
      assert.match(await bridge.locator('.mc-dialog-body').innerText(), /fixture-bridge/);
      assert.ok(await bridge.getByRole('button', { name: '卸载桥接模组' }).evaluate(el => el.classList.contains('mc-btn-red')));
      await bridge.locator('.mc-dialog-footer').getByRole('button', { name: '返回', exact: true }).click();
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
      const minimize = dialog.getByRole('button', { name: '最小化任务详情' });
      assert.equal(await minimize.innerText(), '最小化');
      assert.equal(await dialog.locator('.mc-dialog-header button').count(), 1);
      assert.equal(await dialog.locator('.mc-dialog-footer').count(), 0);
      assert.equal(await dialog.locator('.mc-dialog-header .mc-dialog-title').innerText(), '任务详情');
      assert.match(await dialog.locator('#task-detail-label').innerText(), /超长实例与任务名称/);
      assert.ok(await dialog.evaluate(el => document.activeElement === el));
      await page.keyboard.press('Shift+Tab');
      assert.ok(await minimize.evaluate(el => document.activeElement === el));
      await page.keyboard.press('Tab');
      assert.ok(await minimize.evaluate(el => document.activeElement === el));
      await minimize.click();
      await dialog.waitFor({ state: 'hidden' });
      assert.ok(await trigger.evaluate(el => document.activeElement === el));
      await trigger.click();
      await dialog.getByText('fixture log').waitFor();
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
      await page.getByRole('tab', { name: '原始文件', exact: true }).click();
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
