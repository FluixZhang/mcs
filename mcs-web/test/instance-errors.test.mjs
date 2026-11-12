import test from 'node:test';
import assert from 'node:assert/strict';
import { formatInstanceError } from '../src/utils/instance-errors.ts';

test('missing errors never fabricate a crash reason', () => {
  for (const value of [null, undefined, '', ' ', {}, 9]) assert.equal(formatInstanceError(value), null);
});

test('legacy bridge failure explains manager intervention without rewriting history', () => {
  const message = formatInstanceError('实例崩溃：Bridge readiness failed');
  assert.match(message, /旧版 Bridge 就绪检查未通过/);
  assert.match(message, /管理器终止了进程/);
  assert.match(message, /已取消启动就绪时限/);
  assert.ok(!message.includes('Minecraft 致命异常'));
});

test('known legacy exit status shows its actual code', () => {
  assert.match(formatInstanceError('Process exited with exit status: 23'), /退出码 23/);
  assert.match(formatInstanceError('Server process exited unexpectedly'), /对应运行日志/);
});

test('unknown and already localized reasons remain verbatim', () => {
  for (const value of ['custom error: disk unavailable', '服务端进程异常退出（终止信号 9）']) {
    assert.equal(formatInstanceError(value), value);
  }
});
