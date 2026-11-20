// Run separately with PLAYWRIGHT_PATH and CHROMIUM_EXECUTABLE_PATH, as workspace.test.mjs.
import test from 'node:test';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';
import { createServer } from 'vite';
const require = createRequire(import.meta.url);
const root = fileURLToPath(new URL('../../', import.meta.url));

async function fixture(t) {
  const { chromium } = require(process.env.PLAYWRIGHT_PATH || 'playwright');
  const vite = await createServer({ root, logLevel:'error', server:{host:'127.0.0.1',port:0} });
  await vite.listen(); t.after(() => vite.close());
  const browser = await chromium.launch({executablePath:process.env.CHROMIUM_EXECUTABLE_PATH});
  t.after(() => browser.close());
  const page = await browser.newPage({viewport:{width:1440,height:700}});
  page.setDefaultTimeout(6000);
  return {page, url:`http://127.0.0.1:${vite.httpServer.address().port}/test/game-messages-browser/fixture.html`};
}
const config = {retention_runs:10,max_total_bytes:104857600,batch_interval_ms:1000};
function snapshot(run, current, sequences = [1]) {
  return {instance_id:'fixture',run_id:run,next_after:sequences.at(-1) ?? 0,
    batches:sequences.map(sequence=>({run_id:run,sequence,dropped:0,messages:Array.from({length:12},(_,i)=>({type:'chat',timestamp_ms:1,text:`${run} batch ${sequence} line ${i}`}))})),
    status:{connected:true,supported:true,can_send:true,capabilities:['event_chat','event_server_chat'],run_id:current,dropped:0,storage_failed:false}};
}
const paint = page => page.evaluate(()=>new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve))));

test('archive selections keep the index DOM stable without refetching, and isolate late continuation responses', async t => {
  const {page,url} = await fixture(t);
  const current='1700000003000', first='1700000002000', second='1700000001000';
  const runs=[{run_id:current,size_bytes:3072},{run_id:first,size_bytes:2048},{run_id:second,size_bytes:1024}];
  let live=current, indexReads=0, socket, releaseContinuation, started, finished;
  const continuing=new Promise(resolve=>started=resolve), reads=[], errors=[];
  const continuationFinished=new Promise(resolve=>finished=resolve);
  page.on('pageerror', error=>errors.push(error.message));
  await page.routeWebSocket('**/messages/ws*', ws=>{
    socket=ws;
    if(live!==current) ws.send(JSON.stringify(snapshot(live,live)));
  });
  await page.route('**/api/instances/fixture/messages**', async route=>{
    const requestUrl=new URL(route.request().url());
    if(requestUrl.pathname.endsWith('/config')) return route.fulfill({json:config});
    if(requestUrl.pathname.endsWith('/runs')) {
      indexReads++;
      return route.fulfill({json:{runs,current_run_id:live}});
    }
    const history=requestUrl.searchParams.get('run_id'), run=history || live;
    const after=Number(requestUrl.searchParams.get('after')); reads.push([history,after]);
    if(history) assert.equal(requestUrl.searchParams.get('limit'),'5');
    if(run===first && after===5) {
      started(); await new Promise(resolve=>releaseContinuation=resolve);
    }
    const sequences=run===first ? (after===0 ? [1,2,3,4,5] : [6]) : [1];
    await route.fulfill({json:snapshot(run,live,sequences)});
    if(run===first && after===5) finished();
  });
  await page.goto(url);
  const list=page.getByRole('complementary'), log=page.getByRole('log');
  await log.getByText(`${current} batch 1 line 0`,{exact:true}).waitFor();
  await page.waitForFunction(()=>!document.querySelector('aside [role="status"]') && document.querySelectorAll('aside button[aria-label^="删除"]').length===2);
  await paint(page);
  const initialIndexReads=indexReads;
  const boxes=await list.getByRole('button').evaluateAll(nodes=>nodes.map(node=>({text:node.textContent,x:node.getBoundingClientRect().x,y:node.getBoundingClientRect().y,width:node.getBoundingClientRect().width,height:node.getBoundingClientRect().height})));
  await list.evaluate(node=>{
    window.indexMutations=[];
    window.indexButtons=[...node.querySelectorAll('button')];
    window.indexObserver=new MutationObserver(records=>{
      for(const record of records) for(const child of [...record.addedNodes,...record.removedNodes]) {
        if(child.nodeType===1) window.indexMutations.push(child.outerHTML);
      }
    });
    window.indexObserver.observe(node,{childList:true,subtree:true});
  });
  const choice=size=>list.getByRole('button',{name:new RegExp(`${size}\\.0 KiB`)});
  await choice(2).click();
  await log.getByText(`${first} batch 5 line 11`,{exact:true}).waitFor();
  await paint(page);
  assert.equal(indexReads,initialIndexReads,'selecting an archive must not restart the run-index request');
  assert.equal(await page.locator('#game-message-input').count(),0);
  assert.equal(await log.locator('article').count(),60);
  await log.evaluate(node=>{node.scrollTop=node.scrollHeight;node.dispatchEvent(new Event('scroll'));});
  await continuing;
  assert.equal(await log.locator('article').count(),60,'pending continuation retains already loaded rows');
  await choice(1).click();
  await log.getByText(`${second} batch 1 line 0`,{exact:true}).waitFor();
  assert.equal(await log.locator('article').count(),12);
  assert.equal(await log.evaluate(node=>node.scrollTop),0,'the newly selected file starts at the top');
  releaseContinuation(); await continuationFinished; await paint(page);
  assert.equal(await log.locator('article').count(),12,'an obsolete continuation must not append to another file');
  assert.equal(await log.getByText(`${first} batch 6 line 0`,{exact:true}).count(),0);
  const readsBeforeReselect=reads.length;
  await choice(1).click(); await paint(page);
  assert.equal(reads.length,readsBeforeReselect,'reselecting the same file must preserve its feed');
  await choice(3).click();
  await page.getByRole('log',{name:'历史游戏消息'}).getByText(`${current} batch 1 line 0`,{exact:true}).waitFor();
  assert.equal(await choice(3).getAttribute('aria-pressed'),'true');
  assert.equal(await page.locator('#game-message-input').count(),0);
  await list.getByRole('button',{name:'实时消息',exact:true}).click();
  await log.getByText(`${current} batch 1 line 0`,{exact:true}).waitFor(); await paint(page);
  assert.equal(indexReads,initialIndexReads,'archive-to-archive and return-to-live selection must not refresh the index');
  assert.deepEqual(await list.getByRole('button').evaluateAll(nodes=>nodes.map(node=>({text:node.textContent,x:node.getBoundingClientRect().x,y:node.getBoundingClientRect().y,width:node.getBoundingClientRect().width,height:node.getBoundingClientRect().height}))),boxes);
  assert.deepEqual(await page.evaluate(()=>window.indexMutations),[],'no transient loading row or removed delete button is allowed');
  assert.ok(await list.evaluate(node=>window.indexButtons.every((button,i)=>node.querySelectorAll('button')[i]===button)));
  assert.deepEqual(reads,[[null,0],[first,0],[first,5],[second,0],[current,0],[null,0]]);
  // A genuine live run change must still refresh the archive index promptly.
  live='1700000004000';
  const refreshed=page.waitForResponse(response=>response.url().endsWith('/messages/runs'));
  socket.send(JSON.stringify(snapshot(live,live)));
  await refreshed;
  await log.getByText(`${live} batch 1 line 0`,{exact:true}).waitFor();
  assert.ok(indexReads>initialIndexReads);
  assert.deepEqual(errors,[]);
});

