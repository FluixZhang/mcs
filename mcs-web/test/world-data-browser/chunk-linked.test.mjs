import test from 'node:test';
import assert from 'node:assert/strict';
import { startHarness } from '../file-manager-browser/harness.mjs';
import { checkReadOnly, chooseNodeAction, confirmNbt, nodeRow } from '../file-manager-browser/nbt-actions.mjs';

let harness;
test.before(async () => { harness = await startHarness(); });
test.after(async () => { await harness?.close(); });

const dimension = 'minecraft:the_nether';
const disk = 'world/DIM-1';
// The disk-only map starts at (0,0). Pan to block (-64,-128), chunk (-4,-8).
const slot = 24 * 32 + 28;
const filename = 'r.-1.-1.mca';
const labels = { poi: /POI|兴趣点/i, entities: /实体|entit/i };

async function fixture(t, { state = 'stopped', failure } = {}) {
  const { page, close, pageErrors } = await harness.openSession();
  t.after(async () => { await close(); assert.deepEqual(pageErrors, []); });
  page.setDefaultTimeout(5000);
  const requests = [], writes = [];
  await page.route('**/api/**', async route => {
    const req = route.request(), url = new URL(req.url());
    const path = url.pathname.replace('/api/instances/fixture/', ''), q = Object.fromEntries(url.searchParams);
    const json = (body, status = 200) => route.fulfill({ json: body, status });
    if (path === 'world/status') return json({ instance_state: state, world_root: 'world', dimensions: [{ id: dimension, disk_path: disk, map_name: null }] });
    if (path === 'world/regions') return json({ regions: [], truncated: false });
    if (path === 'world/occupancy/batch') return json({ items: [] });
    if (path === 'world/occupancy') return json({ present: '00'.repeat(128), invalid: '00'.repeat(128) });
    requests.push({ method: req.method(), path, q });
    if (req.method() === 'PUT' && path === 'world/nbt') {
      writes.push(req.postDataJSON());
      return json({ revision: 'saved' });
    }
    if (req.method() !== 'GET') return json({ message: 'unexpected mutation' }, 400);
    if (path === 'world/region') {
      const storage = q.storage || 'region';
      if (q.dimension !== dimension || q.rx !== '-1' || q.rz !== '-1') return json({ message: 'wrong dimension or region' }, 400);
      if (storage === 'region' || failure === 'file') return json({ message: 'fixture: missing region file' }, 404);
      if (Object.hasOwn(labels, storage)) {
        return json({ path: `${disk}/${storage}/${filename}`, revision: `${storage}-rev` });
      }
    }
    if (path === 'files/nbt' || path === 'world/nbt') {
      const storage = Object.keys(labels).find(key => q.path === `${disk}/${key}/${filename}`);
      if (!storage || q.expected_revision !== `${storage}-rev`) return json({ message: 'wrong target or revision' }, 409);
      if (q.chunk === undefined) return json({ kind: 'region', snapshot: `${storage}-index`, chunks: [
        { slot: 0, valid: true }, ...(failure === 'slot' ? [] : [{ slot, valid: true }]),
      ] });
      if (q.chunk === String(slot) && q.snapshot === `${storage}-index`) {
        if (failure === 'payload') return json({ message: 'corrupt chunk data' }, 422);
        return json({ kind: 'nbt', snapshot: `${storage}-chunk`, editable: path === 'world/nbt', size: 128,
          metadata: { format: 'nbt', chunk: { slot, x: -4, z: -8 } },
          page: { node: { id: 0, name: '', tag: 'Compound', count: 1 }, children: [{ id: 1, name: storage, tag: 'Int', value: '4', count: 0 }], offset: 0, total: 1, next_offset: null } });
      }
    }
    return json({ message: `unexpected ${path}` }, 400);
  });
  await page.goto(new URL('/test/world-data-browser/fixture.html', harness.baseUrl).href);
  const map = page.getByLabel('维度地图');
  for (const key of ['ArrowLeft', 'ArrowUp', 'ArrowUp', 'Enter']) await map.press(key);
  const details = page.getByRole('region', { name: '区块详情' });
  await details.getByText('-4, -8', { exact: true }).waitFor();
  await details.getByText('未找到该区域文件').waitFor();
  assert.equal(requests.filter(r => ['poi', 'entities'].includes(r.q.storage)).length, 0, 'linked files should only be read on click');
  async function open(storage) {
    await details.getByRole('button', { name: labels[storage] }).click();
    const dialog = page.getByRole('dialog');
    await dialog.waitFor();
    return dialog;
  }
  return { page, requests, writes, open };
}

