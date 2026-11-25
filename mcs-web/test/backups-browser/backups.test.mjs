import test from 'node:test';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';
import { createServer } from 'vite';

const base = '/api/instances/fixture';
const name = 'backup_001.zip';
const stored = { name, size_bytes:4096, created_at:'1781788170000' };
const resultLabel = code => code === 'succeeded' ? '执行成功' : '执行失败';

// All API traffic is intercepted; these tests never contact an instance or backend.
test('backup management dialogs and protected actions', async t => {
  const { chromium } = createRequire(import.meta.url)(process.env.PLAYWRIGHT_PATH || 'playwright');
  const vite = await createServer({root:fileURLToPath(new URL('../../',import.meta.url)),logLevel:'error',server:{host:'127.0.0.1',port:0}});
  await vite.listen(); t.after(()=>vite.close());
  const browser = await chromium.launch({executablePath:process.env.CHROMIUM_EXECUTABLE_PATH}); t.after(()=>browser.close());
  const origin = `http://127.0.0.1:${vite.httpServer.address().port}`;

  async function fixture(t, state='STOPPED', options={}) {
    const page = await browser.newPage(); page.setDefaultTimeout(8000); t.after(()=>page.close());
    const errors = []; page.on('pageerror', e=>errors.push(e.message)); t.after(()=>assert.deepEqual(errors, []));
    const model = {writes:[], operations:new Map(), op:null, conflict:false, fastCode:null, finishOnDetail:null, statusFailure:!!options.statusFailure, statusReads:0, listReads:0, detailReads:0, items:[stored], settings:{enabled:false,interval_minutes:180,max_storage_gb:10,max_count:5}};
    function create(kind='backup_create') {
      const id = `op${model.operations.size+1}`;
      const op = {id,kind,phase:'archiving',status:'running',progress:{completed:1,total:4,unit:'steps'},logs:[{kind:'scan',id}],lines:['working']};
      model.op = op; model.operations.set(id,op); return op;
    }
    function finish(code='succeeded', op=model.op) {
      op.status='finished'; op.phase=code; op.progress.completed=code==='succeeded'?4:2;
      op.result={code,payload:code==='failed'?{message:'模拟归档失败'}:{name},issues:[],item_results:[]};
      op.lines.push(`final ${code}`);
    }
    await page.route('**/api/**', async route=>{
      const req=route.request(), u=new URL(req.url()), p=u.pathname, method=req.method();
      if(method!=='GET') model.writes.push([method,p,req.postDataJSON(),req.headers()['x-mcs-request']]);
      if(p===base+'/backups/settings') {if(method==='PUT')model.settings=req.postDataJSON();return route.fulfill({json:model.settings});}
      if(p===base+'/backups' && method==='GET') {model.listReads++;return route.fulfill({json:{items:model.items,total_bytes:model.items.length*4096}});}
      if(p.startsWith(base+'/backups') && method==='POST') {
        if(model.conflict)return route.fulfill({status:409,json:{message:'其他实例正在备份'}});
        const op=create(p.endsWith('/restore')?'backup_restore':'backup_create');
        if(model.fastCode)finish(model.fastCode,op);
        return route.fulfill({status:202,json:{operation_id:op.id}});
      }
      if(p===base+'/backups/'+name && method==='DELETE') {model.items=[];return route.fulfill({status:204});}
      if(p===base+'/operations') {
        model.statusReads++;
        return route.fulfill(model.statusFailure?{status:503,json:{message:'模拟状态服务暂不可用'}}:{json:{items:[...model.operations.values()].filter(op=>op.status==='running')}});
      }
      if(p.startsWith(base+'/operations/')) {
        model.detailReads++;
        const op=model.operations.get(p.split('/').at(-1));
        if(op?.status==='running' && model.finishOnDetail) {finish(model.finishOnDetail,op);model.finishOnDetail=null;}
        return route.fulfill(op?{json:{operation:op,events:[]}}:{status:404,json:{message:'missing'}});
      }
      if(p.startsWith(base+'/mod-scans/'))return route.fulfill({json:{lines:model.operations.get(p.split('/').at(-2))?.lines || []}});
      if(p===base+'/files')return route.fulfill({json:{entries:u.searchParams.get('path')?[{name:'mod.zip',path:'archives/mod.zip',kind:'file',capabilities:{}},{name:'other.txt',path:'archives/other.txt',kind:'file',capabilities:{}}]:[{name:'archives',path:'archives',kind:'directory',capabilities:{browse:true}}]}});
      throw new Error(`Unexpected API request: ${method} ${p}`);
    });
    await page.goto(`${origin}/test/backups-browser/fixture.html?state=${state}`);
    await page.getByText(name,{exact:true}).waitFor();
    const button = label => page.getByRole('button',{name:label,exact:true});
    const dialog = page.getByRole('dialog');
    const begin = async kind => {
      await button(kind==='create'?'创建备份':'回滚').click();
      await button(kind==='create'?'确认创建备份':'确认回滚存档').click();
    };
    const noInlineActivity = async () => {
      assert.equal(await page.locator('.backup-panel > .mc-panel-sub').count(),0);
      assert.equal(await page.getByText('查看日志 ›',{exact:true}).count(),0);
      assert.equal(await page.locator('.backup-panel > [role="alert"]').count(),0);
      assert.equal(await page.locator('.backup-panel > .mc-operation-log').count(),0);
    };
    return {page,button,dialog,model,create,finish,begin,noInlineActivity};
  }

  await t.test('live progress minimizes and restores the same operation without a second submission', async t=>{
    const {button,dialog,model,finish,begin}=await fixture(t);
    await begin('create'); await dialog.getByText('working',{exact:true}).waitFor();
    assert.equal(await dialog.getByRole('button',{name:/关闭/}).count(),0);
    await dialog.getByRole('button',{name:/^最小化/}).click();
    await dialog.waitFor({state:'hidden'});
    await button('备份进行中…').click();
    await dialog.getByText('working',{exact:true}).waitFor(); finish();
    await button('确定并关闭').waitFor();
    assert.equal(await dialog.getByRole('button',{name:/^最小化/}).count(),0);
    await button('确定并关闭').click();
    assert.equal(model.writes.length,1);
  });
  await t.test('peer rollback selects only a sibling backup and confirms against the target', async t=>{
    const {page,button,dialog,model}=await fixture(t);
    assert.equal(await button('从同整合包实例回滚').count(),0);
    await page.route('**/api/instances/old/backups',r=>r.fulfill({json:{items:[{...stored,name:'old.zip'}],total_bytes:4096}}));
    await page.goto(`${origin}/test/backups-browser/fixture.html?pack=true`);
    await button('从同整合包实例回滚').click();
    assert.deepEqual(await dialog.locator('option').evaluateAll(nodes=>nodes.map(n=>n.value)),['old']);
    await dialog.getByRole('button',{name:'回滚',exact:true}).click();
    await dialog.getByText('old.zip',{exact:true}).waitFor();
    assert.equal(model.writes.length,0);
    await button('确认回滚存档').click();
    await dialog.getByText('working',{exact:true}).waitFor();
    assert.deepEqual(model.writes,[['POST',base+'/backups/restore',{name:'old.zip',source_instance_id:'old'},'1']]);
  });
  for (const kind of ['create','restore']) for (const code of ['succeeded','failed']) for (const fast of [false,true]) {
    await t.test(`${kind} ${code}, ${fast?'already finished on first poll':'live progress'}: retained until acknowledgement`, async t=>{
      const {page,button,dialog,model,finish,begin,noInlineActivity}=await fixture(t);
      model.fastCode=fast?code:null;
      await begin(kind);
      const runningLabel=kind==='create'?'备份进行中…':'回滚进行中…';
      const pendingLabel=kind==='create'?'备份结果待确认':'回滚结果待确认';
      if(!fast) {
        await dialog.getByText('working',{exact:true}).waitFor();
        assert.equal(await dialog.getByRole('progressbar').getAttribute('value'),'1');
        await dialog.getByRole('button',{name:/^最小化/}).click(); await dialog.waitFor({state:'hidden'});
        await noInlineActivity();
        assert.equal(await button(runningLabel).isDisabled(),false);
        assert.equal(await button('回滚').isDisabled(),true);
        assert.equal(await button('从文件回滚').isDisabled(),true);
        const reads=model.listReads;
        await Promise.all([page.waitForResponse(r=>new URL(r.url()).pathname===base+'/backups' && r.request().method()==='GET'),button('刷新备份列表').click()]);
        assert.ok(model.listReads>reads);
        await button(runningLabel).click();
        await dialog.getByText('working',{exact:true}).waitFor();
        assert.equal(model.writes.length,1,'reopening never submits a second operation');
        finish(code);
      }
      await dialog.getByRole('status').getByText(resultLabel(code),{exact:true}).waitFor();
      await dialog.getByText(new RegExp(`final ${code}`)).waitFor();
      assert.equal(await dialog.getByRole('progressbar').getAttribute('value'),code==='succeeded'?'4':'2');
      if(code==='failed')await dialog.getByRole('alert').getByText('模拟归档失败',{exact:true}).waitFor();
      await page.waitForTimeout(1200);
      assert.equal(await dialog.isVisible(),true,'terminal polling must not dismiss the dialog');
      await dialog.getByRole('button',{name:/^最小化/}).click();
      await dialog.waitFor({state:'hidden'}); await noInlineActivity();
      assert.equal(await button(pendingLabel).isDisabled(),false);
      await button('刷新备份列表').click();
      await button(pendingLabel).click();
      await dialog.getByText(new RegExp(`final ${code}`)).waitFor();
      await button('确定并关闭').click(); await dialog.waitFor({state:'hidden'});
      assert.equal(await button(pendingLabel).count(),0);
      assert.equal(await button('创建备份').isDisabled(),false);
      assert.equal(await button('回滚').isDisabled(),false);
      assert.equal(await page.evaluate(()=>sessionStorage.getItem('mcs.backups.operation:fixture')),null);
      assert.equal(model.writes.length,1);
      await page.reload(); await page.getByText(name,{exact:true}).waitFor();
      assert.equal(await dialog.count(),0); assert.equal(await button(pendingLabel).count(),0);
    });
  }

  await t.test('minimized completion, reload and scheduler recovery retain results without inline history', async t=>{
    const {page,button,dialog,model,create,finish,begin,noInlineActivity}=await fixture(t);
    await begin('create'); await dialog.getByText('working',{exact:true}).waitFor();
    await dialog.getByRole('button',{name:/^最小化/}).click(); finish();
    await button('备份结果待确认').waitFor(); assert.equal(await dialog.count(),0);
    await page.reload(); await button('备份结果待确认').waitFor(); await noInlineActivity();
    await button('备份结果待确认').click(); await dialog.getByText(/final succeeded/).waitFor();
    const retainedId=model.op.id;
    // A subsequent scheduler job must not replace the unacknowledged result/logs.
    const scheduled=create('backup_restore');
    await page.waitForTimeout(3300);
    assert.equal(await dialog.getByRole('heading',{name:'创建备份',exact:true}).count(),1);
    await dialog.getByRole('status').getByText('执行成功',{exact:true}).waitFor();
    await dialog.getByText(/final succeeded/).waitFor();
    assert.notEqual(scheduled.id,retainedId);
    await button('确定并关闭').click(); await button('回滚进行中…').waitFor();
    assert.equal(await button('回滚').isDisabled(),true);
    await page.evaluate(()=>sessionStorage.removeItem('mcs.backups.operation:fixture'));
    await page.reload(); await button('回滚进行中…').click();
    await dialog.getByText('working',{exact:true}).waitFor(); finish('failed',scheduled);
    await dialog.getByRole('status').getByText('执行失败',{exact:true}).waitFor();
    await button('确定并关闭').click(); await noInlineActivity();
  });

  for(const newKind of ['create','restore']) for(const oldOpen of [false,true]) {
    await t.test(`new ${newKind} remains accessible with an ${oldOpen?'open':'minimized'} old result; both results survive completion`, async t=>{
      const {page,button,dialog,model,create,finish,begin,noInlineActivity}=await fixture(t);
      const oldKind=newKind==='create'?'restore':'create';
      const oldTitle=oldKind==='create'?'创建备份':'回滚存档';
      const oldPending=oldKind==='create'?'备份结果待确认':'回滚结果待确认';
      const newTitle=newKind==='create'?'创建备份':'回滚存档';
      const runningLabel=newKind==='create'?'备份进行中…':'回滚进行中…';
      const newPending=newKind==='create'?'备份结果待确认':'回滚结果待确认';
      await begin(oldKind); await dialog.getByText('working',{exact:true}).waitFor(); finish();
      await dialog.getByRole('status').getByText('执行成功',{exact:true}).waitFor();
      if(!oldOpen)await dialog.getByRole('button',{name:/^最小化/}).click();
      const next=create(`backup_${newKind}`);
      await page.locator('.ui-page-header button').filter({hasText:runningLabel}).waitFor();
      if(oldOpen) {
        await dialog.getByRole('heading',{name:oldTitle,exact:true}).waitFor();
        await dialog.getByText(/final succeeded/).waitFor();
        await dialog.getByRole('button',{name:/^最小化/}).click();
      }
      await noInlineActivity();
      assert.equal(await button(oldPending).isDisabled(),false);
      assert.equal(await button(runningLabel).isDisabled(),false);
      assert.equal(await button('回滚').isDisabled(),true);
      await button(runningLabel).click();
      await dialog.getByRole('heading',{name:newTitle,exact:true}).waitFor();
      await dialog.getByText('working',{exact:true}).waitFor();
      assert.equal(await dialog.getByText(/final succeeded/).count(),0);
      await dialog.getByRole('button',{name:/^最小化/}).click(); await button(oldPending).click();
      await dialog.getByRole('heading',{name:oldTitle,exact:true}).waitFor();
      finish('failed',next);
      await page.locator('.ui-page-header button').filter({hasText:'待确认结果（2）'}).waitFor();
      await dialog.getByRole('status').getByText('执行成功',{exact:true}).waitFor();
      await dialog.getByText(/final succeeded/).waitFor();
      await button('确定并关闭').click();
      await button(newPending).click();
      await dialog.getByRole('heading',{name:newTitle,exact:true}).waitFor();
      await dialog.getByRole('status').getByText('执行失败',{exact:true}).waitFor();
      await dialog.getByText(/final failed/).waitFor();
      assert.equal(await dialog.getByRole('progressbar').getAttribute('value'),'2');
      await button('确定并关闭').click(); await noInlineActivity();
      assert.equal(await page.getByRole('button',{name:/待确认/}).count(),0);
      assert.equal(await button('创建备份').isDisabled(),false);
      assert.equal(model.writes.length,1,'opening scheduled work never creates another job');
    });
  }

  for(const kind of ['create','restore']) {
    await t.test(`new ${kind} finishes on first detail poll behind an old result without losing either result`, async t=>{
      const {page,button,dialog,model,create,finish,begin,noInlineActivity}=await fixture(t);
      await begin('create'); await dialog.getByText('working',{exact:true}).waitFor(); finish();
      await dialog.getByRole('status').getByText('执行成功',{exact:true}).waitFor();
      model.finishOnDetail='failed'; create(`backup_${kind}`);
      await page.locator('.ui-page-header button').filter({hasText:'待确认结果（2）'}).waitFor();
      await dialog.getByRole('status').getByText('执行成功',{exact:true}).waitFor();
      await dialog.getByText(/final succeeded/).waitFor();
      await dialog.getByRole('button',{name:/^最小化/}).click(); await noInlineActivity();
      assert.equal(await button('创建备份').isDisabled(),false);
      await button('待确认结果（2）').click(); await button('确定并关闭').click();
      await button(kind==='create'?'备份结果待确认':'回滚结果待确认').click();
      await dialog.getByRole('heading',{name:kind==='create'?'创建备份':'回滚存档',exact:true}).waitFor();
      await dialog.getByRole('status').getByText('执行失败',{exact:true}).waitFor();
      await dialog.getByText(/final failed/).waitFor();
      await button('确定并关闭').click();
      assert.equal(await page.getByRole('button',{name:/待确认/}).count(),0);
    });
  }

  await t.test('initial status discovery failure exposes a retry and recovers without activity cards or logs', async t=>{
    const {page,button,model,noInlineActivity}=await fixture(t,'STOPPED',{statusFailure:true});
    await page.getByRole('alert').getByText(/无法确认备份操作状态：模拟状态服务暂不可用/).waitFor();
    assert.equal(await button('创建备份').isDisabled(),true);
    assert.equal(await button('回滚').isDisabled(),true);
    assert.equal(await button('从文件回滚').isDisabled(),true);
    assert.equal(await button('重试操作状态').isDisabled(),false);
    assert.equal(await page.locator('.backup-panel > .mc-panel-sub, .mc-operation-log').count(),0);
    const reads=model.statusReads; model.statusFailure=false;
    await Promise.all([page.waitForResponse(r=>new URL(r.url()).pathname===base+'/operations'),button('重试操作状态').click()]);
    await page.getByRole('alert').waitFor({state:'hidden'});
    assert.ok(model.statusReads>reads);
    assert.equal(await button('创建备份').isDisabled(),false);
    assert.equal(await button('回滚').isDisabled(),false);
    assert.equal(model.writes.length,0);
    await noInlineActivity();
  });

  await t.test('settings, running-instance protection, file picker, deletion and submission conflict remain intact', async t=>{
    const {page,button,dialog,model,finish,begin}=await fixture(t,'RUNNING');
    assert.equal(await button('回滚').isDisabled(),true); assert.equal(await button('从文件回滚').isDisabled(),true);
    await page.getByRole('switch').check(); await page.getByLabel('保留份数').fill('0'); assert.equal(await button('保存策略').isDisabled(),true);
    await page.getByLabel('保留份数').fill('1'); await page.getByLabel('备份间隔').selectOption('30'); await button('保存策略').click(); await page.getByText('已保存',{exact:true}).waitFor();
    await button('创建备份').click(); await button('取消').click(); assert.equal(model.writes.length,1);
    await begin('create'); await dialog.getByText('working',{exact:true}).waitFor(); finish();
    await button('确定并关闭').click();
    await page.goto(`${origin}/test/backups-browser/fixture.html`);
    await button('从文件回滚').click(); await button('archives').click();
    assert.equal(await button('other.txt').count(),0); assert.equal(await dialog.getByText('只读').count(),0);
    await button('mod.zip').click(); await button('下一步').click(); await dialog.getByText('archives/mod.zip',{exact:true}).waitFor();
    await button('确认回滚存档').click(); await dialog.getByText('working',{exact:true}).waitFor(); finish();
    await button('确定并关闭').click();
    await button('删除 '+name).click(); await button('确认删除备份').click(); await page.getByText('暂无备份',{exact:true}).waitFor(); assert.equal(await dialog.count(),0);
    model.conflict=true; await begin('create'); await dialog.getByRole('alert').getByText('其他实例正在备份').waitFor();
    await page.waitForTimeout(1200); assert.equal(await dialog.isVisible(),true); await button('取消').click();
    assert.deepEqual(model.writes,[['PUT',base+'/backups/settings',{enabled:true,interval_minutes:30,max_storage_gb:10,max_count:1},'1'],['POST',base+'/backups',{},'1'],['POST',base+'/backups/restore',{path:'archives/mod.zip'},'1'],['DELETE',base+'/backups/'+name,null,'1'],['POST',base+'/backups',{},'1']]);
  });
});
