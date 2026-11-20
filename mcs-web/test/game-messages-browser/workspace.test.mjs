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
  const page = await browser.newPage({timezoneId:'Asia/Shanghai',viewport:{width:1440,height:900}});
  page.setDefaultTimeout(6000);
  const errors=[]; page.on('pageerror', e=>errors.push(e.message));
  const current='1700000001000', old='1700000000000'; let sent, saved;
  const archives=[current,old], oldTime='2023-11-15 06:13:20'; let deleted;
  let cfg={retention_runs:10,max_total_bytes:104857600,batch_interval_ms:1000};
  let connected=true, serverChat=true, rejectSend=false;
  await page.route('**/api/instances/fixture/bridge', route => route.fulfill({json:{installed:false}}));
  await page.routeWebSocket('**/messages/ws*', () => {});
  await page.route('**/api/instances/fixture/messages**', async route => {
    const request=route.request(), url=new URL(request.url()); let json;
    if(url.pathname.endsWith('/config')) {
      if(request.method()==='PUT') { saved=request.postDataJSON(); cfg=saved; json={config:cfg,effective:'next_run'}; } else json=cfg;
    } else if(url.pathname.endsWith('/runs')) json={runs:archives.map(run_id=>({run_id,size_bytes:128})),current_run_id:current};
    else if(request.method()==='DELETE' && url.pathname.endsWith(`/runs/${old}`)) {
      deleted=request.headers()['x-mcs-request']; archives.splice(archives.indexOf(old),1); return route.fulfill({status:204});
    }
    else if(request.method()==='POST') {
      if(rejectSend) return route.fulfill({status:409});
      sent=request.postDataJSON(); json={accepted:true};
    }
    else {
      const run=url.searchParams.get('run_id') || current;
      const msg={type:'chat',source:'bridge',timestamp_ms:Number(run),player_name:'Alex',text:run===old?'§a历史消息':'实时聊天'};
      json={instance_id:'fixture',run_id:run,batches:[{run_id:run,sequence:1,messages:[msg,
        {...msg, type:'chat',player_name:undefined,source:'server',text:'公告'},
        {...msg, type:'system',source:'panel_accepted',text:'旧记录'},
        {...msg, type:'join'}, {...msg,type:'leave'}, {...msg,type:'death',text:'Alex 遇到了僵尸'},
        {...msg,type:'advancement',text:'石器时代',details:{description:'挖掘圆石'}}],dropped:0}],next_after:1,status:{connected,can_send:connected,supported:true,run_id:current,dropped:0,storage_failed:false,capabilities:connected?(serverChat?['event_chat','event_server_chat']:['event_chat']):[]}};
    }
    await route.fulfill({json});
  });
  await page.goto(`http://127.0.0.1:${vite.httpServer.address().port}/test/game-messages-browser/fixture.html`);
  await page.getByText('实时聊天',{exact:true}).waitFor();
  const list=page.getByRole('complementary'), log=page.getByRole('log');
  const header=page.locator('section > header'), settings=header.getByRole('button',{name:'设置',exact:true});
  assert.equal(await settings.textContent(),'');
  assert.deepEqual(await settings.evaluate(node=>({width:node.getBoundingClientRect().width,height:node.getBoundingClientRect().height})),{width:32,height:32});
  assert.equal(await header.getByRole('heading').evaluate(node=>getComputedStyle(node).fontSize),'15px');
  assert.ok(await settings.evaluate(el=>el.classList.contains('ui-btn') && el.classList.contains('ui-btn-icon')));
  assert.ok(await header.getByRole('heading',{name:'游戏消息'}).evaluate(el=>el.classList.contains('ui-panel-title')));
  assert.equal(await page.getByRole('button',{name:/^(上一页|下一页)$/}).count(),0);
  assert.equal(await page.getByRole('navigation',{name:'历史消息分页'}).count(),0);
  const lines = log.locator('article');
  assert.deepEqual(await lines.locator('time').allTextContents(), Array(6).fill('[06:13:21]'));
  assert.deepEqual(await lines.locator(':scope > span').allTextContents(), [
    '[Alex] 实时聊天', '[Server]: 公告', '[系统]: Alex joined the game', '[系统]: Alex left the game', '[系统]: Alex 遇到了僵尸', '[Alex]达成成就:[石器时代]  挖掘圆石',
  ]);
  assert.ok((await list.boundingBox()).x > (await log.boundingBox()).x, 'archive list should be on the right');
  await page.getByRole('button',{name:'查看详情'}).click();
  const details=page.getByRole('dialog',{name:/能力详情/});
  await details.getByText('未支持',{exact:true}).waitFor();
  await page.keyboard.press('Escape'); await details.waitFor({state:'hidden'});
  const archive=list.getByRole('button',{name:new RegExp('^'+oldTime)});
  await archive.focus(); await page.keyboard.press('Enter');
  assert.equal(await archive.getAttribute('aria-pressed'),'true');
  assert.equal(await list.getByRole('button',{pressed:true}).count(),1);
  assert.ok(await archive.evaluate(el=>el.parentElement.classList.contains('ui-choice') && el.parentElement.classList.contains('active')));
  await page.waitForFunction(()=>getComputedStyle(document.querySelector('aside .ui-choice.active')).backgroundColor==='rgb(42, 53, 36)');
  assert.equal(await archive.evaluate(node=>getComputedStyle(node.parentElement).borderLeftColor),'rgb(135, 207, 105)');
  const liveChoice=list.getByRole('button',{name:'实时消息',exact:true});
  assert.equal(await liveChoice.getAttribute('aria-pressed'),'false');
  assert.ok(!(await header.innerText()).includes('历史记录'));
  assert.equal(await page.getByText(/历史记录 · 第/).count(),0);
  assert.equal(await page.getByText('历史记录',{exact:true}).count(),0);
  const line=page.getByText('历史消息',{exact:true}); await line.waitFor();
  assert.equal(await line.evaluate(el=>getComputedStyle(el).color),'rgb(85, 255, 85)');
  assert.equal(await page.locator('#game-message-input').count(),0);
  assert.equal(await list.getByRole('button',{name:/^删除/}).count(),1);
  assert.ok(!(await page.locator('body').innerText()).includes(old));
  const trash=list.getByRole('button',{name:/^删除/});
  assert.ok(await trash.evaluate(el=>['ui-btn','ui-btn-icon','ui-btn-danger'].every(name=>el.classList.contains(name))));
  assert.deepEqual(await trash.evaluate(node=>({width:node.getBoundingClientRect().width,height:node.getBoundingClientRect().height,background:getComputedStyle(node).backgroundColor})),{width:32,height:32,background:'rgb(140, 50, 50)'});
  await trash.click();
  assert.equal(await archive.getAttribute('aria-pressed'),'true','delete action must not change the selected run');
  await page.getByRole('dialog').getByRole('button',{name:'取消'}).click();
  assert.equal(deleted,undefined);
  await list.getByRole('button',{name:/^删除/}).click();
  await page.getByRole('dialog').getByRole('button',{name:'确认删除'}).click();
  await archive.waitFor({state:'detached'}); assert.equal(deleted,'1');
  await page.getByText('实时聊天',{exact:true}).waitFor();
  await page.locator('#game-message-input').fill('/not_a_command');
  await page.getByRole('button',{name:'发送',exact:true}).click();
  await page.waitForFunction(()=>document.querySelector('#game-message-input')?.value==='');
  assert.deepEqual(sent,{message:'/not_a_command'});
  assert.equal(await log.locator('article').count(),6);
  rejectSend=true;
  await page.locator('#game-message-input').fill('稍后重试');
  await page.getByRole('button',{name:'发送',exact:true}).click();
  await page.locator('form').getByRole('alert').waitFor();
  assert.equal(await page.locator('#game-message-input').inputValue(),'稍后重试');
  assert.equal(await log.locator('article').count(),6);
  await page.getByRole('button',{name:'设置',exact:true}).click();
  const dialog=page.getByRole('dialog'); const fields=dialog.getByRole('spinbutton');
  assert.equal(await fields.nth(0).inputValue(),'10'); assert.equal(await fields.nth(1).inputValue(),'100');
  await fields.nth(0).fill('3'); await dialog.getByRole('button',{name:/保存/}).click();
  await dialog.waitFor({state:'hidden'}); assert.equal(saved.retention_runs,3); assert.equal(saved.max_total_bytes,104857600);
  serverChat=false; // Even stale can_send=true cannot override the missing server-chat capability.
  await page.reload();
  await page.getByText('当前 Bridge 不支持服务器聊天，无法发送游戏消息。').waitFor();
  assert.ok(await page.locator('#game-message-input').isDisabled());
  assert.ok(await page.getByRole('button',{name:'发送',exact:true}).isDisabled());
  connected=false;
  await page.reload();
  await page.getByText(/bridge 未安装/i).waitFor();
  assert.ok(await page.locator('#game-message-input').isDisabled());
  assert.equal(await page.getByRole('button',{name:/详情/}).count(),0);
  await page.goto(`${page.url()}?state=STOPPED`);
  await page.getByRole('log', {name:'历史游戏消息'}).getByText('实时聊天',{exact:true}).waitFor();
  assert.equal(await list.getByRole('button',{name:'实时消息'}).count(),0);
  assert.equal(await page.locator('#game-message-input').count(),0);
  assert.equal(await page.getByRole('button',{name:/详情/}).count(),0);
  assert.deepEqual(errors,[]);
});

