import test from 'node:test';
import assert from 'node:assert/strict';
import { actionItem, checkReadOnly, chooseNodeAction, confirmNbt, nodeRow, openNodeMenu, reviewNbt } from './nbt-actions.mjs';
import { startHarness } from './harness.mjs';
import { makeEntry, createDefaultFixtureData } from './mock-files-api.mjs';

let harness;
test.before(async () => { harness = await startHarness(); });
test.after(async () => { await harness?.close(); });

async function open(t, { path = 'sample.nbt', editable = true, serverState, conflict, compound, recoveryNeeded, region } = {}) {
  const { directories } = createDefaultFixtureData();
  const entry = { ...makeEntry(path), default_viewer: 'nbt', viewers: [{ id: 'nbt', available: true }] };
  const directory = path.split('/').slice(0, -1).join('/');
  directories[directory].entries.push(entry);
  const writes = [], endpoints = [], reads = [];
  const virtualValues = new Map();
  const session = await harness.openSession({ directories, serverState, recoveryNeeded, onBeforeApi({ req, url }) {
    if (!url.pathname.endsWith('/nbt')) return;
    if (req.method() === 'PUT') {
      const change = req.postDataJSON();
      writes.push(change); endpoints.push(url.pathname);
      if (conflict) return { status: 409, json: { message: '版本冲突' } };
      if (!change.op) virtualValues.set(change.index, change.value);
      entry.revision = 'rev2';
      return { json: { revision: 'rev2' } };
    }
    reads.push(Object.fromEntries(url.searchParams));
    if (region && !url.searchParams.has('chunk')) {
      return { json: { kind: 'region', revision: entry.revision, snapshot: `region-${entry.revision}`,
        size: 12288, metadata: { format: 'Anvil' }, editable: false,
        chunks: [{ slot: 7, x: 7, z: 0, timestamp: 0, valid: true }] } };
    }
    if (compound) {
      const title = { id: 8, tag: 'String', name: writes.at(-1)?.op === 'rename' ? writes.at(-1).name : 'Title', count: 0, value: 'title' };
      const list = { id: 41, tag: 'List', name: 'Weights', count: 0, value: null, element_tag: 'Long' };
      const node = { id: 0, tag: 'Compound', name: 'Root', count: 2, value: null };
      return { json: { kind: 'nbt', revision: entry.revision, snapshot: `snap-${entry.revision}`, editable, size: 128,
        metadata: { format: 'Java NBT' }, page: { node, total: 2, offset: 0, children: [title, list] } } };
    }
    const offset = Number(url.searchParams.get('offset'));
    const node = { id: 0, tag: 'LongArray', name: 'values', count: 101, value: null };
    return { json: { kind: 'nbt', revision: entry.revision, snapshot: `snap-${entry.revision}`, editable,
      size: 1234, metadata: { format: 'Java NBT' }, page: { node, total: 101, offset,
        children: Array.from({length: Math.min(100, 101 - offset)}, (_, i) => ({ id: null, name: `[${offset+i}]`, tag: 'Long', count: 0, value: virtualValues.get(offset+i) ?? '9223372036854775806' })) } } };
  } });
  t.after(async () => {
    await session.close(); assert.deepEqual(session.pageErrors, []);
    assert.ok(session.api.getRequests().every(r => r.method === 'GET'), 'NBT actions must not modify the filesystem through file-tree endpoints');
  });
  const { page } = session;
  page.setDefaultTimeout(5000);
  if (directory) await page.locator('.file-tree-row').filter({ has: page.getByText(directory, { exact: true }) }).click();
  await page.locator('.file-tree-row', { hasText: entry.name }).click();
  if (region) await page.getByRole('button', { name: '查看数据' }).click();
  await page.locator('.nbt-tree-root').waitFor();
  return { page, writes, endpoints, reads };
}

test('paginated virtual Long edit uses the absolute index and exact decimal, then reloads', async t => {
  const { page, writes } = await open(t);
  await page.locator('.nbt-page-controls').getByRole('button', { name: '下一页' }).click();
  await chooseNodeAction(page, '[100] (Long)', '编辑值', 'Shift+F10');
  const dialog = page.getByRole('dialog');
  await dialog.getByLabel('新值').fill('9223372036854775807');
  await dialog.getByRole('button', { name: '保存', exact: true }).click();
  await confirmNbt(page, writes);
  await dialog.waitFor({ state: 'hidden' });
  await nodeRow(page, '[0] (Long)').waitFor();
  await page.locator('.nbt-page-controls').getByRole('button', { name: '下一页' }).click();
  await nodeRow(page, '[100] (Long)').getByText('9223372036854775807', { exact: true }).waitFor();
  assert.deepEqual(writes, [{ path: 'sample.nbt', expected_revision: 'rev-sample.nbt', snapshot: 'snap-rev-sample.nbt',
    node: 0, index: 100, tag: 'Long', value: '9223372036854775807' }]);
});

