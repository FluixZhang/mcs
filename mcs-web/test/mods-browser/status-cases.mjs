import test from 'node:test';
import assert from 'node:assert/strict';

const running = {id:'remote',log_id:'remote-log',kind:'sync',status:'running',phase:'hashing',completed:1,total:3,cancel_requested:false};
const finished = {...running,status:'succeeded',phase:'finished',completed:3};
const button = (page,name) => page.getByRole('button',{name,exact:true});
const toggle = (page,locked) => page.waitForFunction(locked =>
  [...document.querySelectorAll('button')].find(el => el.textContent.trim() === '停用')?.disabled === locked,locked);

async function idle(page,reads) {
  // Use a network barrier after virtual time to include requests dispatched by timer callbacks.
  await page.route('**/__test_barrier',route => route.fulfill({body:'ok'}), {times:1});
  const n = reads.length;
  await page.clock.fastForward(60_000);
  await page.evaluate(() => fetch('/__test_barrier').then(r => r.text()));
  assert.deepEqual(reads.slice(n), [], 'no mod page REST requests over an idle minute');
}

export function statusCases(fixture, mod, base) {
  test('status stream: idle page makes no periodic reads; remote maintenance locks actions and its terminal log stays readable', async t => {
    const {page,reads,mutations,setTasks,stream} = await fixture(t,{clock:true});
    await toggle(page,false);
    assert.deepEqual(stream.connections,['fixture']);
    await idle(page,reads);
    setTasks({sync:running});
    await button(page,'更新模组信息 · 进行中').waitFor();
    await toggle(page,true);
    for (const name of ['清除缓存','添加模组','删除 Example Mod']) assert.ok(await button(page,name).isDisabled());
    await page.getByRole('button',{name:/^更新模组信息/}).click();
    const dialog=page.getByRole('dialog');
    await dialog.getByText(/Fixture operation log/).waitFor();
    setTasks({sync:finished});
    await dialog.getByText('更新模组信息 · 已完成',{exact:true}).waitFor();
    await toggle(page,false);
    assert.deepEqual(mutations,[],'viewing another operator’s task never submits work');
  });

  test('status stream: a sync change arriving during a read is reconciled without refreshing unrelated resources', async t => {
    const {page,reads,mutations,setTasks,stream} = await fixture(t,{clock:true});
    await toggle(page,false);
    await page.waitForLoadState('networkidle');
    const n = reads.length;
    const request=page.waitForRequest(r=>new URL(r.url()).pathname === base+'/sync');
    const pending=Promise.withResolvers();
    await page.route('**'+base+'/sync',r=>pending.resolve(r),{times:1});
    stream.change('fixture','sync');
    await request;
    const late=await pending.promise;
    setTasks({sync:running});
    await late.fulfill({json:{}});
    // Do not just test disabled while the status is unverified: the actual running task must be retrievable.
    await button(page,'更新模组信息 · 进行中').waitFor();
    assert.ok(reads.slice(n).includes(base+'/sync'),'a trailing authoritative read was issued');
    assert.deepEqual([...new Set(reads.slice(n))],[base+'/sync']);
    assert.deepEqual(mutations,[]);
  });

  test('status stream: reconnect with identical revisions reconciles missed changes and stops fallback reads', async t => {
    const {page,reads,mutations,setTasks,stream} = await fixture(t,{clock:true,tasks:{sync:running}});
    await toggle(page,true);
    assert.deepEqual(stream.connections,['fixture']);
    // Withhold the replacement connection’s first frame until REST alone observes completion.
    setTasks({sync:finished},false);
    stream.disconnect('fixture');
    await toggle(page,false);
    if (stream.connections.length < 2) await Promise.all([
      stream.nextConnection('fixture'),
      page.clock.fastForward(1500),
    ]);
    assert.deepEqual(stream.connections,['fixture','fixture'],'the page resubscribes after losing its socket');
    // Same numeric revisions, different current operation: first frame must reconcile again.
    setTasks({sync:running},false);
    stream.resume('fixture');
    await button(page,'更新模组信息 · 进行中').waitFor();
    await toggle(page,true);
    setTasks({sync:finished});
    await toggle(page,false);
    await page.waitForLoadState('networkidle');
    await idle(page,reads);
    assert.deepEqual(mutations,[]);
  });

  test('status stream: hiding the mod workspace pauses its subscription; returning reconciles an unseen task', async t => {
    const {page,reads,mutations,setTasks,stream} = await fixture(t,{clock:true});
    await toggle(page,false);
    await page.evaluate(() => window.selectFixtureInstance('fixture',false));
    await page.waitForLoadState('networkidle');
    assert.equal(stream.clients.get('fixture').size,0);
    setTasks({sync:running},false);
    await idle(page,reads);
    await page.evaluate(() => window.selectFixtureInstance('fixture',true));
    await button(page,'更新模组信息 · 进行中').waitFor();
    await toggle(page,true);
    assert.deepEqual(stream.connections,['fixture','fixture']);
    assert.deepEqual(mutations,[]);
  });

  test('status stream: switching instances detaches the old subscription and ignores late old status', {timeout:20000}, async t => {
    const second='/api/instances/second/mods';
    const {page,reads,mutations,stream} = await fixture(t,{respond:url => {
      if (url.pathname === second) return {mc_version:'1.21.1',loader:'fabric',mods:[mod({name:'Second Mod'})],counts:{total:1,synced:1,pending:0}};
      if (url.pathname === second+'/upgrades') return null;
      if (url.pathname === second+'/sync') return {};
      if (url.pathname === '/api/instances/second/operations') return {items:[],next_before:null};
    }});
    await toggle(page,false);
    const pending=Promise.withResolvers();
    await page.route('**'+base+'/sync',r=>pending.resolve(r),{times:1});
    stream.change('fixture','sync');
    const late=await pending.promise;
    await page.evaluate(() => window.selectFixtureInstance('second'));
    await button(page,'查看 Second Mod 的详情').waitFor();
    await toggle(page,false);
    await late.fulfill({json:{sync:running}});
    assert.deepEqual(stream.connections,['fixture','second']);
    const n=reads.length;
    stream.change('fixture','sync');
    const newRead=page.waitForResponse(r=>new URL(r.url()).pathname === second+'/sync');
    stream.change('second','sync');
    await newRead;
    assert.equal(stream.clients.get('fixture').size,0,'old socket closed');
    assert.equal(reads.slice(n).some(path=>path.includes('/instances/fixture/')),false);
    assert.ok(await button(page,'停用').isEnabled());
    assert.deepEqual(mutations,[]);
  });
}
