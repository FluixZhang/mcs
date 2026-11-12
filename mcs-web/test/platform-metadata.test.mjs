import test from 'node:test';
import assert from 'node:assert/strict';
import { metadataSummary, sourceLabel } from '../src/utils/platform-metadata.ts';
test('absent, malformed and conflicting metadata stays unknown, not compatible', () => {
  for (const value of [null, [], {}, { compatible: 'true' }, { compatible: null, minecraft_source: 'conflict' }]) {
    const summary = metadataSummary(value); assert.equal(summary.compatible, null); assert.equal(summary.label, '未提供');
    assert.equal(summary.needsAttention, false);
  }
});
test('ordinary fallback retains diagnostics without raising a blanket warning', () => {
  const summary = metadataSummary({ compatible: true, platform: { warnings: [{ code: 'jar_fallback', field: 'metadata', message: '采用当前 Loader 描述回退' }, { code: 'field_unavailable', field: 'dependencies', message: '字段缺失不等于没有依赖' }, null] } });
  assert.equal(summary.compatible, true); assert.equal(summary.warnings.length, 2); assert.equal(summary.needsAttention, false);
  assert.equal(sourceLabel('jar_fallback'), '文件内声明'); assert.equal(sourceLabel('platform'), '平台资料'); assert.equal(sourceLabel('conflict'), '信息不一致');
});
test('an actual incompatibility is not rewritten to unknown or success', () => {
  assert.equal(metadataSummary({ compatible: false }).label, '不支持当前实例');
});