test('a conflicting mutation preserves the draft and disables retries on the old snapshot', async t => {
  const { page, writes } = await open(t, { conflict: true });
  await chooseNodeAction(page, '[0] (Long)', '编辑值');
  const dialog = page.getByRole('dialog');
  await dialog.getByLabel('新值').fill('7');
  await dialog.getByRole('button', { name: '保存', exact: true }).click();
  await confirmNbt(page, writes);
  await dialog.getByRole('alert').waitFor();
  assert.equal(await dialog.getByLabel('新值').inputValue(), '7');
  assert.equal(await dialog.getByRole('button', { name: '保存', exact: true }).count(), 0);
  assert.equal(writes.length, 1);
});

test('closing the editor with an unsaved value prompts before discarding', async t => {
  const { page, writes } = await open(t);
  await chooseNodeAction(page, '[0] (Long)', '编辑值');
  const editor = page.getByRole('dialog', { name: '编辑 NBT · [0] (Long)', exact: true });
  await editor.getByLabel('新值').fill('17');
  await page.keyboard.press('Escape');
  const discard = page.getByRole('dialog', { name: '放弃 NBT 草稿？' });
  await discard.getByRole('button', { name: '继续编辑' }).click();
  assert.equal(await editor.getByLabel('新值').inputValue(), '17');
  await page.keyboard.press('Escape');
  await discard.getByRole('button', { name: '放弃修改' }).click();
  await editor.waitFor({ state: 'detached' });
  assert.deepEqual(writes, []);
});

for (const [name, options] of Object.entries({ world: { path: 'world/sample.nbt' }, running: { serverState: 'RUNNING' },
  crashed: { serverState: 'CRASHED' }, recovering: { recoveryNeeded: true }, denied: { editable: false } })) {
  test(`generic file manager stays read-only: ${name}`, async t => {
    const { page, writes } = await open(t, options);
    await checkReadOnly(page, '[0] (Long)');
    assert.deepEqual(writes, []);
  });
}

const genericPath = '/api/instances/test-instance/files/nbt';
const snapshotFields = { path: 'sample.nbt', expected_revision: 'rev-sample.nbt', snapshot: 'snap-rev-sample.nbt' };

test('keyboard context menu and toolbar target the selected node; delete requires explicit confirmation', async t => {
  const { page, writes, endpoints } = await open(t, { compound: true });
  const label = 'Title (String)', row = nodeRow(page, label);
  assert.equal(await row.getByRole('button', { name: /编辑/ }).count(), 0);
  const root = nodeRow(page, 'Root (Compound)');
  await root.focus(); await root.press('ArrowDown');
  assert.ok(await row.evaluate(e => e === document.activeElement));
  const menu = await openNodeMenu(page, label, 'Shift+F10');
  await page.keyboard.press('Home');
  const active = () => page.evaluate(() => document.activeElement?.getAttribute('role') === 'menuitem' ? document.activeElement.textContent : null);
  const first = await active(); assert.ok(first, 'Home focuses an action');
  await page.keyboard.press('ArrowDown'); assert.notEqual(await active(), first);
  await page.keyboard.press('Escape'); await menu.waitFor({ state: 'hidden' });
  assert.ok(await row.evaluate(e => e === document.activeElement), 'Escape restores the focused node');
  await page.getByRole('button', { name: '节点操作' }).click();
  await actionItem(menu, '删除').click();
  const dialog = page.getByRole('dialog');
  const confirm = dialog.getByRole('button', { name: '确认删除' });
  await confirm.waitFor(); assert.deepEqual(writes, []);
  await page.keyboard.press('Escape'); await dialog.waitFor({ state: 'hidden' });
  assert.deepEqual(writes, []);
  await chooseNodeAction(page, label, '删除', 'ContextMenu');
  await confirm.click();
  await confirmNbt(page, writes);
  await dialog.waitFor({ state: 'hidden' });
  assert.deepEqual(writes, [{ ...snapshotFields, node: 8, op: 'remove' }]);
  assert.deepEqual(endpoints, [genericPath]);
});

test('empty typed List only inserts the declared element type, without a name', async t => {
  const { page, writes } = await open(t, { compound: true });
  await chooseNodeAction(page, 'Weights (List)', '添加子节点');
  const dialog = page.getByRole('dialog');
  const type = dialog.getByRole('combobox', { name: /^类型/ });
  assert.equal(await type.inputValue(), 'Long');
  assert.deepEqual(await type.locator('option').evaluateAll(xs => xs.filter(x => !x.disabled).map(x => x.value)), ['Long']);
  assert.equal(await dialog.getByRole('textbox', { name: '名称' }).count(), 0);
  await dialog.getByLabel('新值').fill('-9223372036854775808');
  await dialog.getByRole('button', { name: '保存' }).click();
  await confirmNbt(page, writes);
  await dialog.waitFor({ state: 'hidden' });
  assert.deepEqual(writes, [{ ...snapshotFields, op: 'insert', node: 41, tag: 'Long', value: '-9223372036854775808' }]);
});

