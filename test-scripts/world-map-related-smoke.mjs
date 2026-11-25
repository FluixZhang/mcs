// Read-only browser acceptance against the private Fabric fixture and release binary.
import assert from 'node:assert/strict';

export async function verifyRelated({ origin, id, cookie, session, chromium }) {
  const api = `/api/instances/${id}`;
  const get = async url => {
    const r = await fetch(origin + url, { headers: cookie });
    assert.equal(r.status, 200, url);
    return r.json();
  };
  const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH, args: ['--no-sandbox', '--disable-dev-shm-usage'] });
  try {
    const ctx = await browser.newContext({ viewport: { width: 1920, height: 1080 } });
    await ctx.addCookies([session]);
    await ctx.addInitScript(id => localStorage.setItem('mcs.selectedInstanceId', id), id);
    const page = await ctx.newPage(), errors = [];
    page.on('pageerror', e => errors.push(e.message));
    await page.goto(origin);
    await page.getByRole('button', { name: '世界管理', exact: true }).click();
    const map = page.getByRole('region', { name: '维度地图', exact: true });
    await map.locator('.world-tile img').first().waitFor({ state: 'attached' });
    for (const [storage, label] of [['poi','查看关联 POI'], ['entities','查看关联实体']]) {
      const entry = await get(`${api}/world/region?dimension=minecraft%3Aoverworld&rx=0&rz=0&storage=${storage}`);
      assert.ok(entry.path.endsWith(`/${storage}/r.0.0.mca`));
      const index = await get(`${api}/files/nbt?${new URLSearchParams({ path: entry.path, expected_revision: entry.revision })}`);
      const nearest = index.chunks.filter(c => c.valid).map(({slot}) => ({ slot, x: (slot % 32) * 16 + 8, z: (slot >> 5) * 16 + 8 }))
        .sort((a, b) => Math.hypot(a.x - 16, a.z) - Math.hypot(b.x - 16, b.z))[0];
      assert.ok(nearest, `expected populated ${storage} in the Fabric fixture`);
      const box = await map.boundingBox();
      await map.click({ position: { x: box.width / 2 + nearest.x - 16, y: box.height / 2 + nearest.z } });
      const load = page.waitForResponse(r => {
        const u = new URL(r.url());
        return u.pathname.endsWith('/nbt') && u.searchParams.get('path') === entry.path && u.searchParams.get('chunk') === String(nearest.slot);
      });
      await page.getByRole('button', { name: label, exact: true }).click();
      const response = await load;
      assert.equal(response.status(), 200);
      const dlg = page.getByRole('dialog');
      await dlg.getByText('DataVersion', { exact: true }).first().waitFor();
      assert.ok((await dlg.getByRole('heading').first().innerText()).includes(`${storage}/r.0.0.mca`));
      assert.match(await dlg.getByRole('heading').first().innerText(), new RegExp(`槽位\\s*${nearest.slot}(?:\\D|$)`));
      await page.keyboard.press('Escape');
      await dlg.waitFor({ state: 'hidden' });
      console.log(`PASS: ${entry.path}, slot ${nearest.slot}: real NBT displayed`);
    }
    assert.deepEqual(errors, []);
  } finally { await browser.close(); }
}
