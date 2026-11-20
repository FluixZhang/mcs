import test from 'node:test';
import assert from 'node:assert/strict';
import { normalizeTime, delayLabel } from '../src/components/workspace/restartSettings.ts';

test('normalize an hour without guessing missing or out-of-range minutes', () => {
  for (const [input, expected] of [['2','02:00'], ['02','02:00'], ['0','00:00'], ['23:59','23:59'], ['17:00','17:00']]) {
    assert.equal(normalizeTime(input), expected);
  }
  for (const input of ['', '-1', '24', '24:00', '05:60', '2:', '02:1', '1.5', '002', ' 2', '2am', ' 09:00 ']) assert.equal(normalizeTime(input), null);
  assert.deepEqual([0, 10, 30, 60, 300, 600].map(delayLabel), ['立即', '10 秒', '30 秒', '1 分钟', '5 分钟', '10 分钟']);
});