test('sibling insertion in a paginated array uses parent id and absolute ordinal, not page index', async t => {
  const { page, writes } = await open(t);
  await page.locator('.nbt-page-controls').getByRole('button', { name: '下一页' }).click();
  await chooseNodeAction(page, '[100] (Long)', '在后面插入');
  const dialog = page.getByRole('dialog');
  await dialog.getByLabel('新值').fill('22');
  await dialog.getByRole('button', { name: '保存' }).click();
  await confirmNbt(page, writes);
  await dialog.waitFor({ state: 'hidden' });
  assert.deepEqual(writes, [{ ...snapshotFields, op: 'insert', node: 0, at: 101, tag: 'Long', value: '22' }]);
});

for (const [action, op] of [['复制','copy'], ['剪切','move']]) {
  test(`node clipboard (${op}) is local and expires after saving a new snapshot`, async t => {
    const { page, writes } = await open(t, { compound: true });
    await chooseNodeAction(page, 'Title (String)', action);
    assert.deepEqual(writes, []);
    await chooseNodeAction(page, 'Root (Compound)', '粘贴');
    const dialog = page.getByRole('dialog');
    await dialog.getByLabel('名称', { exact: true }).fill('other');
    await dialog.getByRole('button', { name: '保存' }).click();
    await confirmNbt(page, writes);
    await dialog.waitFor({ state: 'hidden' });
    assert.deepEqual(writes, [{ ...snapshotFields, op, node: 0, source_node: 8, name: 'other' }]);
    const menu = await openNodeMenu(page, 'Root (Compound)');
    const paste = actionItem(menu, '粘贴');
    assert.ok(!await paste.count() || await paste.isDisabled(), 'a previous snapshot is not a valid paste source');
  });
}

test('replacing a container requires acknowledgement before its children can be discarded', async t => {
  const { page, writes } = await open(t, { compound: true });
  await chooseNodeAction(page, 'Weights (List)', '替换类型');
  const dialog = page.getByRole('dialog'), confirm = dialog.getByRole('button', { name: '确认替换' });
  await dialog.getByRole('combobox', { name: /^类型/ }).selectOption('String');
  await dialog.getByLabel('新值').fill('renovated');
  assert.ok(await confirm.isDisabled());
  await dialog.getByRole('checkbox', { name: '我确认丢弃原有子节点' }).check();
  await confirm.click();
  await confirmNbt(page, writes);
  await dialog.waitFor({ state: 'hidden' });
  assert.deepEqual(writes, [{ ...snapshotFields, op: 'replace', node: 41, tag: 'String', value: 'renovated' }]);
});

test('generic region structural save reloads a fresh region index and reopens only the edited slot', async t => {
  const path = 'r.0.0.mca';
  const { page, writes, endpoints, reads } = await open(t, { region: true, compound: true, path });
  await chooseNodeAction(page, 'Title (String)', '重命名');
  const dialog = page.getByRole('dialog');
  await dialog.getByLabel('名称').fill('Changed');
  await dialog.getByRole('button', { name: '保存' }).click();
  await confirmNbt(page, writes);
  await nodeRow(page, 'Changed (String)').waitFor();
  assert.deepEqual(endpoints, [genericPath]);
  assert.deepEqual(writes, [{ path, expected_revision: `rev-${path}`, snapshot: `snap-rev-${path}`, node: 8, op: 'rename', name: 'Changed' }]);
  assert.deepEqual(reads.map(({ expected_revision, chunk, snapshot }) => [expected_revision, chunk, snapshot]), [
    [`rev-${path}`, undefined, undefined], [`rev-${path}`, '7', `region-rev-${path}`],
    ['rev2', undefined, undefined], ['rev2', '7', 'region-rev2'],
  ]);
});

test('generic NBT final review: return without writing, keep the draft, then confirm exactly once', async t => {
  // An ordinary nested directory, not world/ or any other protected root.
  const path = 'data/sample.nbt';
  const { page, writes, endpoints } = await open(t, { path });
  await chooseNodeAction(page, '[0] (Long)', '编辑值');
  const editor = page.getByRole('dialog', { name: '编辑 NBT · [0] (Long)', exact: true });
  const value = editor.getByRole('textbox', { name: /^新值/ });
  const save = editor.getByRole('button', { name: '保存', exact: true });
  await value.fill('18'); await save.click();
  const review = await reviewNbt(page, writes, { highRisk: false });
  await review.getByText(path, { exact: true }).waitFor();
  await review.getByText('18', { exact: true }).waitFor();
  await review.getByRole('button', { name: '返回编辑', exact: true }).click();
  await review.waitFor({ state: 'hidden' });
  assert.equal(await value.inputValue(), '18');
  assert.deepEqual(writes, []);
  // Change the value again: confirming must send the latest reviewed draft.
  await value.fill('19'); await save.click();
  await confirmNbt(page, writes, { highRisk: false });
  await nodeRow(page, '[0] (Long)').getByText('19', { exact: true }).waitFor();
  assert.deepEqual(endpoints, [genericPath]);
  assert.deepEqual(writes, [{ path, expected_revision: `rev-${path}`, snapshot: `snap-rev-${path}`, node: 0, index: 0, tag: 'Long', value: '19' }]);
});
