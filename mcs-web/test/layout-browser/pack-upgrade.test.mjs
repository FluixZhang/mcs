import test from 'node:test';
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
  await page.routeWebSocket('**/api/**', () => {});
  await page.route('**/api/**', route => {
    const request = route.request(), path = new URL(request.url()).pathname;
    if (request.method() !== 'GET') writes.push([path, request.postDataJSON()]);
    const json = {
      '/api/instances': [{ metadata: { id: 'source', name: '原实例', state: 'stopped', mc_version: '1.21', modpack_info: origin } }],
      '/api/instances/source/update': { has_update: newer, current_version_id: 'v1', latest_version_id: newer ? 'v3' : 'v1' },
      '/api/modpacks/modrinth/project/versions': ['3','2','1'].map(n => ({ version_id: `v${n}`, version_name: n })),
      '/api/imports/remote': { id: 'analysis' },
      '/api/imports/analysis': { id: 'analysis', status: 'ready', result: { name: 'Sample Pack', pack_version: '2', suggested_id: 'source', dependencies: [] } },
      '/api/installations': { id: 'installation' },
      '/api/installations/installation': { id: 'installation', status: 'ready', result: { instance: { id: 'source-upgrade', name: '新整合包' } } },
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
  await confirm.click();
  await page.getByText('新实例 新整合包 创建完毕！').waitFor();
  assert.deepEqual(writes.slice(1), [['/api/installations', {import_id:'analysis', name:'Sample Pack', instance_id:'source-upgrade', agree_eula:true, sync_mod_info:true}]]);
  assert.deepEqual(session.pageErrors, []);
});
