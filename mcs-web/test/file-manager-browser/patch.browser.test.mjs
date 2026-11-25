import test from 'node:test';
import assert from 'node:assert/strict';
import { startHarness } from './harness.mjs';

const id='patch-one';
test('ZIP upload, background progress and conflict confirmation share one operation across both entries',async t=>{
  const harness=await startHarness(); t.after(()=>harness.close());
  const {page,context}=await harness.openSession({instanceId:'fixture',serverState:'RUNNING'}); t.after(()=>context.close());
  const task={operation_id:id,filename:'locale.zip',phase:'uploading',completed:0,total:4};
  let created=false,confirmed=null;
  const items=[{path:'config/options.txt',size:10,conflict:true},{path:'lang/zh.json',size:5,conflict:false},{path:'mods/local.jar',size:16,conflict:true}];
  await context.route('**/api/instances/fixture/patches**',async route=>{
    const req=route.request(),path=new URL(req.url()).pathname;
    if(path.endsWith('/active')) return route.fulfill({json:{operation_id:created?id:null}});
    if(path.endsWith('/patches')) {assert.equal(req.method(),'POST');assert.deepEqual(req.postDataJSON(),{filename:'locale.zip',size:4});created=true;return route.fulfill({status:202,json:{operation_id:id}});}
    if(path.endsWith('/upload')) {assert.ok(created);assert.equal(req.method(),'PUT');assert.equal(req.postDataBuffer().length,4);return route.fulfill({status:202,json:{}});}
    if(path.endsWith('/confirm')) {assert.equal(req.headers()['x-mcs-request'],'1'); confirmed=req.postDataJSON();task.phase='copying';return route.fulfill({status:202,json:{}});}
    return route.fulfill({json:{...task,items}});
  });
  const button=page.getByRole('button',{name:'整合包 Patch',exact:true});
  assert.ok(await button.isDisabled());
  await page.evaluate(()=>window.__FM_TEST__.setServerState('STOPPED'));
  assert.equal(await button.evaluate(b=>b.previousElementSibling.textContent),'搜索');
  assert.equal(await page.getByRole('button',{name:'展开为全屏窗口'}).count(),0);
  await button.click();
  await page.getByLabel('选择 ZIP 压缩包',{exact:true}).setInputFiles({name:'locale.zip',mimeType:'application/zip',buffer:Buffer.from('test')});
  await page.getByRole('button',{name:'上传 Patch',exact:true}).click();
  await page.getByRole('dialog').getByText('上传文件',{exact:true}).waitFor();
  await page.getByRole('button',{name:'最小化整合包 Patch'}).click();
  assert.match(await button.textContent(),/上传文件/);
  task.phase='awaiting_confirmation';
  await page.reload(); await page.evaluate(()=>window.__FM_TEST__.setServerState('STOPPED'));
  await button.click(); await page.getByRole('button',{name:'打开目录 config',exact:true}).click();
  await page.getByText('options.txt',{exact:true}).waitFor();
  assert.equal(await page.getByRole('dialog').getByRole('button',{name:'查看日志'}).count(),0);
  assert.ok(await page.getByRole('button',{name:'确认应用'}).isDisabled());
  await page.getByRole('group',{name:items[0].path}).getByRole('button',{name:'覆盖',exact:true}).click();
  await page.getByRole('button',{name:'最小化整合包 Patch'}).click();
  await button.click();
  assert.equal(await page.getByRole('group',{name:items[0].path}).getByRole('button',{name:'覆盖',exact:true}).getAttribute('aria-pressed'),'true');
  await page.getByRole('button',{name:'最小化整合包 Patch'}).click();

  const events=await context.newPage();
  const operation={id,kind:'patch_apply',status:'blocked',phase:'awaiting_confirmation',source_id:'patch',instance_id:'fixture',sequence:1,started_at:'1000',updated_at:'1000',finished_at:null,logs:[],blockers:[],context:{},cleanup:'retained',progress:null,result:null,capabilities:{delete:false,cancel_url:null,resolve_url:null}};
  await events.route('**/api/instances/fixture/operations**',route=>route.fulfill({json:new URL(route.request().url()).pathname.endsWith('/'+id)?{operation,events:[],events_truncated:false}:{items:[operation],next_before:null}}));
  await events.route('**/api/operations/activity**',route=>route.fulfill({json:{running:0,blocked:1,cleanup_pending:0}}));
  await events.route('**/api/instances/fixture/events**',route=>route.fulfill({json:[]}));
  await events.goto(new URL('/test/events-browser/fixture.html',harness.baseUrl).href);
  await events.getByRole('button',{name:'全部跳过'}).click();
  assert.equal(confirmed,null,'bulk decisions must not submit');
  await events.getByRole('button',{name:'打开目录 config',exact:true}).click();
  await events.getByRole('group',{name:items[0].path}).getByRole('button',{name:'覆盖',exact:true}).click();
  await events.getByRole('button',{name:'根目录',exact:true}).click();
  await events.getByRole('button',{name:'打开目录 mods',exact:true}).click();
  assert.equal(await events.getByRole('group',{name:'mods/local.jar'}).getByRole('button',{name:'跳过',exact:true}).getAttribute('aria-pressed'),'true');
  await events.getByRole('button',{name:'确认应用'}).click();
  await events.getByRole('region',{name:'Patch 任务'}).getByText('复制文件',{exact:true}).waitFor();
  assert.deepEqual(confirmed,{decisions:[{path:items[0].path,resolution:'overwrite'},{path:items[2].path,resolution:'skip'}]});
  await button.click(); await page.getByRole('dialog').getByText('复制文件',{exact:true}).waitFor();
  task.phase='failed'; task.error='目标已变化：config/options.txt';
  await page.getByRole('dialog').getByText(task.error,{exact:true}).waitFor();
  assert.equal(await page.getByRole('dialog').getByRole('button',{name:'查看日志'}).count(),0);
});

