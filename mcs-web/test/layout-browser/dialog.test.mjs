import test from 'node:test';
import assert from 'node:assert/strict';
import { startHarness } from '../file-manager-browser/harness.mjs';

test('dialog dimensions are customizable; only content scrolls at either viewport size', async t => {
  const harness = await startHarness();
  t.after(() => harness.close());
  for (const viewport of [{width: 1000, height: 720}, {width: 390, height: 400}]) {
    const session = await harness.openSession({viewport});
    try {
      const {page} = session;
      await page.goto(new URL('/test/layout-browser/dialog.html', harness.baseUrl).href);
      const opener = page.getByRole('button', {name:'打开'});
      await opener.click();
      const dialog = page.getByRole('dialog', {name:'示例对话框'});
      const header = dialog.locator('header'), footer = dialog.locator('footer');
      const bounds = await dialog.boundingBox(), top = await header.boundingBox(), bottom = await footer.boundingBox();
      assert.equal(bounds.width, Math.min(640, viewport.width - 32));
      assert.equal(bounds.height, Math.min(420, viewport.height - 32));
      assert.equal(top.height, 56);
      assert.equal(await header.locator('h2').evaluate(el => getComputedStyle(el).fontSize), '18px');
      assert.equal((await footer.locator('button').boundingBox()).height, 32);
      await dialog.getByRole('textbox').fill('保留输入');
      await header.getByRole('button', {name:'最小化示例对话框'}).click();
      await dialog.waitFor({state:'hidden'});
      assert.ok(await opener.evaluate(el => el === document.activeElement));
      await opener.click();
      assert.equal(await dialog.getByRole('textbox').inputValue(), '保留输入');
      await dialog.getByRole('button', {name:'查看详情'}).click();
      const detail = page.getByRole('dialog', {name:'嵌套示例'});
      await detail.getByRole('button', {name:'最小化嵌套示例'}).click();
      await opener.click();
      await detail.getByRole('button', {name:'关闭嵌套示例'}).click(); // restored above its parent
      await detail.waitFor({state:'hidden'});
      assert.ok(await dialog.locator('.mc-dialog-body').evaluate(el => { el.scrollTop = el.scrollHeight; return el.scrollTop > 0; }));
      assert.deepEqual(await header.boundingBox(), top);
      assert.deepEqual(await footer.boundingBox(), bottom);
      await footer.getByRole('button', {name:'关闭'}).click();
      assert.ok(await opener.evaluate(el => el === document.activeElement));
    } finally { await session.close(); }
  }
});