for (const removed of ['previous', 'latest']) test(`an in-flight index response reconciles the latest pin when the ${removed} selection disappears`, async t => {
  const {page,url} = await fixture(t);
  const first='1700000002000', second='1700000001000';
  let runs=[{run_id:first,size_bytes:2048},{run_id:second,size_bytes:1024}];
  let indexReads=0, hold=false, releaseIndex, started;
  const pending=new Promise(resolve=>started=resolve);
  await page.routeWebSocket('**/messages/ws*', ()=>{});
  await page.route('**/api/instances/fixture/messages**', async route=>{
    const requestUrl=new URL(route.request().url());
    if(requestUrl.pathname.endsWith('/config')) return route.fulfill({json:config});
    if(requestUrl.pathname.endsWith('/runs')) {
      indexReads++;
      if(hold) { hold=false; started(); await new Promise(resolve=>releaseIndex=resolve); }
      return route.fulfill({json:{runs,current_run_id:null}});
    }
    const run=requestUrl.searchParams.get('run_id') || first;
    return route.fulfill({json:snapshot(run,null)});
  });
  await page.goto(`${url}?state=STOPPED`);
  const list=page.getByRole('complementary'), log=page.getByRole('log');
  const firstChoice=list.getByRole('button',{name:/2\.0 KiB/}), secondChoice=list.getByRole('button',{name:/1\.0 KiB/});
  await log.getByText(`${first} batch 1 line 0`,{exact:true}).waitFor();
  await firstChoice.click();
  await paint(page);
  hold=true;
  await page.getByRole('button',{name:'刷新游戏消息'}).click(); await pending;
  const pendingIndexReads=indexReads;
  await secondChoice.click();
  await log.getByText(`${second} batch 1 line 0`,{exact:true}).waitFor();
  assert.equal(indexReads,pendingIndexReads,'selecting during index refresh must not abort and restart it');
  runs=runs.filter(run=>run.run_id !== (removed==='previous' ? first : second)); releaseIndex();
  const retained=removed==='previous' ? second : first;
  await (removed==='previous' ? firstChoice : secondChoice).waitFor({state:'detached'});
  await log.getByText(`${retained} batch 1 line 0`,{exact:true}).waitFor();
  assert.equal(await (removed==='previous' ? secondChoice : firstChoice).getAttribute('aria-pressed'),'true');
  // When the latest pin survived, restarting must not silently return it to live.
  if(removed==='previous') {
    await page.evaluate(()=>window.renderState('RUNNING'));
    await list.getByRole('button',{name:'实时消息',pressed:false}).waitFor();
    assert.equal(await secondChoice.getAttribute('aria-pressed'),'true');
    assert.equal(await page.locator('#game-message-input').count(),0);
  }
});
