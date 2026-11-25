import test from 'node:test';
import assert from 'node:assert/strict';
import { setTimeout as delay } from 'node:timers/promises';
import { startHarness } from '../file-manager-browser/harness.mjs';

let harness;
test.before(async () => {
  harness = await startHarness();
});
test.after(async () => {
  await harness?.close();
});
const zeros = '00'.repeat(128);
async function waitForRequest(predicate) {
  const deadline = Date.now() + 5000;
  while (!predicate()) {
    assert.ok(Date.now() < deadline, 'expected request did not arrive');
    await delay(10);
  }
}
async function fixture(t, tile, occupancy, def = 4) {
  const session = await harness.openSession();
  t.after(() => session.close());
  const { page } = session;
  await page.route('**/api/**', async (route) => {
    const url = new URL(route.request().url()),
      p = url.pathname;
    assert.equal(route.request().method(), 'GET');
    if (p.endsWith('/world/status'))
      return route.fulfill({
        json: {
          instance_state: 'stopped',
          dimensions: [
            { id: 'minecraft:overworld', disk_path: 'world', map_name: 'main' },
            { id: 'disk:only', disk_path: 'world/dimensions/disk/only', map_name: null },
            { id: 'map:only', disk_path: null, map_name: 'main' },
          ],
        },
      });
    if (p.endsWith('/main/settings'))
      return route.fulfill({ json: { zoom: { max: 4, def }, spawn: { x: 128, z: 128 } } });
    if (p.endsWith('/map/settings')) return route.fulfill({ json: { worlds: [] } });
    if (p.endsWith('/markers')) return route.fulfill({ json: [] });
    if (p.includes('/tiles/')) return tile(route);
    if (p.endsWith('/world/occupancy')) return occupancy(route, url.searchParams);
    throw new Error(`Unexpected request: ${p}`);
  });
  await page.goto(
    new URL('/test/world-coverage-browser/fixture.html' + (def === 0 ? '?wide' : ''), harness.baseUrl).href,
    {
      waitUntil: 'domcontentloaded',
    },
  );
  await page.getByRole('switch', { name: '网格' }).uncheck();
  const coverage = page.getByRole('switch', { name: '区块分布', exact: true });
  assert.equal(await coverage.isChecked(), false);
  await coverage.check();
  await page.mouse.move(0, 0);
  return page;
}
// Sample the composited map, not just labels or component state.
async function pixels(page, points) {
  const png = await page.locator('.world-map').screenshot();
  return page.evaluate(
    async ([base64, points]) => {
      const img = new Image();
      img.src = `data:image/png;base64,${base64}`;
      await img.decode();
      const canvas = document.createElement('canvas');
      canvas.width = img.width;
      canvas.height = img.height;
      const ctx = canvas.getContext('2d');
      ctx.drawImage(img, 0, 0);
      return points.map(([x, y]) => Array.from(ctx.getImageData(x, y, 1, 1).data.slice(0, 3)));
    },
    [png.toString('base64'), points],
  );
}
const bg = [23, 30, 25];

test('disk coverage above opaque and transparent terrain, missing, pending and failed tiles', async (t) => {
  let reply,
    requests = 0;
  const page = await fixture(
    t,
    (route) => {
      requests++;
      reply = (opts) => route.fulfill(opts);
    },
    (route) => route.fulfill({ json: { present: '05' + zeros.slice(2), invalid: '08' + zeros.slice(2) } }),
  );
  await page.locator('.world-disk-mask path[data-kind="present"]').waitFor();
  const points = [
    [5, 5],
    [8, 7],
    [23, 5],
  ];
  const pending = await pixels(page, points);
  assert.notDeepEqual(pending[2], bg);
  await reply({ status: 404 });
  await page.locator('.world-tile[data-kind="missing"]').waitFor();
  const [gray, stripe, empty] = await pixels(page, points);
  assert.equal(gray[0], gray[2]);
  assert.equal(stripe[0], stripe[2]);
  assert.notDeepEqual(gray, stripe);
  assert.deepEqual(empty, bg);
  const refresh = page.getByRole('button', { name: '刷新世界和地图' });
  async function refreshAndReply(n, opts, kind) {
    await refresh.click();
    await page.waitForFunction(() => document.querySelector('.world-tile')?.dataset.kind === 'loading');
    await waitForRequest(() => requests >= n);
    await reply(opts);
    await page.locator(`.world-tile[data-kind="${kind}"]`).waitFor();
  }
  await refreshAndReply(2, { status: 503 }, 'unavailable');
  assert.notDeepEqual((await pixels(page, points))[2], bg);
  await refreshAndReply(3, { contentType: 'image/png', body: 'corrupt png' }, 'unavailable');
  const red = await page.evaluate(() => {
    const c = document.createElement('canvas');
    c.width = 512;
    c.height = 1;
    const ctx = c.getContext('2d');
    ctx.fillStyle = '#f00';
    ctx.fillRect(16, 0, 496, 1);
    return c.toDataURL().split(',')[1];
  });
  await refreshAndReply(4, { contentType: 'image/png', body: Buffer.from(red, 'base64') }, 'ready');
  await page.locator('.world-disk-mask path[data-kind="present"]').waitFor();
  const samples = [...points, [37, 5], [40, 7], [53, 5]];
  const [clearSave, clearStripe, dimmed, saved, stripeOnPng, invalid] = await pixels(page, samples);
  assert.notDeepEqual(clearSave, bg);
  assert.notDeepEqual(clearSave, clearStripe, 'transparent PNG still shows hatching');
  assert.notDeepEqual(saved, stripeOnPng, 'saved hatching visible on solid red terrain');
  assert.ok(saved[0] > saved[1] && stripeOnPng[0] > stripeOnPng[1], 'terrain still visible through hatching');
  assert.ok(dimmed[0] > 80 && dimmed[0] < 180, 'empty terrain clearly darkened');
  assert.ok(invalid[0] > 230 && invalid[1] > 45 && invalid[1] < 85, 'invalid overlay is red');
  const toggle = page.getByRole('switch', { name: '区块分布', exact: true });
  await toggle.focus();
  await page.keyboard.press('Space');
  assert.ok(!(await toggle.isChecked()));
  assert.deepEqual(await pixels(page, samples), [bg, bg, ...samples.slice(2).map(() => [255, 0, 0])]);
  await page.keyboard.press('Space');
  assert.ok(await toggle.isChecked());
  await page.locator('.world-disk-mask path[data-kind="present"]').waitFor();
  assert.deepEqual(await pixels(page, samples), [
    clearSave,
    clearStripe,
    dimmed,
    saved,
    stripeOnPng,
    invalid,
  ]);
});

