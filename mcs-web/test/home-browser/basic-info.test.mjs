// Run with PLAYWRIGHT_PATH and CHROMIUM_EXECUTABLE_PATH, like the other browser suites.
import test from 'node:test';
import { workspaceSnapshot } from '../workspace-snapshot.mjs';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';
import { createServer } from 'vite';

test('home edits instance identity, keeps lifecycle and JVM access, and retries only the failed field', async t => {
  const { chromium } = createRequire(import.meta.url)(process.env.PLAYWRIGHT_PATH || 'playwright');
  const vite = await createServer({root:fileURLToPath(new URL('../../', import.meta.url)),logLevel:'error',server:{host:'127.0.0.1',port:0}});
  await vite.listen(); t.after(() => vite.close());
  const browser = await chromium.launch({executablePath:process.env.CHROMIUM_EXECUTABLE_PATH}); t.after(() => browser.close());
  const page = await browser.newPage(); page.setDefaultTimeout(6000);
  const base = '/api/instances/fixture', writes = [];
  let name='Old name', hasIcon=false, rejectIcon=true, state='stopped';
  const png = Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+X2WQAAAAASUVORK5CYII=', 'base64');
  await page.routeWebSocket('**/api/**', () => {});
  await page.route('**/api/**', async route => {
    const req=route.request(), path=new URL(req.url()).pathname;
    if (req.method() !== 'GET') {
      writes.push([req.method(),path,req.headers()['x-mcs-request'],req.headers()['content-type'],req.postDataBuffer()]);
      if (req.method()==='PATCH') name=req.postDataJSON().name;
      else if (rejectIcon) return route.fulfill({status:409,json:{message:'icon unavailable'}});
      else hasIcon=true;
      return route.fulfill({status:204});
    }
    if (path==='/api/workspace/snapshot') return route.fulfill({json:workspaceSnapshot([{metadata:{id:'fixture',name,state,mc_version:'1.21'},icon_url:hasIcon?`${base}/icon`:null}])});
    if (path===`${base}/icon`) return route.fulfill({body:png,contentType:'image/png'});
    return route.fulfill({json:{items:[],running:0,blocked:0,cleanup_pending:0}});
  });
  await page.route('**/api/auth/me', route => route.fulfill({json:{sub:'fixture',username:'operator'}}));
  await page.goto(`http://127.0.0.1:${vite.httpServer.address().port}`);
  const edit=page.getByRole('button',{name:'编辑实例基本信息'}), dialog=page.getByRole('dialog');
  await edit.waitFor();
  assert.equal(await edit.textContent(),'');
  assert.equal(await edit.evaluate(e=>e.nextElementSibling.textContent.trim()),'启动');
  assert.equal(await page.getByRole('button',{name:'管理启动参数'}).count(),0);
  assert.equal(await page.locator('nav').getByRole('button',{name:'启动参数'}).count(),1);
  await edit.click();
  const field=dialog.getByLabel('显示名称'), save=dialog.getByRole('button',{name:'保存'});
  assert.equal(await field.inputValue(),name);
  await field.fill('   '); assert.ok(await save.isDisabled());
  await field.fill('discard'); await page.keyboard.press('Escape'); assert.equal(writes.length,0);
  await edit.click(); assert.equal(await field.inputValue(),name);
  await dialog.getByLabel('更换实例图标').setInputFiles({name:'unsafe.svg',mimeType:'image/svg+xml',buffer:Buffer.from('<svg/>')});
  assert.ok(await save.isDisabled()); assert.match(await dialog.getByRole('alert').textContent(),/PNG/);
  await field.fill('New display name');
  await dialog.getByLabel('更换实例图标').setInputFiles({name:'icon.png',mimeType:'image/png',buffer:png});
  await save.click(); await dialog.getByText(/名称已保存，但图标保存失败/).waitFor();
  rejectIcon=false; await save.click(); await dialog.waitFor({state:'hidden'});
  await page.locator('main').getByRole('heading',{name:'New display name',exact:true}).waitFor();
  await page.locator(`main img[src^="${base}/icon?v="]`).waitFor();
  assert.deepEqual(writes.map(w=>w.slice(0,4)),[['PATCH',base,'1','application/json'],['PUT',`${base}/icon`,'1','image/png'],['PUT',`${base}/icon`,'1','image/png']]);
  assert.deepEqual(JSON.parse(writes[0][4]),{name:'New display name'}); assert.deepEqual(writes[2][4],png);
  state='running'; await page.reload(); await page.getByRole('button',{name:'关停',exact:true}).waitFor();
  assert.equal(await edit.evaluate(e=>e.nextElementSibling.textContent.trim()),'关停');
  assert.ok(await page.getByRole('button',{name:'删除实例',exact:true}).isDisabled());
});