test('mounted feed follows live → delayed final archive → restart, unless history is pinned', {timeout:30000}, async t => {
  const {chromium} = require(process.env.PLAYWRIGHT_PATH || 'playwright');
  const vite = await createServer({root, logLevel:'error', server:{host:'127.0.0.1',port:0}});
  await vite.listen(); t.after(() => vite.close());
  const browser = await chromium.launch({executablePath:process.env.CHROMIUM_EXECUTABLE_PATH});
  t.after(() => browser.close());
  const page = await browser.newPage(); page.setDefaultTimeout(8000);
  const first='1700000001000', second='1700000002000';
  let live=first, index=[], sockets=0, closed=0, liveReads=0, staleRead, release, finish;
  const staleFinished=new Promise(resolve=>finish=resolve);
  await page.routeWebSocket('**/messages/ws*', ws => { sockets++; ws.onClose(()=>closed++); });
  await page.route('**/api/instances/fixture/messages**', async route => {
    const url=new URL(route.request().url());
    if (url.pathname.endsWith('/config')) return route.fulfill({json:{retention_runs:10,max_total_bytes:104857600,batch_interval_ms:1000}});
    if (url.pathname.endsWith('/runs')) return route.fulfill({json:{runs:index,current_run_id:live}});
    const history=url.searchParams.get('run_id'), run=history || live;
    if (!history) liveReads++;
    const text=history ? `archive ${run}` : `live ${run}`;
    const hasMessages=!history || index.find(r=>r.run_id===run)?.size_bytes>0;
    const json={instance_id:'fixture',run_id:run,batches:hasMessages?[{run_id:run,sequence:1,dropped:0,messages:[{type:'chat',text,timestamp_ms:1}]}]:[],next_after:hasMessages?1:0,
      status:{connected:!!live,supported:true,run_id:live,dropped:0,storage_failed:false}};
    if (staleRead && history) {
      staleRead(); staleRead=null; await new Promise(resolve=>release=resolve);
      try { await route.fulfill({json}); } finally { finish(); }
    } else await route.fulfill({json});
  });
  await page.goto(`http://127.0.0.1:${vite.httpServer.address().port}/test/game-messages-browser/fixture.html`);
  const log=page.getByRole('log'), list=page.getByRole('complementary');
  const state=s=>page.evaluate(s=>window.renderState(s),s);
  await log.getByText(`live ${first}`,{exact:true}).waitFor();
  live=null; await state('STOPPED');
  await list.getByText('暂无已归档运行').waitFor();
  assert.equal(await list.getByRole('button',{name:'实时消息'}).count(),0);
  assert.equal(await page.getByRole('checkbox',{name:'跟随最新'}).count(),0);
  assert.equal(await page.locator('#game-message-input').count(),0);
  index=[{run_id:first,size_bytes:0}];
  await list.getByRole('button',{pressed:true,name:/0\.0 KiB/}).waitFor();
  await log.getByText('暂无历史消息',{exact:true}).waitFor();
  index=[{run_id:first,size_bytes:4096}];
  await log.getByText(`archive ${first}`,{exact:true}).waitFor();
  await list.getByRole('button',{pressed:true,name:/4\.0 KiB/}).waitFor();
  assert.equal(liveReads,1); assert.equal(sockets,1); assert.equal(closed,1);
  // Leave an archive GET outstanding while the automatic view returns to live.
  const started=new Promise(resolve=>staleRead=resolve);
  await page.getByRole('button',{name:'刷新游戏消息'}).click(); await started;
  live=second; index=[{run_id:second,size_bytes:2048},...index]; await state('RUNNING');
  await log.getByText(`live ${second}`,{exact:true}).waitFor(); release(); await staleFinished;
  await page.evaluate(()=>new Promise(done=>requestAnimationFrame(()=>requestAnimationFrame(done))));
  assert.ok(await log.getByText(`live ${second}`,{exact:true}).isVisible());
  await list.getByRole('button',{name:'实时消息',pressed:true}).waitFor();
  await list.getByRole('button',{name:/4\.0 KiB/}).click();
  await log.getByText(`archive ${first}`,{exact:true}).waitFor();
  live=null; await state('CRASHED');
  await list.getByRole('button',{name:'实时消息'}).waitFor({state:'detached'});
  live='1700000003000'; await state('RUNNING');
  await list.getByRole('button',{name:'实时消息',pressed:false}).waitFor();
  assert.ok(await list.getByRole('button',{name:/4\.0 KiB/,pressed:true}).isVisible());
  assert.ok(await log.getByText(`archive ${first}`,{exact:true}).isVisible());
  assert.equal(liveReads,2); assert.equal(sockets,2);
});


