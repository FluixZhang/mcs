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

async function waitForMaskReady(page) {
  await page.waitForFunction(() => {
    const el = document.querySelector('.world-disk-mask');
    return el && el.dataset.indexState === 'ready' && el.dataset.loading === 'false';
  });
}

async function fixture(t, { tile, regions, batch, def = 4 }) {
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
    if (p.endsWith('/world/regions')) return regions(route, url.searchParams);
    if (p.endsWith('/world/occupancy/batch')) return batch(route, url.searchParams);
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
  const page = await fixture(t, {
    tile: (route) => {
      requests++;
      reply = (opts) => route.fulfill(opts);
    },
    regions: (route) => route.fulfill({ json: { regions: [[0, 0]], truncated: false } }),
    batch: (route, q) => {
      const items = q
        .get('coords')
        .split(';')
        .map((c) => {
          const [rx, rz] = c.split(',').map(Number);
          return {
            rx,
            rz,
            status: 'ok',
            present: rx === 0 && rz === 0 ? '05' + zeros.slice(2) : zeros,
            invalid: rx === 0 && rz === 0 ? '08' + zeros.slice(2) : zeros,
          };
        });
      return route.fulfill({ json: { items } });
    },
  });
  await waitForMaskReady(page);
  const points = [
    [5, 5],
    [8, 7],
    [23, 5],
  ];
  const pending = await pixels(page, points);
  assert.notDeepEqual(pending[2], bg);
  await reply({ status: 404 });
  await page.locator('.world-tile[data-kind="missing"]').waitFor();
  const [absentChunk, , empty] = await pixels(page, points);
  // Missing tile renders disk-only saved chunks in clean terrain green (G > R and G > B).
  assert.ok(absentChunk[1] > absentChunk[0] && absentChunk[1] > absentChunk[2], 'disk-only saved chunk is terrain green');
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
  await waitForMaskReady(page);
  await delay(180); // allow 140ms tile fade-in animation to complete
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
  await waitForMaskReady(page);
  assert.deepEqual(await pixels(page, samples), [
    clearSave,
    clearStripe,
    dimmed,
    saved,
    stripeOnPng,
    invalid,
  ]);
});

test('disk-only dimension needs no tiles, isolates bad regions, and never applies a viewport cutout mask', async (t) => {
  const pending = [],
    diskReads = [];
  const page = await fixture(t, {
    tile: (route) => route.fulfill({ status: 404 }),
    regions: (route, q) => {
      diskReads.push(q.get('dimension'));
      return route.fulfill({
        json: {
          regions: [
            [0, 0],
            [-1, 0],
          ],
          truncated: false,
        },
      });
    },
    batch: (route, q) => {
      diskReads.push(q.get('dimension'));
      if (q.get('dimension') === 'disk:only') {
        pending.push({ route, coords: q.get('coords') });
        return;
      }
      return route.fulfill({ json: { items: [] } });
    },
  });
  const dims = page.getByLabel('维度', { exact: true });
  await dims.selectOption('disk:only');
  await page.getByText('暂无 squaremap 瓦片', { exact: true }).waitFor();
  await page.getByRole('switch', { name: '区块分布', exact: true }).check();
  assert.equal(await page.locator('.world-tile').count(), 0);
  await waitForRequest(() => pending.length > 0);
  // Report (0,0) as unreadable error and (-1,0) as valid saved terrain.
  await pending[0].route.fulfill({
    json: {
      items: [
        { rx: 0, rz: 0, status: 'error' },
        { rx: -1, rz: 0, status: 'ok', present: 'ff'.repeat(128), invalid: zeros },
      ],
    },
  });
  await page.getByText('区块分布读取中…').waitFor({ state: 'hidden' });
  await waitForMaskReady(page);
  // (0,0) occupies bottom-right quadrant ([128..256, 128..256]) and must stay unknown (purple),
  // while (-1,0) occupies bottom-left quadrant ([0..128, 128..256]) and renders terrain green.
  const [badRegionPx, goodRegionPx, emptyCornerPx] = await pixels(page, [
    [140, 140],
    [60, 140],
    [12, 12],
  ]);
  assert.notDeepEqual(badRegionPx, bg);
  assert.ok(goodRegionPx[1] > goodRegionPx[0] && goodRegionPx[1] > goodRegionPx[2], 'valid region renders green');
  assert.deepEqual(emptyCornerPx, bg, 'non-existent region stays clean background without purple mask');

  // Zoom all the way out: NO central cutout mask or "仅检查中心区域" notice appears.
  for (let i = 0; i < 6; i++) {
    const btn = page.getByRole('button', { name: '缩小' });
    if (await btn.isEnabled()) await btn.click();
  }
  await delay(100);
  assert.equal(await page.getByText('仅检查中心区域，外围分布未知').count(), 0);
  assert.equal(await page.locator('[data-kind="unchecked"]').count(), 0);
  assert.deepEqual(await pixels(page, [[12, 12]]), [bg], 'outer empty space has no dynamic viewport mask');

  await dims.selectOption('map:only');
  await page.getByRole('switch', { name: '区块分布', exact: true }).check();
  await page.getByText('无关联存档，区块分布未知').waitFor();
  await page.locator('.world-tile[data-kind="missing"]').waitFor();
  assert.notDeepEqual(await pixels(page, [[140, 140]]), [bg]);
  assert.ok(!diskReads.includes('map:only'));
});