test('clean plan still waits for confirmation; cancel releases it without applying',async t=>{
  const harness=await startHarness(); t.after(()=>harness.close());
  const {page,context}=await harness.openSession({instanceId:'fixture',serverState:'CRASHED'}); t.after(()=>context.close());
  const task={operation_id:id,filename:'add.zip',phase:'awaiting_confirmation',completed:0,total:1,items:[{path:'lang/new.json',size:400,conflict:false}]};
  const writes=[];
  await context.route('**/api/instances/fixture/patches**',route=>{
    const path=new URL(route.request().url()).pathname;
    if(path.endsWith('/active')) return route.fulfill({json:{operation_id:task.phase==='cancelled'?null:id}});
    if(route.request().method()==='POST') {writes.push(path); task.phase='cancelled';}
    return route.fulfill({json:task});
  });
  const button=page.getByRole('button',{name:'整合包 Patch',exact:true});
  assert.ok(await button.isDisabled());
  await page.reload(); await page.evaluate(()=>{window.__FM_TEST__.setServerState('STOPPED');window.__FM_TEST__.setRecoveryNeeded(true);});
  assert.ok(await button.isDisabled());
  await page.evaluate(()=>window.__FM_TEST__.setRecoveryNeeded(false)); await button.click();
  await page.getByRole('button',{name:'打开目录 lang',exact:true}).click();
  await page.getByText('new.json',{exact:true}).waitFor();
  assert.equal(await page.getByRole('button',{name:'全部覆盖'}).count(),0);
  assert.ok(await page.getByRole('button',{name:'确认应用'}).isEnabled()); assert.deepEqual(writes,[]);
  await page.getByRole('button',{name:'取消任务'}).click();
  await page.getByRole('dialog').waitFor({state:'hidden'});
  assert.deepEqual(writes,[`/api/instances/fixture/patches/${id}/cancel`]);
});