test('disk-only dimension needs no tiles; failed, pending and unmapped disk evidence stays unknown', async (t) => {
  const pending = [],
    diskReads = [];
  const page = await fixture(
    t,
    (route) => route.fulfill({ status: 404 }),
    (route, q) => {
      diskReads.push(q.get('dimension'));
      if (q.get('dimension') === 'disk:only' && q.get('rx') === '0' && q.get('rz') === '0') {
        pending.push(route);
        return;
      }
      return route.fulfill({ json: { present: zeros, invalid: zeros } });
    },
  );
  const dims = page.getByLabel('维度', { exact: true });
  await dims.selectOption('disk:only');
  await page.getByText('暂无 squaremap 瓦片', { exact: true }).waitFor();
  await page.getByRole('switch', { name: '区块分布', exact: true }).check();
  assert.equal(await page.locator('.world-tile').count(), 0);
  assert.notDeepEqual(await pixels(page, [[140, 140]]), [bg]);
  await waitForRequest(() => pending.length > 0);
  await pending[0].fulfill({ status: 404 }); // region absence would be a successful zero bitmap
  await page.getByText('区块分布读取中…').waitFor({ state: 'hidden' });
  assert.equal(await page.getByText('部分区块分布不可读').count(), 0);
  assert.notDeepEqual(await pixels(page, [[140, 140]]), [bg]);
  for (let i = 0; i < 4; i++) await page.getByRole('button', { name: '缩小' }).click();
  await page.getByText('仅检查中心区域，外围分布未知').waitFor();
  await page.locator('.world-disk-mask [data-kind="unchecked"]').waitFor();
  assert.notDeepEqual(await pixels(page, [[12, 12]]), [bg]);
  await dims.selectOption('map:only');
  await page.getByRole('switch', { name: '区块分布', exact: true }).check();
  await page.getByText('无关联存档，区块分布未知').waitFor();
  await page.locator('.world-tile[data-kind="missing"]').waitFor();
  assert.notDeepEqual(await pixels(page, [[140, 140]]), [bg]);
  assert.ok(!diskReads.includes('map:only'));
});

test('common viewport starts with readable coverage, then checks only 16 central regions when zoomed out', async (t) => {
  const calls = [];
  const page = await fixture(
    t,
    (route) => route.fulfill({ status: 404 }),
    (route, q) => {
      calls.push([Number(q.get('rx')), Number(q.get('rz'))]);
      return route.fulfill({ json: { present: '01' + zeros.slice(2), invalid: zeros } });
    },
    0,
  );
  await page.locator('.world-disk-mask [data-kind="present"]').first().waitFor({ state: 'attached' });
  assert.equal(await page.locator('[data-kind="unchecked"]').count(), 0);
  assert.ok(calls.length > 0 && calls.length <= 16);
  const map = page.locator('.world-map');
  const [width, height] = await map.evaluate((el) => [el.clientWidth, el.clientHeight]);
  assert.equal(width, 1024);
  assert.equal(height, 640);
  // Default framing puts region 0,0 and its first saved slot in view. Verify real pixels.
  const pos = await page.locator('path[data-kind="present"]').evaluateAll((paths) => {
    return paths
      .map((p) => p.getBoundingClientRect())
      .find((r) => r.x > 10 && r.y > 120 && r.x < 900 && r.y < 600)
      ?.toJSON();
  });
  assert.ok(pos && pos.width >= 8, 'individual chunks legible at the initial zoom');
  const bounds = await map.boundingBox();
  const x = Math.floor(pos.x - bounds.x),
    y = Math.floor(pos.y - bounds.y);
  assert.notDeepEqual(await pixels(page, [[x + 2, y + 2]]), [bg]);
  assert.deepEqual(await pixels(page, [[x + Math.ceil(pos.width) + 2, y + 2]]), [bg]);
  for (let n = 0; n < 4; n++) {
    const button = page.getByRole('button', { name: '缩小' });
    if (await button.isEnabled()) await button.click();
  }
  await page.getByText('仅检查中心区域，外围分布未知').waitFor();
  calls.length = 0;
  await page.getByRole('button', { name: '刷新世界和地图' }).click();
  await waitForRequest(() => calls.length >= 16);
  await delay(250);
  assert.equal(calls.length, 16);
  assert.ok(calls.some(([rx, rz]) => rx === 0 && rz === 0));
  assert.ok(!(await map.getByText(/放大/).count()));
});