test('wide zoomed-out world loads all >16 regions via batch without central mask and supports fit-to-regions', async (t) => {
  // 25 regions in a 5x5 grid spanning [-2..2, -2..2].
  const allRegions = [];
  for (let rz = -2; rz <= 2; rz++) {
    for (let rx = -2; rx <= 2; rx++) allRegions.push([rx, rz]);
  }
  const batchCalls = [];
  const loadedCoords = new Set();
  const page = await fixture(t, {
    tile: (route) => route.fulfill({ status: 404 }),
    regions: (route) => route.fulfill({ json: { regions: allRegions, truncated: false } }),
    batch: (route, q) => {
      const coords = q.get('coords').split(';');
      batchCalls.push(coords.length);
      const items = coords.map((c) => {
        loadedCoords.add(c);
        const [rx, rz] = c.split(',').map(Number);
        return { rx, rz, status: 'ok', present: 'ff'.repeat(128), invalid: zeros };
      });
      return route.fulfill({ json: { items } });
    },
    def: 0,
  });
  await waitForMaskReady(page);
  assert.equal(await page.locator('[data-kind="unchecked"]').count(), 0);
  assert.equal(await page.getByText('仅检查中心区域，外围分布未知').count(), 0);

  const map = page.locator('.world-map');
  const [width, height] = await map.evaluate((el) => [el.clientWidth, el.clientHeight]);
  assert.equal(width, 1024);
  assert.equal(height, 640);

  // Fit all 25 saved regions into view and verify every single one is loaded in a single batch (<= 64).
  await page.getByRole('button', { name: '适配已保存区域' }).click();
  await waitForRequest(() => loadedCoords.size === 25);
  await waitForMaskReady(page);
  assert.equal(loadedCoords.size, 25, 'all 25 regions loaded, no 16-region cap');
  assert.ok(batchCalls.length <= 3, 'regions fetched in batches, not 25 individual calls');

  // Zoom all the way out to zoom 0 and confirm outer region (-2, -2) renders green while empty corner is clean bg.
  for (let n = 0; n < 4; n++) {
    const button = page.getByRole('button', { name: '缩小' });
    if (await button.isEnabled()) await button.click();
  }
  await waitForMaskReady(page);
  assert.equal(await page.getByText('仅检查中心区域，外围分布未知').count(), 0);
  // At zoom 0 centered at (256, 256), scale = 1/16, 1 region = 32px.
  // Region (-2, -2) is at x = (-1024 - (256 - 8192)) / 16 = 432px, y = (-1024 - (256 - 5120)) / 16 = 240px.
  // Far top-left corner (12, 12) is outside all 25 regions and must be clean background.
  const [outerRegionPx, emptyFarCornerPx] = await pixels(page, [
    [448, 256],
    [12, 12],
  ]);
  assert.ok(outerRegionPx[1] > outerRegionPx[0] && outerRegionPx[1] > outerRegionPx[2], 'outer region beyond 4x4 still renders terrain green');
  assert.deepEqual(emptyFarCornerPx, bg, 'empty far area stays clean background');
});
