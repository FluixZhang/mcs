import test from 'node:test';
import assert from 'node:assert/strict';
import { features, loaders, versions, getCell } from '../src/data/compatibilityMatrix.ts';
import { equalReleaseRanges } from '../src/data/compatibilityRanges.ts';

test('catalog has unique features, precise releases and explained three-state cells', () => {
  assert.deepEqual(loaders, ['forge', 'fabric', 'neoforge']);
  assert.equal(new Set(features.map(f => f.id)).size, features.length);
  assert.deepEqual([...new Set(features.map(f => f.menu))], ['首页', '控制台', '游戏消息', '服务配置', '启动参数', '世界管理', '模组管理', '备份管理', '定时重启', '实例文件', '操作与事件']);
  assert.equal(new Set(versions).size, versions.length);
  assert.ok(versions.includes('26.3') && versions.includes('1.20.4'));
  for (const mc of versions) for (const loader of loaders) for (const f of features) {
    const cell = getCell(mc, loader, f);
    assert.ok(['支持', '未验证', '不支持'].includes(cell.status));
    assert.ok(cell.note.trim());
    if (loader === 'forge' && ['1.20.5', '1.21.2'].includes(mc) || loader === 'neoforge' && mc === '1.20') {
      assert.equal(cell.status, '不支持', `${mc} ${loader} ${f.id}`);
    }
  }
});

test('empty-server telemetry does not prove player events, and platform console is independent', () => {
  const status = (id, mc = '1.20.4') => getCell(mc, 'neoforge', features.find(f => f.id === id)).status;
  assert.equal(status('ticks'), '支持');
  assert.equal(status('consoleLog'), '支持');
  assert.equal(status('players'), '未验证');
  assert.equal(status('death'), '未验证');
  assert.equal(status('death', '26.3'), '支持');
});
test('only consecutive releases with identical conclusions group together', () => {
  const signatures = { a: '支持/条件1', b: '支持/条件1', c: '支持/条件2', d: '支持/条件1' };
  assert.deepEqual(equalReleaseRanges(Object.keys(signatures), v => signatures[v]), [['a', 'b']]);
});