test('archive scroll continuation preserves loaded rows and stops at the final batch without pagination controls', async t => {
  const {chromium} = require(process.env.PLAYWRIGHT_PATH || 'playwright');
  const vite = await createServer({root, logLevel:'error', server:{host:'127.0.0.1',port:0}});
  await vite.listen(); t.after(() => vite.close());
  const browser = await chromium.launch({executablePath:process.env.CHROMIUM_EXECUTABLE_PATH}); t.after(() => browser.close());
  const page = await browser.newPage({viewport:{width:1440,height:700}}); page.setDefaultTimeout(8000);
  const run='1700000000000', requests=[], errors=[]; let release, started;
  page.on('pageerror',error=>errors.push(error.message));
  const continuing=new Promise(resolve=>started=resolve);
  await page.route('**/api/instances/fixture/messages**', async route => {
    const url=new URL(route.request().url());
    if(url.pathname.endsWith('/config')) return route.fulfill({json:{retention_runs:10,max_total_bytes:104857600,batch_interval_ms:1000}});
    if(url.pathname.endsWith('/runs')) return route.fulfill({json:{runs:[{run_id:run,size_bytes:50000}],current_run_id:null}});
    const after=Number(url.searchParams.get('after')); requests.push(after);
    assert.equal(url.searchParams.get('limit'),'5');
    if(after===5) { started(); await new Promise(resolve=>release=resolve); }
    const sequences=Array.from({length:Math.min(5,12-after)},(_,index)=>after+index+1);
    await route.fulfill({json:{instance_id:'fixture',run_id:run,next_after:sequences.at(-1) ?? after,
      batches:sequences.map(sequence=>({run_id:run,sequence,dropped:1,messages:Array.from({length:12},(_,index)=>({type:'chat',timestamp_ms:1,text:`batch ${sequence} line ${index}`}))})),
      status:{connected:false,supported:true,run_id:null,dropped:0,storage_failed:false}}});
  });
  await page.goto(`http://127.0.0.1:${vite.httpServer.address().port}/test/game-messages-browser/fixture.html?state=STOPPED`);
  const log=page.getByRole('log');
  await log.getByText('batch 5 line 11',{exact:true}).waitFor();
  assert.equal(await log.locator('article').count(),60);
  assert.deepEqual(requests,[0]);
  assert.equal(await page.getByRole('button',{name:/^(上一页|下一页)$/}).count(),0);
  await log.evaluate(node=>{node.scrollTop=node.scrollHeight; node.dispatchEvent(new Event('scroll'));}); await continuing;
  await log.getByText('加载更多消息…',{exact:true}).waitFor();
  assert.equal(await log.locator('article').count(),60,'existing rows must remain visible while continuation is pending');
  await log.evaluate(node=>{for(let i=0;i<5;i++) node.dispatchEvent(new Event('scroll'));});
  assert.deepEqual(requests,[0,5],'concurrent scrolls must not duplicate a continuation request');
  const position=await log.evaluate(node=>node.scrollTop); release();
  await log.getByText('batch 10 line 11',{exact:true}).waitFor();
  assert.equal(await log.locator('article').count(),120);
  assert.equal(await log.evaluate(node=>node.scrollTop),position,'appending history must not jump back to its start');
  await log.evaluate(node=>{node.scrollTop=node.scrollHeight; node.dispatchEvent(new Event('scroll'));});
  await log.getByText('batch 12 line 11',{exact:true}).waitFor();
  assert.equal(await log.locator('article').count(),144);
  await page.getByText('已加载批次报告丢弃消息 12 条，记录不完整。',{exact:true}).waitFor();
  await log.evaluate(node=>{node.scrollTop=node.scrollHeight; node.dispatchEvent(new Event('scroll'));});
  await page.evaluate(()=>new Promise(resolve=>setTimeout(resolve,100)));
  assert.deepEqual(requests,[0,5,10]);
  assert.deepEqual(errors,[]);
});

