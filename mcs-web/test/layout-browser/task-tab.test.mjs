import test from 'node:test';
import assert from 'node:assert/strict';
import {startHarness} from '../file-manager-browser/harness.mjs';

test('a refresh returns to the selected instance and operation page without resubmitting work', async t => {
  const harness = await startHarness(); t.after(() => harness.close());
  const session = await harness.openSession(); t.after(() => session.close());
  const {page} = session, mutations = [];
  await page.route(/^https:\/\/fonts\.googleapis\.com\//, route => route.fulfill({contentType:'text/css',body:''}));
  await page.routeWebSocket('**/api/**', () => {});
  await page.route('**/api/**', route => {
    const path = new URL(route.request().url()).pathname;
    if (route.request().method() !== 'GET') mutations.push(path);
    if (path.endsWith('/mods/upgrades')) return route.fulfill({body:'null',contentType:'application/json'});
    const json = path === '/api/instances' ? [{metadata:{id:'sample',name:'示例',state:'stopped',loader:'fabric',mc_version:'1.21'}}]
      : path.endsWith('/mods') ? {mods:[],loader:'fabric',mc_version:'1.21',counts:{total:0,pending:0,synced:0}}
      : path.endsWith('/mods/sync') ? {} : {items:[],tasks:[],total_bytes:0};
    return route.fulfill({json});
  });
  await page.route('**/api/auth/me', route => route.fulfill({json:{sub:'fixture',username:'operator'}}));
  await page.goto(new URL('/', harness.baseUrl).href);
  for (const name of ['模组管理','备份管理']) {
    await page.getByRole('navigation',{name:'实例管理'}).getByRole('button',{name,exact:true}).click();
    await page.getByRole('heading',{name,exact:true}).waitFor();
    await page.reload();
    await page.getByRole('heading',{name,exact:true}).waitFor();
    await page.getByRole('button',{name:'切换实例：示例'}).waitFor();
    if (name === '模组管理') {
      await page.getByRole('button', {name:'添加模组', exact:true}).click();
      await page.getByRole('dialog').getByRole('button', {name:/上传本地文件/}).click();
      const upload = page.getByRole('dialog', {name:'上传模组'});
      await upload.locator('input[type=file]').setInputFiles({name:'fixture.jar',mimeType:'application/java-archive',buffer:Buffer.from('fixture')});
      await upload.locator('header').getByRole('button', {name:/最小化/}).click();
      const nav = page.getByRole('navigation',{name:'实例管理'});
      await nav.getByRole('button',{name:'备份管理',exact:true}).click();
      await page.getByRole('heading',{name:'备份管理',exact:true}).waitFor();
      assert.equal(await page.locator('dialog[open]').count(), 0);
      assert.equal(await page.locator('input[type=file]').evaluateAll(els => els.filter(el => el.files?.[0]?.name === 'fixture.jar').length), 1, 'minimized upload stayed mounted on the backups tab');
      await nav.getByRole('button',{name:'模组管理',exact:true}).click();
      await page.getByRole('button',{name:/添加模组.*继续/}).click();
      assert.equal(await upload.locator('input[type=file]').evaluate(el => el.files[0].name), 'fixture.jar');
      await upload.locator('header').getByRole('button',{name:/关闭/}).click();
    }
  }
  assert.deepEqual(mutations, []);
  assert.deepEqual(session.pageErrors, []);
});
