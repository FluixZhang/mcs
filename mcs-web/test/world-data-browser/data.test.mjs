import test from 'node:test';
import assert from 'node:assert/strict';
import { checkReadOnly, chooseNodeAction, confirmNbt, nodeRow, reviewNbt } from '../file-manager-browser/nbt-actions.mjs';
import { startHarness } from '../file-manager-browser/harness.mjs';
let harness;
test.before(async () => { harness = await startHarness(); });
test.after(async () => { await harness?.close(); });

const file = (name, mode) => ({ name, path: `world/${name}`, kind: 'file', revision: 'metadata', default_viewer: mode,
  viewers: [{ id: mode, available: true }], capabilities: {} });
const docPath = 'world/notes.txt';
async function fixture(t, opts = {}) {
  const { page, close, pageErrors } = await harness.openSession();
  t.after(async () => { await close(); assert.deepEqual(pageErrors, []); });
  page.setDefaultTimeout(5000);
  const requests = [], writes = [];
  let content = '\uFEFFone\r\ntwo', revision = 'content-rev';
  await page.route('**/api/**', async route => {
    const req = route.request(), url = new URL(req.url()), path = url.pathname, q = url.searchParams;
    const get = req.method() === 'GET';
    requests.push({ path, q, method: req.method() });
    const json = body => route.fulfill({ json: body });
    if (get && path.endsWith('/world/status')) return json({ instance_state: opts.state || 'stopped', world_root: opts.empty ? null : 'world',
      dimensions: opts.map ? [{ id: 'minecraft:overworld', disk_path: 'world', map_name: null }] : [] });
    if (get && path.endsWith('/files') && q.get('path') === 'world') return json({ entries: [file('notes.txt','text'), file('level.dat','nbt'), file('icon.png','image'),file('session.lock','info'), { ...file('escape','text'), path: 'world/../config' }] });
    if (get && path.endsWith('/files/image')) return route.fulfill({ contentType: 'image/png', body: Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/l1kAAAAASUVORK5CYII=', 'base64') });
    if (get && path.endsWith('/world/text')) return json({ content, revision, path: docPath, editable: true, newline: 'crlf', bom: true, encoding: 'utf-8' });
    if (get && path.endsWith('/world/regions')) return json({ regions: [], truncated: false });
    if (get && path.endsWith('/world/occupancy/batch')) return json({ items: [] });
    if (get && path.endsWith('/world/occupancy')) return json({ present: '00'.repeat(128), invalid: '00'.repeat(128) });
    if (get && path.endsWith('/world/region')) return json({ path: 'world/region/r.0.0.mca', revision: 'metadata' });
    if (get && path.endsWith('/files/nbt') && q.get('path').endsWith('.mca') && !q.has('chunk')) return json({ kind: 'region', snapshot: 'region-snapshot', chunks: [{ slot: 0, valid: true }] });
    if (get && path.endsWith('/nbt')) return json({ kind: 'nbt', snapshot: 'data-snapshot', editable: opts.editable !== false, size: 128,
      metadata: { format: 'nbt', ...(q.has('chunk') ? { chunk: { slot: 0, x: 0, z: 0 } } : {}) },
      page: { node: { id: 0, name: '', tag: 'Compound', value: null, count: 1 }, children: [{ id: 1, name: 'Time', tag: 'Int', value: '4', count: 0 }], offset: 0, total: 1, next_offset: null } });
    if (req.method() === 'PUT' && (path.endsWith('/world/text') || path.endsWith('/world/nbt'))) {
      writes.push(req.postDataJSON());
      if (opts.conflict) return route.fulfill({ status: 409, json: { message: '文件已变化，请核对' } });
      if (path.endsWith('/text')) content = req.postDataJSON().content;
      revision = 'new-revision'; return json({ revision });
    }
    return route.fulfill({ status: 404 });
  });
  await page.goto(new URL('/test/world-data-browser/fixture.html', harness.baseUrl).href);
  return { page, requests, writes };
}

test('world tree has only world descendants, previews formats, preserves BOM/CRLF on scoped text save', async t => {
  const { page, writes, requests } = await fixture(t);
  await page.getByRole('button', { name: '其他数据管理' }).click();
  assert.equal(await page.getByRole('button', { name: 'escape' }).count(), 0);
  const text = page.getByRole('button', { name: 'notes.txt' });
  await text.click({ button: 'right' }); await text.press('Delete');
  assert.equal(await page.getByRole('menu').count(), 0);
  await page.getByRole('button', { name: 'session.lock' }).click();
  await page.getByText('修改时间', { exact: true }).waitFor();
  await page.getByRole('button', { name: 'icon.png' }).click();
  await page.getByRole('img', { name: 'icon.png' }).waitFor();
  await page.getByRole('combobox', { name: '选择打开方式' }).selectOption('info');
  await page.getByText('修改时间', { exact: true }).waitFor();
  await text.click(); await page.getByRole('button', { name: '编辑', exact: true }).click();
  await page.getByLabel('编辑文件内容').fill('one\nthree');
  await page.getByRole('button', { name: '保存', exact: true }).click();
  await page.getByText('已保存', { exact: true }).waitFor();
  assert.deepEqual(writes, [{ path: docPath, expected_revision: 'content-rev', content: '\uFEFFone\r\nthree' }]);
  await page.getByRole('button', { name: 'level.dat' }).click();
  await nodeRow(page, 'Time (Int)').waitFor();
  assert.ok(requests.filter(r => r.path.endsWith('/files')).every(r => r.q.get('path') === 'world'));
  assert.ok(!requests.some(r => r.path.endsWith('/files/text')));
  await page.getByRole('button', { name: '返回' }).click();
  assert.equal(await page.getByLabel('世界文件').count(), 0);
});

test('retains draft after conflict or state downgrade and guards workspace navigation', async t => {
  const { page, writes } = await fixture(t, { conflict: true });
  await page.getByRole('button', { name: '其他数据管理' }).click();
  await page.getByRole('button', { name: 'notes.txt' }).click();
  await page.getByRole('button', { name: '编辑', exact: true }).click();
  await page.getByLabel('编辑文件内容').fill('draft');
  await page.getByRole('button', { name: '保存', exact: true }).click();
  await page.getByRole('alert').filter({ hasText: '文件已变化' }).waitFor();
  await page.evaluate(() => window.renderWorld('RUNNING'));
  const dialog = page.getByRole('dialog', { name: '编辑 · world/notes.txt' });
  assert.equal(await dialog.getByRole('textbox').inputValue(), 'draft');
  assert.ok(await dialog.getByRole('button', { name: '保存', exact: true }).isDisabled());
  await page.evaluate(() => window.leaveGuard(() => { window.didLeave = true; }));
  await page.getByRole('button', { name: '继续查看' }).click();
  assert.ok(!await page.evaluate(() => window.didLeave));
  await page.keyboard.press('Escape');
  await page.getByRole('button', { name: '放弃修改' }).click();
  await dialog.waitFor({ state: 'hidden' });
  assert.equal(writes.length, 1);
});

test('non-stopped and recovering instances cannot start editing', async t => {
  const { page, writes } = await fixture(t);
  await page.getByRole('button', { name: '其他数据管理' }).click();
  await page.getByRole('button', { name: 'notes.txt' }).click();
  await page.getByRole('button', { name: '编辑', exact: true }).waitFor();
  for (const [state,recovery] of [['STOPPED',true], ['RUNNING',false], ['CRASHED',false], ['STARTING',false]]) {
    await page.evaluate(([s,r]) => window.renderWorld(s,r), [state,recovery]);
    await page.getByText('只读 · 停服后可编辑').waitFor();
    await page.getByRole('textbox', { name: '只读文件内容' }).waitFor();
    assert.equal(await page.getByRole('button', { name: '编辑', exact: true }).count(), 0);
  }
  assert.deepEqual(writes, []);
});

test('selected map chunk edits its scoped snapshot in the dialog', async t => {
  const { page, writes, requests } = await fixture(t, { map: true });
  await page.getByLabel('维度地图').press('Enter');
  await page.getByRole('button', { name: '查看地形 NBT' }).click();
  const detail = page.getByRole('dialog', { name: /地形 NBT/ });
  await chooseNodeAction(detail, 'Time (Int)', '编辑值');
  await page.getByLabel('新值').fill('5');
  await page.getByRole('button', { name: '保存', exact: true }).click();
  await confirmNbt(page, writes, { highRisk: true });
  await page.getByRole('dialog', { name: /编辑 NBT/ }).waitFor({ state: 'hidden' });
  assert.equal(writes.length, 1);
  assert.equal(writes[0].path, 'world/region/r.0.0.mca');
  assert.equal(writes[0].snapshot, 'data-snapshot');
  assert.ok(requests.some(r => r.path.endsWith('/world/nbt') && r.q.get('snapshot') === 'region-snapshot' && r.q.get('chunk') === '0'));
});

test('missing world has a compact empty state and does not list the instance root', async t => {
  const { page, requests } = await fixture(t, { empty: true });
  await page.getByText('暂无世界存档', { exact: true }).waitFor();
  await page.getByRole('button', { name: '其他数据管理' }).click();
  await page.getByText(/暂无世界存档/).waitFor();
  assert.ok(!requests.some(r => r.path.endsWith('/files')));
});

test('older map versions still expose other world data', async t => {
  const { page } = await fixture(t);
  await page.evaluate(() => window.renderWorld('STOPPED', false, '1.19.4'));
  await page.getByText(/地图需要 Minecraft Java 1.20/).waitFor();
  await page.getByRole('button', { name: '其他数据管理' }).click();
  await page.getByRole('button', { name: 'notes.txt' }).click();
  await page.getByRole('button', { name: '编辑', exact: true }).waitFor();
  await page.getByRole('button', { name: '返回', exact: true }).click();
  await page.getByText(/地图需要 Minecraft Java 1.20/).waitFor();
});

test('world NBT rename posts a node mutation only to world/nbt, not a file operation', async t => {
  const { page, writes, requests } = await fixture(t);
  await page.getByRole('button', { name: '其他数据管理' }).click();
  await page.getByRole('button', { name: 'level.dat' }).click();
  await chooseNodeAction(page, 'Time (Int)', '重命名');
  const dialog = page.getByRole('dialog');
  const name = dialog.getByLabel('名称', { exact: true });
  assert.equal(await name.inputValue(), 'Time'); await name.fill('NewTime');
  await dialog.getByRole('button', { name: '保存', exact: true }).click();
  await confirmNbt(page, writes, { highRisk: true });
  await dialog.waitFor({ state: 'hidden' });
  assert.deepEqual(writes, [{ path: 'world/level.dat', expected_revision: 'metadata', snapshot: 'data-snapshot', op: 'rename', node: 1, name: 'NewTime' }]);
  assert.deepEqual(requests.filter(r => r.method !== 'GET').map(r => [r.method, r.path]), [['PUT','/api/instances/fixture/world/nbt']]);
});

for (const [description, opts] of [['server permission', { editable: false }], ['instance state', { state: 'running' }]]) {
  test(`world NBT is read-only when denied by ${description}`, async t => {
    const { page, writes, requests } = await fixture(t, opts);
    await page.getByRole('button', { name: '其他数据管理' }).click();
    await page.getByRole('button', { name: 'level.dat' }).click();
    await checkReadOnly(page, 'Time (Int)');
    assert.deepEqual(writes, []);
    assert.ok(requests.every(r => r.method === 'GET'));
  });
}

test('final world NBT review cannot submit if the instance starts after review opens', async t => {
  const { page, writes, requests } = await fixture(t);
  await page.getByRole('button', { name: '其他数据管理' }).click();
  await page.getByRole('button', { name: 'level.dat' }).click();
  await chooseNodeAction(page, 'Time (Int)', '编辑值');
  const editor = page.getByRole('dialog', { name: '编辑 NBT · Time (Int)', exact: true });
  await editor.getByLabel('新值').fill('123');
  await editor.getByRole('button', { name: '保存', exact: true }).click();
  const review = await reviewNbt(page, writes, { highRisk: true });
  await page.evaluate(() => window.renderWorld('RUNNING'));
  await page.getByText('只读 · 停服后可编辑', { exact: true }).waitFor();
  if (await review.isVisible()) {
    assert.ok(await review.getByRole('button', { name: '确认执行', exact: true }).isDisabled());
    await review.getByRole('button', { name: '返回编辑', exact: true }).click();
  }
  assert.equal(await editor.getByLabel('新值').inputValue(), '123');
  assert.ok(await editor.getByRole('button', { name: '保存', exact: true }).isDisabled());
  assert.deepEqual(writes, []);
  assert.ok(requests.every(r => r.method === 'GET'));
});
