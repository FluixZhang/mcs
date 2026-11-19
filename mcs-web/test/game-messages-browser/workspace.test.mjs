// Run separately: PLAYWRIGHT_PATH=<module> CHROMIUM_EXECUTABLE_PATH=<binary> node --test test/game-messages-browser/workspace.test.mjs
import test from 'node:test';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';
import { createServer } from 'vite';
const require = createRequire(import.meta.url);
const root = fileURLToPath(new URL('../../', import.meta.url));

test('real-time view, right-hand archive switch, rich text, configuration and literal say', async t => {
  const {chromium} = require(process.env.PLAYWRIGHT_PATH || 'playwright');
  const vite = await createServer({ root, logLevel:'error', server:{host:'127.0.0.1',port:0} });
  await vite.listen(); t.after(() => vite.close());
  const browser = await chromium.launch({executablePath:process.env.CHROMIUM_EXECUTABLE_PATH});
  t.after(() => browser.close());
  const page = await browser.newPage({viewport:{width:1440,height:900}});
  page.setDefaultTimeout(6000);
  const errors=[]; page.on('pageerror', e=>errors.push(e.message));
  const current='1700000001000', old='1700000000000'; let sent, saved;
  let cfg={retention_runs:10,max_total_bytes:104857600,batch_interval_ms:1000};
  await page.routeWebSocket('**/messages/ws*', () => {});
  await page.route('**/api/instances/fixture/messages**', async route => {
    const request=route.request(), url=new URL(request.url()); let json;
    if(url.pathname.endsWith('/config')) {
      if(request.method()==='PUT') { saved=request.postDataJSON(); cfg=saved; json={config:cfg,effective:'next_run'}; } else json=cfg;
    } else if(url.pathname.endsWith('/runs')) json={runs:[current,old].map(run_id=>({run_id,size_bytes:128})),current_run_id:current};
    else if(request.method()==='POST') { sent=request.postDataJSON(); json={accepted:true}; }
    else {
      const run=url.searchParams.get('run_id') || current;
      const msg={type:'chat',source:'bridge',timestamp_ms:Number(run),player_name:'Alex',text:run===old?'§a历史消息':'实时聊天'};
      json={instance_id:'fixture',run_id:run,batches:[{run_id:run,sequence:1,messages:[msg],dropped:0}],next_after:1,status:{connected:true,supported:true,run_id:current,dropped:0,storage_failed:false,capabilities:['event_chat']}};
    }
    await route.fulfill({json});
  });
  await page.goto(`http://127.0.0.1:${vite.httpServer.address().port}/test/game-messages-browser/fixture.html`);
  await page.getByText('实时聊天',{exact:true}).waitFor();
  const list=page.getByRole('complementary'), log=page.getByRole('log');
  assert.ok((await list.boundingBox()).x > (await log.boundingBox()).x, 'archive list should be on the right');
  await page.getByRole('button',{name:new RegExp(old)}).click();
  const line=page.getByText('历史消息',{exact:true}); await line.waitFor();
  assert.equal(await line.evaluate(el=>getComputedStyle(el).color),'rgb(85, 255, 85)');
  assert.equal(await page.locator('#game-message-input').count(),0);
  await page.getByRole('button',{name:/实时消息/}).click();
  await page.locator('#game-message-input').fill('/not_a_command');
  await page.getByRole('button',{name:'发送',exact:true}).click();
  await page.waitForFunction(()=>document.querySelector('#game-message-input')?.value==='');
  assert.deepEqual(sent,{message:'/not_a_command'});
  await page.getByRole('button',{name:'设置',exact:true}).click();
  const dialog=page.getByRole('dialog'); const fields=dialog.getByRole('spinbutton');
  assert.equal(await fields.nth(0).inputValue(),'10'); assert.equal(await fields.nth(1).inputValue(),'100');
  await fields.nth(0).fill('3'); await dialog.getByRole('button',{name:/保存/}).click();
  await dialog.waitFor({state:'hidden'}); assert.equal(saved.retention_runs,3); assert.equal(saved.max_total_bytes,104857600);
  assert.deepEqual(errors,[]);
});
