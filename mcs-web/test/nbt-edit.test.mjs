import test from 'node:test';
import assert from 'node:assert/strict';
import { nbtTarget } from '../src/components/workspace/files/api.ts';

test('named scalar uses its node id, never the displayed name or position in its parent', () => {
  const text = { id: 7, count: 0, name: 'key/with.dots', tag: 'String', value: '' };
  assert.deepEqual(nbtTarget(text, { node: 0, index: 3 }), { node: 7, tag: 'String', value: '' });
  assert.equal(nbtTarget({ ...text, value_truncated: true }), null);
  assert.equal(nbtTarget({ ...text, tag: 'Compound', value: null }), null);
  assert.equal(nbtTarget({ ...text, id: null }), null);
});
