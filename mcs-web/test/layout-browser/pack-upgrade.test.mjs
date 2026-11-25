import test from 'node:test';
import { workspaceSnapshot } from '../workspace-snapshot.mjs';
import assert from 'node:assert/strict';
import { startHarness } from '../file-manager-browser/harness.mjs';

test('升级仅在发现更新后可用；选择版本并明确确认后才创建独立实例', async t => {
  const harness = await startHarness();
  t.after(() => harness.close());
  const session = await harness.openSession();
  t.after(() => session.close());
  const { page } = session;
  const writes = [];
  let newer = false;
  const origin = { provider: 'modrinth', project_id: 'project', project_name: 'Sample Pack', version_id: 'v1', version_name: '1' };
  let stream, snapshotReads = 0;
  const perJobReads = [];
  const publish = task => stream.send(JSON.stringify({ type:'task', task:{ created:1, ...task } }));
  await page.routeWebSocket('**/api/**', socket => {
    if (new URL(socket.url()).pathname === '/api/tasks/stream') { stream = socket; socket.send(JSON.stringify({type:'snapshot', tasks:[]})); }
  });
  await page.route('**/api/**', route => {
    const request = route.request(), path = new URL(request.url()).pathname;
    if (request.method() !== 'GET') writes.push([path, request.postDataJSON()]);
    if (path === '/api/workspace/snapshot') snapshotReads++;
    if (request.method() === 'GET' && /^\/api\/(imports|installations)\//.test(path)) perJobReads.push(path);
    if (path === '/api/imports/remote') {
      // The shared stream may publish before the POST acknowledgement.
      publish({ kind:'import', id:'analysis', status:'ready', result:{name:'Sample Pack', pack_version:'2', suggested_id:'source', dependencies:[]} });
    }
    const json = {
      '/api/workspace/snapshot': workspaceSnapshot([{ metadata: { id: 'source', name: '原实例', state: 'stopped', mc_version: '1.21', modpack_info: origin } }]),
      '/api/instances/source/update': { has_update: newer, current_version_id: 'v1', latest_version_id: newer ? 'v3' : 'v1' },
      '/api/modpacks/modrinth/project/versions': ['3','2','1'].map(n => ({ version_id: `v${n}`, version_name: n })),
      '/api/imports/remote': { id: 'analysis' },
      '/api/installations': { id: 'installation' },
    }[path] ?? { items: [] };
    return route.fulfill({ json });
  });
  await page.route('**/api/auth/me', route => route.fulfill({json:{sub:'fixture',username:'operator'}}));
  await page.goto(new URL('/', harness.baseUrl).href);
  await page.getByTitle('查看整合包信息').click();
  const check = page.getByRole('button', {name: '检查更新'});
  const upgrade = page.getByRole('button', {name: '升级整合包', exact: true});
  assert.equal(await upgrade.count(), 0);
  await check.click();
  await page.getByText('已是最新版本').waitFor();
  assert.equal(await upgrade.count(), 0);
  newer = true;
  await check.click();
  await upgrade.click();
  const versions = page.getByLabel('详情整合包版本');
  assert.equal(await versions.inputValue(), 'v3');
  assert.deepEqual(await versions.locator('option').allTextContents(), ['3','2']);
  // Cancelling at selection is read-only and releases the wizard for a later attempt.
  await page.getByRole('button', {name:'关闭整合包详情'}).click();
  assert.equal(writes.length, 0);
  await page.getByTitle('查看整合包信息').click();
  await check.click();
  await upgrade.click();
  await versions.selectOption('v2');
  assert.equal(writes.length, 0);
  await upgrade.click();
  const prompt = page.getByRole('dialog', {name:'确认升级整合包？'});
  await prompt.getByText(/建立新实例/).waitFor();
  assert.equal(writes.length, 0);
  await prompt.getByRole('button', {name:'继续'}).click();
  const id = page.getByTestId('instance-id-input');
  assert.equal(await id.inputValue(), 'source-upgrade');
  assert.deepEqual(writes, [['/api/imports/remote', {provider:'modrinth', project_id:'project', version_id:'v2', name:'Sample Pack'}]]);
  await page.getByTestId('eula-checkbox').check();
  await id.fill('source');
  const confirm = page.getByRole('button', {name:'确认新建实例'});
  await confirm.click();
  await page.getByText('新实例不能使用原实例 ID').waitFor();
  assert.equal(writes.length, 1);
  await id.fill('source-upgrade');
  const minimizeWizard = page.getByRole('button', {name:'最小化安装向导'});
  await minimizeWizard.click();
  await page.getByTitle('切换任务面板').click();
  await page.getByTestId('installer-session-entry').getByRole('button',{name:'继续'}).click();
  assert.equal(await id.inputValue(), 'source-upgrade');
  assert.ok(await page.getByTestId('eula-checkbox').isChecked());
  await confirm.click();
  await page.getByText('正在下载依赖并部署实例…').waitFor();
  assert.equal(await page.getByTestId('installer-wizard').getByRole('button',{name:/后台运行|取消并关闭/}).count(), 0);
  await minimizeWizard.click();
  publish({ kind:'installation', id:'installation', status:'blocked' });
  await page.getByLabel('1 个进行中的任务', {exact:true}).waitFor();
  const entry = page.getByTestId('installer-session-entry');
  const detailTrigger = entry.getByRole('button', {name:'查看任务详情'});
  await detailTrigger.click();
  const detail = page.getByRole('dialog',{name:'任务详情'});
  assert.equal(await detail.getByRole('button',{name:/关闭/}).count(), 0);
  await detail.getByRole('button',{name:'最小化任务详情'}).click();
  await detailTrigger.click();
  await detail.getByText('installation',{exact:true}).waitFor();
  await page.keyboard.press('Escape');
  assert.equal(await page.locator('#task-drawer .task-list-item').count(), 1, 'only the earlier analysis has a separate row');
  assert.equal(await page.locator('.workspace-task-count').innerText(), '1');
  const analysisRow = page.locator('#task-drawer .task-list-item');
  await analysisRow.click();
  await detail.getByText('analysis',{exact:true}).waitFor();
  assert.equal(await detail.getByRole('button',{name:/关闭/}).count(), 0);
  await detail.getByRole('button',{name:'最小化任务详情'}).click();
  await analysisRow.click();
  await detail.getByText('analysis',{exact:true}).waitFor();
  await page.keyboard.press('Escape');
  await entry.getByRole('button', {name:'继续'}).click();
  await page.getByText(/需要人工介入：请补齐受限模组/).waitFor();
  await minimizeWizard.click();
  // A succeeded frame without a registered instance cannot create a phantom delivery.
  publish({ kind:'installation', id:'installation', status:'succeeded', result:{instance_created:true} });
  await page.getByText(/不能确认交付成功/).waitFor({state:'attached'});
  assert.equal(await page.getByTestId('install-success').count(), 0);
  const wizard = page.getByTestId('installer-wizard');
  assert.equal(await wizard.locator('button[aria-label="最小化安装向导"]').count(), 0, 'a terminal receipt cannot show both close and minimize');
  const done = { kind:'installation', id:'installation', status:'succeeded', result:{instance:{metadata:{id:'source-upgrade',name:'新整合包'}}} };
  const refresh = page.waitForRequest(request => new URL(request.url()).pathname === '/api/workspace/snapshot');
  publish(done);
  await refresh;
  await page.getByText('新实例 新整合包 创建完毕！').waitFor();
  const reads = snapshotReads;
  publish(done);
  await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
  assert.equal(snapshotReads, reads, 'replayed completion must not refresh instances again');
  assert.deepEqual(perJobReads, [], 'wizard uses the shared task feed, including when hidden');
  assert.deepEqual(writes.slice(1), [['/api/installations', {import_id:'analysis', name:'Sample Pack', instance_id:'source-upgrade', agree_eula:true, sync_mod_info:true}]]);
  assert.deepEqual(session.pageErrors, []);
});