test('console title and clear action use the common medium title-bar controls without altering clear behavior', async t => {
  const {chromium} = require(process.env.PLAYWRIGHT_PATH || 'playwright');
  const vite = await createServer({root, logLevel:'error', server:{host:'127.0.0.1',port:0}});
  await vite.listen(); t.after(() => vite.close());
  const browser = await chromium.launch({executablePath:process.env.CHROMIUM_EXECUTABLE_PATH}); t.after(() => browser.close());
  const page = await browser.newPage(); page.setDefaultTimeout(8000);
  await page.route('**/api/instances/fixture/console?*',route=>route.fulfill({json:{lines:['[12:00:00] hello console'],state:'running',log_id:'run'}}));
  await page.routeWebSocket('**/console/stream',()=>{});
  await page.goto(`http://127.0.0.1:${vite.httpServer.address().port}/test/game-messages-browser/fixture.html?panel=console`);
  await page.getByText('[12:00:00] hello console',{exact:true}).waitFor();
  const header=page.locator('header');
  assert.ok(await header.getByRole('heading',{name:'测试实例 - LOGS'}).evaluate(node=>node.classList.contains('ui-panel-title')));
  const clear=header.getByRole('button',{name:'清屏',exact:true});
  assert.equal(await clear.getAttribute('class'),'ui-btn');
  assert.equal(await clear.evaluate(node=>node.getBoundingClientRect().height),32);
  assert.equal(await header.getByRole('heading').evaluate(node=>getComputedStyle(node).fontSize),'15px');
  await clear.click();
  assert.equal(await page.getByText('[12:00:00] hello console',{exact:true}).count(),0);
  assert.ok(await page.getByRole('button',{name:'发送',exact:true}).isDisabled());
});


