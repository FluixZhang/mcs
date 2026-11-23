import test from 'node:test';
import assert from 'node:assert/strict';
import {createRequire} from 'node:module';
import {fileURLToPath} from 'node:url';
import {createServer} from 'vite';

async function fixture(t) {
  const root = fileURLToPath(new URL('../../', import.meta.url));
  const vite = await createServer({root, configLoader:'runner', cacheDir:'/tmp/catalog-install-vite', logLevel:'error',server:{host:'127.0.0.1',port:0}});
  await vite.listen(); t.after(() => vite.close());
  const {chromium} = createRequire(import.meta.url)(process.env.PLAYWRIGHT_PATH || 'playwright');
  const browser = await chromium.launch({executablePath:process.env.CHROMIUM_EXECUTABLE_PATH,args:['--no-sandbox','--disable-dev-shm-usage']});
  t.after(() => browser.close());
  const page = await browser.newPage({viewport:{width:390,height:844}});
  return {page, url:`http://127.0.0.1:${vite.httpServer.address().port}/test/catalog-install-browser/fixture.html`};
}

test('choose a compatible version on mobile without starting a download', async t => {
  const {page,url} = await fixture(t);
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
  await page.goto(url);
  assert.equal(await page.getByRole('button',{name:'模组介绍'}).getAttribute('aria-pressed'),'true');
  await page.getByRole('button',{name:'选择安装版本'}).click();
  const choice = page.locator('article').filter({hasText:'squaremap NeoForge'});
  const details = choice.getByRole('button',{expanded:false});
  await details.focus(); await page.keyboard.press('Enter');
  await choice.getByText('版本信息',{exact:true}).waitFor();
  assert.equal(await page.locator('article').filter({hasText:'squaremap Fabric'}).getByRole('button',{name:'使用此版本'}).isDisabled(),true);
  await choice.getByRole('button',{name:'使用此版本'}).click();
  assert.deepEqual(await page.evaluate(()=>window.selected),{provider:'modrinth',project_id:'squaremap',version_id:'neo'});
});

test('standalone catalog opens the description before all releases, without an instance or install action', async t => {
  const {page,url} = await fixture(t);
  const project = {project_id:'map', name:'Map', description:'Project introduction', description_format:'text', categories:[]};
  const release = {version_id:'older', name:'Older release', game_versions:['1.16'], loaders:['forge']};
  const pagination = {offset:0,limit:16,returned:1,total:1,has_more:false,max_reachable:null};
  let versionsRequested = false;
  await page.route('**/api/**', async route => {
    const req = route.request(), path = new URL(req.url());
    assert.equal(req.method(),'GET');
    assert.ok(path.pathname.startsWith('/api/catalog/mods/'));
    for (const key of ['game_version','game_versions','loader','loaders']) assert.equal(path.searchParams.has(key),false);
    if (path.pathname.endsWith('/capabilities')) return route.fulfill({json:{available:true,supported_fields:[],group_fields:[],category_modes:[],limits:{limit:16},loaders:[]}});
    if (path.pathname.endsWith('/filters')) return route.fulfill({json:{dictionary_errors:[],loaders:[],game_versions:[]}});
    if (path.pathname.endsWith('/search')) return route.fulfill({json:{hits:[project],pagination}});
    if (path.pathname.endsWith('/versions')) { versionsRequested = true; return route.fulfill({json:{versions:[release],pagination}}); }
    return route.fulfill({json:project});
  });
  await page.goto(url+'?global');
  await page.getByRole('button',{name:'Map',exact:true}).click();
  await page.getByText('Project introduction',{exact:true}).waitFor();
  assert.equal(versionsRequested,false);
  await page.getByRole('button',{name:'发布版本'}).click();
  await page.getByText('Older release',{exact:true}).waitFor();
  assert.equal(await page.locator('[data-install-version]').count(),0);
});