test('stopped: open the independent POI slot without terrain, review and save only its snapshot', async t => {
  const { page, writes, requests, open } = await fixture(t);
  const dialog = await open('entities');
  await nodeRow(dialog, 'entities (Int)').waitFor();
  await dialog.getByRole('button', { name: labels.poi }).click();
  await nodeRow(dialog, 'poi (Int)').waitFor();
  assert.equal(await nodeRow(dialog, 'entities (Int)').count(), 0);
  const name = await dialog.getByRole('heading').first().innerText();
  assert.match(name, /poi\/r\.-1\.-1\.mca/i);
  assert.match(name, /\b796\b/);
  await chooseNodeAction(dialog, 'poi (Int)', '编辑值');
  await page.getByLabel('新值').fill('17');
  await page.getByRole('button', { name: '保存', exact: true }).click();
  await confirmNbt(page, writes, { highRisk: true });
  await page.getByRole('dialog', { name: /编辑 NBT/ }).waitFor({ state: 'hidden' });
  assert.deepEqual(writes, [{ path: `${disk}/poi/${filename}`, expected_revision: 'poi-rev',
    snapshot: 'poi-chunk', node: 1, tag: 'Int', value: '17' }]);
  assert.deepEqual(requests.filter(r => r.method !== 'GET').map(r => [r.method, r.path]), [['PUT', 'world/nbt']]);
});

test('running: entity button opens its own slot directly and exposes no enabled edit actions', async t => {
  const { requests, open } = await fixture(t, { state: 'running' });
  const dialog = await open('entities');
  await checkReadOnly(dialog, 'entities (Int)');
  const name = await dialog.getByRole('heading').first().innerText();
  assert.match(name, /entities\/r\.-1\.-1\.mca/i);
  assert.match(name, /\b796\b/);
  assert.ok(requests.some(r => r.path === 'files/nbt' && r.q.snapshot === 'entities-index' && r.q.chunk === String(slot)));
  assert.ok(requests.every(r => r.method === 'GET'));
});

test('unreadable linked payload stays in the target dialog and offers no editable tree', async t => {
  const { requests, open } = await fixture(t, { failure: 'payload' });
  const dialog = await open('entities');
  await dialog.getByRole('heading', { name: 'NBT 解析失败' }).waitFor();
  assert.match(await dialog.innerText(), /corrupt chunk data/);
  assert.equal(await dialog.getByRole('treeitem').count(), 0);
  assert.ok(requests.every(r => r.method === 'GET'));
});

for (const [failure, storage] of [['file', 'entities'], ['slot', 'poi']]) {
  test(`missing linked ${failure} is explained inside the dialog without fetching a chunk`, async t => {
    const { page, requests, open } = await fixture(t, { failure });
    const dialog = await open(storage);
    const explanation = failure === 'slot' ? /槽位为空/ : /未找到该区域文件/;
    await dialog.getByText(explanation).waitFor();
    assert.ok(requests.some(r => r.path === 'world/region' && r.q.storage === storage));
    assert.equal(requests.some(r => r.q.chunk !== undefined || r.method !== 'GET'), false);
    assert.equal(requests.some(r => r.path.endsWith('/nbt')), failure === 'slot');
    const lookups = () => requests.filter(r => r.path === 'world/region' && r.q.storage === storage).length;
    const before = lookups();
    await dialog.locator('header').getByRole('button', { name: '刷新', exact: true }).click();
    await dialog.getByText(explanation).waitFor();
    assert.equal(lookups(), before + 1);
    assert.equal(await dialog.getByRole('button', { name: '重试', exact: true }).count(), 0);
    await page.keyboard.press('Escape');
    await dialog.waitFor({ state: 'hidden' });
    await page.getByRole('region', { name: '区块详情' }).waitFor();
  });
}
