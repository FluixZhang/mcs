import test from 'node:test';
import assert from 'node:assert/strict';

export function clientBatchCases(fixture, mod, base) {
  const diagnostic = {operation_id:'report', client_batch_scope_schema:1, candidates:[], counts:{}};
  const mods = [mod({environment:'client_only', verified_client_only:true}), mod({file:'consumer.jar', name:'Consumer'})];
  const plan = {report_id:'report',revision:1,requires_ack:false,unknown:[],candidate_count:1,cascade_count:1,total_count:2,
    files:[{file:'example.jar',reason:'client_candidate',causes:[]},
      {file:'consumer.jar',reason:'mandatory_dependency',causes:[{file:'example.jar',dependency:'modrinth:example'}]}],
    inventory_hash:'hash',confirmation_token:'token'};
  const button = page => page.locator('section > header').getByRole('button',{name:'禁用客户端模组',exact:true});
  const dialog = page => page.getByRole('dialog',{name:'确认停用客户端模组',exact:true});

  test('client-only batch excludes disabled, protected, unverified and filename-only matches', async t => {
    const {page,mutations} = await fixture(t, {mods:[mod({file:'client-tools.jar',environment:'client_only'}),
      mod({file:'off.jar.disabled',enabled:false,verified_client_only:true}),
      mod({file:'bridge.jar',is_bridge:true,verified_client_only:true})], diagnostic:{...diagnostic,candidates:['absent.jar']}});
    assert.equal(await button(page).count(),0);
    assert.deepEqual(mutations,[]);
  });

  test('client-only batch asks for fresh analysis for a legacy recommendation-only report', async t => {
    const {page,mutations,reads} = await fixture(t, {mods, diagnostic:{operation_id:'old',candidates:['example.jar'],counts:{}}});
    assert.ok(await button(page).isDisabled());
    assert.match(await button(page).getAttribute('title'), /重新运行“模组信息分析”/);
    assert.ok(!reads.includes(base+'/disable-clients/preview'));
    assert.deepEqual(mutations,[]);
  });

  test('client-only batch shows the full scope despite search and previews each cascade before confirmation', async t => {
    const {page,mutations,reads} = await fixture(t,{mods, diagnostic, disablePreview:plan});
    await page.getByRole('textbox',{name:'搜索模组'}).fill('consumer');
    await button(page).click();
    const preview = dialog(page);
    await preview.getByText('consumer.jar',{exact:true}).waitFor();
    await preview.getByText(/因必需依赖「Example Mod」将被停用/).waitFor();
    assert.ok(reads.includes(base+'/disable-clients/preview'));
    await preview.getByRole('button',{name:'取消',exact:true}).click();
    assert.deepEqual(mutations,[]);
    await button(page).click();
    await preview.getByRole('button',{name:'确认停用 2 个模组',exact:true}).click();
    await preview.waitFor({state:'detached'});
    assert.deepEqual(mutations,[{path:base+'/disable-clients',method:'POST',body:{confirmation_token:'token'},header:'1'}]);
  });

  test('client-only batch requires explicit acknowledgement of current survivor risks', async t => {
    const unknown = ['survivor.jar：没有查到它的完整依赖列表。'];
    let serial = 0;
    const {page,mutations} = await fixture(t,{mods:[...mods,mod({file:'survivor.jar'})],diagnostic,
      respond:url => url.pathname.endsWith('/disable-clients/preview') ? {...plan,requires_ack:true,unknown,confirmation_token:`token-${++serial}`} : undefined});
    await button(page).click();
    const preview = dialog(page), check = preview.getByRole('checkbox'), confirm = preview.getByRole('button',{name:'确认停用 2 个模组'});
    await preview.getByText(unknown[0],{exact:true}).waitFor();
    assert.ok(await confirm.isDisabled());
    await check.check();
    assert.ok(await confirm.isEnabled());
    await preview.getByRole('button',{name:'重新获取清单'}).click();
    await check.waitFor();
    assert.ok(!await check.isChecked());
    assert.ok(await confirm.isDisabled());
    assert.deepEqual(mutations,[]);
    await check.check();
    await confirm.click();
    await preview.waitFor({state:'detached'});
    assert.deepEqual(mutations.map(m=>m.body),[{confirmation_token:'token-2',acknowledge_incomplete:true}]);
  });

  test('client-only batch never offers acknowledgement for a different report', async t => {
    const {page,mutations} = await fixture(t,{mods,diagnostic,disablePreview:{...plan,report_id:'other',requires_ack:true,unknown:['survivor.jar：依赖未知']}});
    await button(page).click();
    await dialog(page).getByText(/清单与当前分析报告不一致/).waitFor();
    assert.equal(await dialog(page).getByRole('checkbox').count(),0);
    assert.ok(await dialog(page).getByRole('button',{name:/^确认停用/}).isDisabled());
    assert.deepEqual(mutations,[]);
  });

  test('client-only batch rejects inconsistent coverage even for an otherwise valid scope', async t => {
    const {page,mutations} = await fixture(t,{mods,diagnostic,disablePreview:{...plan,unknown:['undisclosed risk'],requires_ack:false}});
    await button(page).click();
    await dialog(page).getByText(/缺少有效的依赖风险说明/).waitFor();
    assert.equal(await dialog(page).getByRole('checkbox').count(),0);
    assert.ok(await dialog(page).getByRole('button',{name:/^确认停用/}).isDisabled());
    assert.deepEqual(mutations,[]);
  });

  test('client-only batch preserves the specific preview refusal, not generic 409 stale advice', async t => {
    const {page,mutations} = await fixture(t,{mods,diagnostic});
    const messages = ['平台依赖信息不完整，无法确认停用范围', '模组目录已变化，请重新运行“模组信息分析”', '停用目标已存在：example.jar.disabled'];
    let message;
    await page.route(`**${base}/disable-clients/preview`, route => route.fulfill({status:409,json:{error:'state_conflict',message}}));
    for (const [i,reason] of messages.entries()) {
      message = reason;
      await (i ? dialog(page).getByRole('button',{name:'重新获取清单'}) : button(page)).click();
      await dialog(page).getByText(reason,{exact:true}).waitFor();
      assert.equal(await dialog(page).getByRole('alert').innerText(),reason);
      assert.ok(await dialog(page).getByRole('button',{name:/^确认停用/}).isDisabled());
    }
    assert.deepEqual(mutations,[]);
  });

  test('client-only batch drops rejected tokens and never automatically resubmits', async t => {
    const {page} = await fixture(t,{mods,diagnostic,disablePreview:plan});
    const reason = '预览已失效，请重新预览并确认';
    let submits = 0;
    await page.route(`**${base}/disable-clients`, route => ++submits === 1
      ? route.fulfill({status:409,json:{error:'state_conflict',message:reason}}) : route.abort());
    await button(page).click();
    const confirm = dialog(page).getByRole('button',{name:'确认停用 2 个模组'});
    await confirm.click();
    await dialog(page).getByText(reason,{exact:true}).waitFor();
    assert.ok(await dialog(page).getByRole('button',{name:/^确认停用/}).isDisabled());
    await dialog(page).getByRole('button',{name:'重新获取清单'}).click();
    await confirm.click();
    await dialog(page).getByText(/未能确认停用结果/).waitFor();
    assert.ok(await dialog(page).getByRole('button',{name:/^确认停用/}).isDisabled());
    assert.equal(submits,2);
  });

  test('client-only batch refuses an unexplained cascade and requires a fresh plan', async t => {
    let complete = false;
    const {page,mutations} = await fixture(t,{mods,diagnostic,respond:url => url.pathname.endsWith('/disable-clients/preview')
      ? complete ? plan : {...plan,files:[plan.files[0],{...plan.files[1],causes:[]}]} : undefined});
    await button(page).click();
    await dialog(page).getByRole('alert').waitFor();
    assert.ok(await dialog(page).getByRole('button',{name:/^确认停用/}).isDisabled());
    complete = true;
    await dialog(page).getByRole('button',{name:'重新获取清单'}).click();
    await dialog(page).getByRole('button',{name:'确认停用 2 个模组'}).waitFor();
    assert.deepEqual(mutations,[]);
  });
}
