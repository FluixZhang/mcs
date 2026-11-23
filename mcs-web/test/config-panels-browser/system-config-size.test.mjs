import test from 'node:test';
import assert from 'node:assert/strict';
import { startHarness } from '../file-manager-browser/harness.mjs';

test('system configuration uses size metadata for editing and trusts the returned display value', async t => {
  const harness = await startHarness();
  t.after(() => harness.close());
  const session = await harness.openSession();
  t.after(() => session.close());
  const { page } = session;
  const puts = [];
  const size = { unit: 'B', value: '512 MB', default: '512 MB', min: '1 B', max: '8 GB' };
  const entries = [
    { key: 'max_archive_file_bytes', type: 'integer', value: 536870912, size },
    { key: 'max_archive_entries', type: 'integer', value: 20000, bounds: { min: 1, max: 1000000 } },
    { key: 'readonly_limit', type: 'integer', mutable: false, value: 536870912, size },
  ];
  await page.route('**/api/config', async route => {
    if (route.request().method() === 'PUT') {
      const body = route.request().postDataJSON();
      puts.push(body);
      if (puts.length === 1) return route.fulfill({ status: 400, json: { message: '大小须能精确换算为该配置原单位的整数' } });
      entries[0] = { ...entries[0], value: 1610612736, size: { ...size, value: '1.5 GB' } };
      entries[1].value = 21000;
    }
    await route.fulfill({ json: { groups: [{ id: 'installer', entries }] } });
  });
  await page.goto(new URL('/test/config-panels-browser/system-config.html', harness.baseUrl).href);
  const field = page.getByRole('textbox', { name: 'max_archive_file_bytes', exact: true });
  const count = page.getByRole('spinbutton');
  const save = page.getByRole('button', { name: '保存', exact: true });
  assert.equal(await field.inputValue(), '512 MB');
  assert.ok(await page.getByText('默认 512 MB · 范围 1 B ~ 8 GB').first().isVisible());
  assert.ok(await page.getByRole('textbox', { name: 'readonly_limit', exact: true }).isDisabled());
  await field.fill('256 MB');
  await page.getByRole('button', { name: '撤销' }).click();
  assert.equal(await field.inputValue(), '512 MB');
  assert.ok(await save.isDisabled());
  await count.fill('21000');
  await field.fill('0.1 B');
  await save.click();
  await page.getByText('大小须能精确换算为该配置原单位的整数').waitFor();
  assert.equal(await field.inputValue(), '0.1 B');
  await field.fill('1536 MB');
  await save.click();
  await page.getByText('已保存 2 项配置。').waitFor();
  assert.deepEqual(puts[1].updates, [
    { namespace: 'installer', key: 'max_archive_file_bytes', value: '1536 MB' },
    { namespace: 'installer', key: 'max_archive_entries', value: 21000 },
  ]);
  assert.equal(await field.inputValue(), '1.5 GB');
  assert.ok(await save.isDisabled());
  assert.deepEqual(session.pageErrors, []);
});
