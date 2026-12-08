import test from 'node:test';
import assert from 'node:assert/strict';
import { startHarness } from '../file-manager-browser/harness.mjs';

let harness;
test.before(async () => { harness = await startHarness(); });
test.after(async () => { await harness?.close(); });

const base = '/api/instances/fixture/world';
const dimension = 'minecraft:the_nether';
const action = { name: '重新渲染区块', exact: true };
const target = { dimension, cx: -1, cz: -2 };
const expected = [{ method: 'POST', path: `${base}/render-chunk`, body: target }];

async function selectChunk(t, { state = 'RUNNING', recovery = false, status = {}, reply } = {}) {
  const { page, close, pageErrors } = await harness.openSession();
  t.after(async () => { await close(); assert.deepEqual(pageErrors, []); });
  page.setDefaultTimeout(5000);
  const mutations = [];
  let consoleSocket;
  await page.routeWebSocket('**/console/stream', socket => {
    consoleSocket = socket;
    socket.send(JSON.stringify({ type: 'snapshot', lines: ['[squaremap] stale progress'] }));
  });
  await page.route('**/api/**', route => {
    const req = route.request(), path = new URL(req.url()).pathname;
    if (req.method() !== 'GET') {
      mutations.push({ method: req.method(), path, body: req.postDataJSON() });
      if (path === `${base}/render-chunk` && reply) return route.fulfill(reply);
    }
    if (path === `${base}/status`) return route.fulfill({ json: {
      instance_state: 'running', installed: true, squaremap_running: true, runtime_evidence: 'bridge_command',
      data_ready: true, dimensions: [{ id: dimension, map_name: 'nether', disk_path: 'world/DIM-1' }], ...status,
    } });
    if (path.endsWith('/map/settings')) return route.fulfill({ json: { worlds: [] } });
    // Non-aligned negative block coordinates distinguish chunk floor from truncation.
    if (path.endsWith('/nether/settings')) return route.fulfill({ json: { spawn: { x: -1, z: -17 }, zoom: { max: 4, def: 4 } } });
    if (path.endsWith('/markers')) return route.fulfill({ json: [] });
    if (path.endsWith('/regions')) return route.fulfill({ json: { regions: [], truncated: false } });
    if (path.endsWith('/occupancy/batch')) return route.fulfill({ json: { items: [] } });
    if (path.endsWith('/occupancy')) return route.fulfill({ json: { present: '00'.repeat(128), invalid: '00'.repeat(128) } });
    return route.fulfill({ status: 404, json: { message: 'not found' } });
  });
  await page.goto(new URL('/test/world-data-browser/fixture.html', harness.baseUrl).href);
  await page.evaluate(([s, r]) => window.renderWorld(s, r), [state, recovery]);
  const map = page.getByLabel('维度地图');
  await map.waitFor();
  assert.equal(await page.getByRole('button', action).count(), 0, 'no target before selection');
  await map.press('Enter');
  const details = page.getByRole('region', { name: '区块详情' });
  await details.getByText('-1, -2', { exact: true }).waitFor();
  return { page, mutations, sendLines: lines => consoleSocket.send(JSON.stringify({ type: 'lines', lines })),  button: details.getByRole('button', action) };
}

for (const [reason, opts] of [
  ['recent publication alone', { status: { squaremap_running: null, runtime_evidence: 'recent_publication' } }],
  ['installed but inactive', { status: { squaremap_running: false } }],
  ['stopped workspace', { state: 'STOPPED' }],
  ['stopping instance', { status: { instance_state: 'stopping' } }],
  ['recovery required', { recovery: true }],
]) {
  test(`selected chunk: no render action for ${reason}`, async t => {
    const { button, mutations } = await selectChunk(t, opts);
    assert.equal(await button.count(), 0);
    assert.deepEqual(mutations, []);
  });
}

test('cancel makes no request; confirm posts the selected dimension and chunk and displays the receipt', async t => {
  const { page, button, mutations, sendLines } = await selectChunk(t, { reply: { json: {
    success: true, output: ['render accepted', 'job queued'], result: 7, output_truncated: true,
  } } });
  const dialog = page.getByRole('dialog');
  await button.click();
  assert.ok((await dialog.innerText()).includes(`${dimension} (-1, -2)`));
  await dialog.getByRole('button', { name: '取消', exact: true }).click();
  await dialog.waitFor({ state: 'hidden' });
  assert.deepEqual(mutations, []);
  await button.click();
  await dialog.getByRole('button', { name: '确认渲染', exact: true }).click();
  const receipt = dialog.getByRole('status').filter({ hasText: 'render accepted' });
  await receipt.waitFor();
  assert.match(await receipt.innerText(), /render accepted\s+job queued/);
  assert.match(await receipt.innerText(), /返回值.*7/);
  assert.match(await receipt.innerText(), /截断/);
  sendLines(['[squaremap] render progress 50%', 'unrelated chat']);
  await dialog.getByText('[squaremap] render progress 50%', { exact: true }).waitFor();
  assert.doesNotMatch(await dialog.innerText(), /stale progress|unrelated chat/);
  assert.deepEqual(mutations, expected);
});

for (const [reason, reply, message] of [
  ['failed command', { json: { success: false, output: ['command refused'], result: 0, output_truncated: false } }, 'command refused'],
  ['HTTP rejection', { status: 409, json: { message: 'instance no longer running' } }, 'instance no longer running'],
]) {
  test(`confirmed render surfaces ${reason}`, async t => {
    const { page, button, mutations } = await selectChunk(t, { reply });
    await button.click();
    await page.getByRole('dialog').getByRole('button', { name: '确认渲染', exact: true }).click();
    await page.getByRole('dialog').getByRole('alert').filter({ hasText: message }).waitFor();
    assert.deepEqual(mutations, expected);
  });
}
