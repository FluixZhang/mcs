import test from 'node:test';
import assert from 'node:assert/strict';
import { startHarness } from '../file-manager-browser/harness.mjs';

test('compatibility matrix switches releases, compares loaders and discloses cell conditions', async () => {
  const harness = await startHarness();
  try {
    const session = await harness.openSession({ viewport: { width: 390, height: 844 } });
    try {
      const { page } = session;
      await page.goto(new URL('/test/compatibility-browser/fixture.html', harness.baseUrl).href);
      const picker = page.getByRole('combobox', { name: /MC 版本/ });
      await picker.selectOption('1.20.5');
      const table = page.getByRole('table', { name: /1\.20\.5/ });
      assert.deepEqual(await table.getByRole('columnheader').allTextContents(), ['实例功能', 'Forge', 'Fabric', 'NeoForge']);
      const cell = table.getByRole('button', { name: / · Forge：不支持$/ }).first();
      await cell.click();
      assert.equal(await cell.getAttribute('aria-expanded'), 'true');
      await picker.selectOption('26.3');
      const latest = page.getByRole('table', { name: /26\.3/ });
      await latest.waitFor();
      assert.equal(await latest.locator('[aria-expanded=true]').count(), 0);
      assert.ok(await latest.getByRole('button', { name: / · Forge：支持$/ }).count() > 0);
      const range = await picker.locator('optgroup[label="结论相同的连续版本"] option').first().getAttribute('value');
      assert.ok(range);
      await picker.selectOption(range);
      const rangedTable = page.getByRole('table', { name: `MC ${range} 各加载器的实例功能支持情况` });
      await rangedTable.getByRole('button').first().click();
      for (const mc of range.split('–')) assert.ok(await rangedTable.getByText(`MC ${mc}：`, { exact: false }).isVisible());
      assert.deepEqual(session.pageErrors, []);
    } finally { await session.close(); }
  } finally { await harness.close(); }
});
