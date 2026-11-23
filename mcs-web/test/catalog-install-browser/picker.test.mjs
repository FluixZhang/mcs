import test from 'node:test';
import assert from 'node:assert/strict';
import {createRequire} from 'node:module';
import {fileURLToPath} from 'node:url';
import {createServer} from 'vite';

test('choose a compatible version on mobile without starting a download', async t => {
  const root = fileURLToPath(new URL('../../', import.meta.url));
  const vite = await createServer({root, configLoader:'runner', cacheDir:'/tmp/catalog-install-vite', logLevel:'error',server:{host:'127.0.0.1',port:0}});
  await vite.listen(); t.after(() => vite.close());
  const {chromium} = createRequire(import.meta.url)(process.env.PLAYWRIGHT_PATH || 'playwright');
  const browser = await chromium.launch({executablePath:process.env.CHROMIUM_EXECUTABLE_PATH,args:['--no-sandbox','--disable-dev-shm-usage']});
  t.after(() => browser.close());
  const page = await browser.newPage({viewport:{width:390,height:844}});
  const item = {version_id:'neo',name:'squaremap NeoForge',game_versions:['26.3'],loaders:['neoforge'],release_type:'release'};
  await page.route('**/api/**', async route => {
    const url = new URL(route.request().url());
    assert.equal(route.request().method(),'GET');
    if (url.pathname.endsWith('/versions')) {
      assert.equal(url.searchParams.get('game_version'),'26.3');
      assert.equal(url.searchParams.get('loader'),'neoforge');
      return route.fulfill({json:{versions:[item,{...item,version_id:'fabric',name:'squaremap Fabric',loaders:['fabric']}],pagination:{offset:0,limit:16,returned:2,total:2,has_more:false,max_reachable:null}}});
    }
    return route.fulfill({json:url.pathname.endsWith('/neo') ? item : {project_id:'squaremap',name:'squaremap'}});
  });
  await page.goto(`http://127.0.0.1:${vite.httpServer.address().port}/test/catalog-install-browser/fixture.html`);
  const choice = page.locator('article').filter({hasText:'squaremap NeoForge'});
  const details = choice.getByRole('button',{expanded:false});
  await details.focus(); await page.keyboard.press('Enter');
  await choice.getByText('版本信息',{exact:true}).waitFor();
  assert.equal(await page.locator('article').filter({hasText:'squaremap Fabric'}).getByRole('button',{name:'使用此版本'}).isDisabled(),true);
  await choice.getByRole('button',{name:'使用此版本'}).click();
  assert.deepEqual(await page.evaluate(()=>window.selected),{provider:'modrinth',project_id:'squaremap',version_id:'neo'});
});
