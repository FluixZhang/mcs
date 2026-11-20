import test from 'node:test';
import assert from 'node:assert/strict';
import { hasWorldNbt } from '../src/components/workspace/world/worldFile.ts';

test('world file preview needs both an NBT association and an available versioned reader', () => {
  const file = {
    kind: 'file',
    revision: 'rev',
    default_viewer: 'nbt',
    viewers: [{ id: 'nbt', available: true }],
  };
  assert.equal(hasWorldNbt(file), true);
  for (const blocked of [
    { default_viewer: 'text' },
    { kind: 'restricted' },
    { revision: '' },
    { viewers: [{ id: 'nbt', available: false }] },
    { viewers: [] },
  ]) {
    assert.equal(hasWorldNbt({ ...file, ...blocked }), false);
  }
});