test('short archives fill automatically, ignore replayed batches, and stop when the cursor does not advance', async t => {
  const {chromium} = require(process.env.PLAYWRIGHT_PATH || 'playwright');
  const vite = await createServer({root, logLevel:'error', server:{host:'127.0.0.1',port:0}});
  await vite.listen(); t.after(() => vite.close());
  const browser = await chromium.launch({executablePath:process.env.CHROMIUM_EXECUTABLE_PATH}); t.after(() => browser.close());
  const page = await browser.newPage({viewport:{width:1440,height:900}}); page.setDefaultTimeout(8000);
  const run='1700000000000', requests=[], errors=[]; page.on('pageerror',error=>errors.push(error.message));
  await page.route('**/api/instances/fixture/messages**',route=>{
    const url=new URL(route.request().url());
    if(url.pathname.endsWith('/config')) return route.fulfill({json:{retention_runs:10,max_total_bytes:104857600,batch_interval_ms:1000}});
    if(url.pathname.endsWith('/runs')) return route.fulfill({json:{runs:[{run_id:run,size_bytes:5000}],current_run_id:null}});
    requests.push(Number(url.searchParams.get('after')));
    return route.fulfill({json:{instance_id:'fixture',run_id:run,next_after:5,
      batches:Array.from({length:5},(_,index)=>({run_id:run,sequence:index+1,dropped:1,messages:[{type:'chat',timestamp_ms:1,text:`short ${index+1}`}]})),
      status:{connected:false,supported:true,run_id:null,dropped:0,storage_failed:false}}});
  });
  await page.goto(`http://127.0.0.1:${vite.httpServer.address().port}/test/game-messages-browser/fixture.html?state=STOPPED`);
  await page.waitForFunction(()=>document.querySelector('[role="log"]')?.getAttribute('aria-busy')==='false' && document.querySelectorAll('[role="log"] article').length===5);
  await page.evaluate(()=>new Promise(resolve=>setTimeout(resolve,150)));
  assert.deepEqual(requests,[0,5],'short viewports auto-load once, but a stationary cursor must stop further requests');
  assert.equal(await page.getByRole('log').locator('article').count(),5,'replayed archive batches must not duplicate rows');
  await page.getByText('已加载批次报告丢弃消息 5 条，记录不完整。',{exact:true}).waitFor();
  assert.deepEqual(errors,[]);
});
