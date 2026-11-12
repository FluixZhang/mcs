import test from 'node:test';
import assert from 'node:assert/strict';
import { memoryPayload, rawFlagProblem, splitMemory } from '../src/utils/jvm-input.ts';

test('memory controls accept pasted MB/GB and Java M/G values', () => {
  assert.equal(memoryPayload('2048MB', 'GB'), '2048MB');
  assert.equal(memoryPayload('4GB', 'MB'), '4GB');
  assert.equal(memoryPayload('4', 'GB'), '4GB');
  assert.equal(memoryPayload(' 2048 m ', 'GB'), '2048MB');
  assert.deepEqual(splitMemory('8G'), { value: '8', unit: 'GB' });
  assert.deepEqual(splitMemory('2048MB'), { value: '2048', unit: 'MB' });
  assert.deepEqual(splitMemory(null), { value: '', unit: 'MB' });
});
test('memory controls reject invalid, zero, fractional and overflowing values', () => {
  for (const value of ['', '0GB', '-2GB', '1.5GB', '4TB', '999999999999999999999GB', '1048577MB', '4G -javaagent:a']) {
    assert.throws(() => memoryPayload(value, 'MB'));
  }
});
test('free-form rows cannot replace dedicated memory or managed launch controls', () => {
  for (const value of ['-Xmx8G', '-Xms4G', '-XX:MaxRAMPercentage=90', '-XX:InitialHeapSize=100', '@evil.args', '-javaagent:evil.jar', '-jar', 'nogui']) assert.ok(rawFlagProblem(value));
  assert.equal(rawFlagProblem('-XX:+UseG1GC'), null);
});
