import test from 'node:test';
import assert from 'node:assert/strict';
import { startHarness } from '../file-manager-browser/harness.mjs';

test('global config displays and edits the server-supplied relation budgets', async t => {
  const harness = await startHarness();
  t.after(() => harness.close());
  const session = await harness.openSession();
  t.after(() => session.close());
  const { page } = session;

  // Deliberately vary the metadata: the UI must not know the schema's bounds or defaults.
  const counts = [
    ['max_work', '工作步数（步）'], ['max_edges', '原始关系数（条）'],
    ['per_direction', '每方向关系数（条）'], ['max_label_keys', '名称索引（键）'],
    ['max_graph_nodes', '每图节点数（个）'],
  ].map(([key, label], i) => ({
    key, label, type: 'integer', default: 20 + i, value: 30 + i,
    bounds: { min: i + 1, max: 100 + i }, description: `${label}的服务端说明`,
  }));
  const bytes = {
    key: 'max_bytes', label: '关系数据大小', type: 'integer', value: 10 * 1024 ** 2,
    description: '限制关系数据，而非模组文件大小。',
    size: { unit: 'B', value: '10 MB', default: '8 MB', min: '1 KB', max: '32 MB' },
  };
  const group = { id: 'mod_relations', label: '模组依赖关系', entries: [bytes, ...counts] };
  const updates = [];
  await page.route('**/api/config', async route => {
    if (route.request().method() === 'PUT') {
      updates.push(...route.request().postDataJSON().updates);
      bytes.value = 12 * 1024 ** 2;
      bytes.size.value = '12 MB';
      counts[0].value = 50;
    }
    await route.fulfill({ json: { groups: [group] } });
  });
  await page.goto(new URL('/test/config-panels-browser/system-config.html', harness.baseUrl).href);
  await page.getByPlaceholder(/过滤配置项/).fill(group.label);
  const section = page.locator('section').filter({ hasText: group.label });
  await section.getByText(group.id, { exact: true }).waitFor();
  for (const entry of group.entries) {
    assert.ok(await section.getByText(entry.key, { exact: true }).isVisible());
    assert.ok(await section.getByText(entry.description, { exact: true }).isVisible());
  }
  for (const entry of counts) {
    const input = section.getByRole('spinbutton', { name: entry.label, exact: true });
    assert.equal(await input.inputValue(), String(entry.value));
    assert.equal(await input.getAttribute('min'), String(entry.bounds.min));
    assert.equal(await input.getAttribute('max'), String(entry.bounds.max));
    assert.ok(await section.getByText(`默认 ${entry.default} · 范围 ${entry.bounds.min} ~ ${entry.bounds.max}`).isVisible());
  }
  const size = section.getByRole('textbox', { name: bytes.label });
  assert.equal(await size.inputValue(), '10 MB');
  assert.ok(await section.getByText('默认 8 MB · 范围 1 KB ~ 32 MB').isVisible());
  assert.ok(await section.getByText(/按 1024 换算，无单位时按 B/).isVisible());
  await size.fill('12288 KB');
  await section.getByRole('spinbutton', { name: counts[0].label }).fill('50');
  await page.getByRole('button', { name: '保存', exact: true }).click();
  await page.getByText('已保存 2 项配置。').waitFor();
  assert.deepEqual(updates, [
    { namespace: group.id, key: bytes.key, value: '12288 KB' },
    { namespace: group.id, key: counts[0].key, value: 50 },
  ]);
  assert.equal(await size.inputValue(), '12 MB');
  assert.deepEqual(session.pageErrors, []);
});
