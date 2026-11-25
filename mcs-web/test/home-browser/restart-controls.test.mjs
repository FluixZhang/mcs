import test from 'node:test';
import { workspaceSnapshot } from '../workspace-snapshot.mjs';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';
import { createServer } from 'vite';

test('home confirms both lifecycle actions; daily restart reads and persists instance settings', async t => {
  const { chromium } = createRequire(import.meta.url)(process.env.PLAYWRIGHT_PATH || 'playwright');
  const vite = await createServer({ root:fileURLToPath(new URL('../../', import.meta.url)), logLevel:'error', server:{host:'127.0.0.1',port:0} });
  await vite.listen(); t.after(() => vite.close());
  const browser = await chromium.launch({executablePath:process.env.CHROMIUM_EXECUTABLE_PATH}); t.after(() => browser.close());
  const page = await browser.newPage(); page.setDefaultTimeout(8000);
  const writes = [], base = '/api/instances/fixture';
  let state='stopped', conflict=false, pending=false, lateRead=null;
  const postGate=Promise.withResolvers();
  let settings = {enabled:false,time:'01:00',delay_seconds:0,delay_options:[10,30,60,300,600],timezone:'Asia/Shanghai'};
  await page.routeWebSocket('**/api/**', () => {});
  await page.route('**/api/**', async route => {
    const req=route.request(), path=new URL(req.url()).pathname;
    if(req.method()!=='GET') {
      writes.push([req.method(),path,req.headers()['x-mcs-request'],req.postDataJSON()]);
      if (path===`${base}/lifecycle-action`) {
        if (pending) await postGate.promise;
        return conflict ? route.fulfill({status:409,json:{message:'已有倒计时'}}) : route.fulfill({status:202,json:{operation_id:'test-op'}});
      }
      if(path===`${base}/restart-settings`) settings = {...settings,...req.postDataJSON()};
    }
    if(path===`${base}/operations/test-op`) return route.fulfill({json:{operation:{status:'finished'}}});
    if(path===`${base}/restart-settings`) {
      if (lateRead) {
        const gate=lateRead; gate.started.resolve(); await gate.release.promise;
        return route.fulfill({json:{...settings,delay_options:[90],delay_seconds:90}});
      }
      return route.fulfill({json:settings});
    }
    if(path==='/api/workspace/snapshot') return route.fulfill({json:workspaceSnapshot([{metadata:{id:'fixture',name:'Test server',state,mc_version:'1.21'}}])});
    return route.fulfill({json:{items:[],running:0,blocked:0,cleanup_pending:0}});
  });
  await page.route('**/api/auth/me', route => route.fulfill({json:{sub:'fixture',username:'operator'}}));
  await page.goto(`http://127.0.0.1:${vite.httpServer.address().port}`);
  const btn = name => page.getByRole('button',{name,exact:true});
  const dialog = page.getByRole('dialog');
  await btn('重启').waitFor(); assert.ok(await btn('重启').isDisabled());
  state='running'; await page.reload(); await btn('关停').waitFor();
  assert.equal(await btn('关停').evaluate(el=>el.nextElementSibling.textContent),'重启');
  // A GET completing after the original dialog closed cannot supply options to its successor.
  const gate={started:Promise.withResolvers(),release:Promise.withResolvers()}; lateRead=gate;
  await btn('重启').click(); await gate.started.promise; assert.ok(await btn('稍后重启').isDisabled());
  await btn('返回').click(); lateRead=null; await btn('关停').click(); await dialog.getByText('5 分钟',{exact:true}).waitFor();
  gate.release.resolve(); await btn('返回').click();
  await btn('关停').click(); await btn('返回').click(); assert.deepEqual(writes,[]);
  await btn('重启').click(); await dialog.getByText('5 分钟',{exact:true}).click();
  conflict=true; pending=true;
  await btn('稍后重启').evaluate(el => {el.click(); el.click();});
  await page.waitForFunction(() => [...document.querySelectorAll('button')].some(b=>b.textContent==='立刻重启' && b.disabled));
  await page.keyboard.press('Escape'); assert.ok(await dialog.isVisible());
  postGate.resolve(); pending=false; await dialog.getByRole('alert').getByText('已有倒计时').waitFor();
  assert.equal(writes.length,1); conflict=false;
  await btn('立刻重启').click(); await dialog.waitFor({state:'hidden'});
  await btn('关停').click(); await dialog.getByText('30 秒',{exact:true}).click(); await btn('稍后关停').click(); await dialog.waitFor({state:'hidden'});
  await btn('关停').click(); await btn('立刻关停').click(); await dialog.waitFor({state:'hidden'});
  assert.deepEqual(writes, [ ['restart',300], ['restart',0], ['stop',30], ['stop',0] ].map(([action,delay_seconds])=>['POST',`${base}/lifecycle-action`,'1',{action,delay_seconds}]));
  assert.ok(await btn('关停').isVisible());
  assert.equal(await btn('定时重启').evaluate(el=>el.nextElementSibling.textContent.trim()),'实例文件');
  settings.delay_options=[30,300]; // This page must not duplicate the server's presets.
  await btn('定时重启').click(); const toggle=page.getByRole('switch'), time=page.getByLabel('倒计时开始时间');
  await toggle.waitFor(); assert.ok(!await time.isVisible());
  await page.getByText('启用每日重启',{exact:true}).click(); assert.equal(await time.inputValue(),'01:00');
  assert.equal(await page.getByRole('radio').count(),3);
  await time.fill('25:00'); await time.blur(); assert.ok(await btn('保存设置').isDisabled());
  for(const h of ['02','2']) {await time.fill(h); await time.blur(); assert.equal(await time.inputValue(),'02:00');}
  await page.getByText('5 分钟',{exact:true}).click(); await btn('保存设置').click(); await page.getByText('已保存',{exact:true}).waitFor();
  await page.getByText('立即',{exact:true}).click(); await btn('保存设置').click(); await page.getByText('已保存',{exact:true}).waitFor();
  assert.deepEqual(writes.slice(-2),[300,0].map(delay_seconds=>['PUT',`${base}/restart-settings`,'1',{enabled:true,time:'02:00',delay_seconds}]));
  await btn('首页').click(); await btn('定时重启').click(); await time.waitFor(); assert.ok(await toggle.isChecked()); assert.equal(await time.inputValue(),'02:00'); assert.ok(await page.getByRole('radio',{name:'立即'}).isChecked());
});
