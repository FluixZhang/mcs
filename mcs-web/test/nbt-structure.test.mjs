import test from 'node:test';
import assert from 'node:assert/strict';
import { allowed, changeTag, startDraft, validDraft } from '../src/components/workspace/files/nbtStructure.ts';

const node = (id, name, tag, extras = {}) => ({ id, name, tag, count: 0, value: null, ...extras });
const root = { node: node(0, 'root', 'Compound'), ancestors: [] };
const child = (parent, entry, ordinal = 0) => ({ node: entry, parent: parent.node, ordinal, ancestors: [...parent.ancestors, parent.node.id] });
const source = child(root, node(1, 'Source', 'Compound'));
const dest = child(source, node(2, 'Descendant', 'Compound'));

test('clipboard references must belong to this snapshot and cannot paste an ancestor into itself or a descendant', () => {
  for (const mode of ['copy','move']) {
    const clip = { source, mode, snapshot: 's1' };
    assert.ok(allowed('paste', root, clip, 's1'));
    assert.equal(startDraft('paste', root, clip, 's2'), null);
    assert.equal(startDraft('paste', source, clip, 's1'), null);
    assert.equal(startDraft('paste', dest, clip, 's1'), null);
    assert.equal(startDraft('pasteAfter', dest, clip, 's1'), null);
  }
});

test('a virtual numeric clipboard element retains the source and destination indices across pages', () => {
  const array = child(root, node(4, 'Values', 'LongArray', { count: 512 }));
  const from = child(array, node(null, '[101]', 'Long', { value: '99' }), 101);
  const to = child(array, node(null, '[402]', 'Long', { value: '1' }), 402);
  const clip = { source: from, mode: 'move', snapshot: 's1' };
  assert.deepEqual(startDraft('pasteBefore', to, clip, 's1').payload,
    { node: 4, op: 'move', at: 402, source_node: 4, source_index: 101 });
  assert.deepEqual(startDraft('pasteAfter', to, clip, 's1').payload,
    { node: 4, op: 'move', at: 403, source_node: 4, source_index: 101 });
  assert.equal(startDraft('rename', from, null, 's1'), null);
  assert.equal(startDraft('replace', from, null, 's1'), null);
  assert.equal(startDraft('paste', child(root, node(10, 'Bytes', 'ByteArray')), clip, 's1'), null);
});

test('an End list may choose a type for its first element without synthesizing container children', () => {
  const empty = child(root, node(18, 'NewList', 'List', { element_tag: 'End' }));
  const draft = startDraft('append', empty, null, 's1');
  assert.ok(!draft.choices.includes('End') && draft.choices.includes('Compound'));
  const chosen = changeTag(draft, 'Compound');
  assert.deepEqual(JSON.parse(JSON.stringify(chosen.payload)), { op: 'insert', node: 18, tag: 'Compound' });
  assert.ok(validDraft(chosen));
});

test('root rename (including an empty name) is allowed but root removal, replacement and move are not', () => {
  const rename = startDraft('rename', root, null, 's1');
  assert.ok(!validDraft(rename));
  assert.ok(validDraft({ ...rename, payload: { ...rename.payload, name: '' } }));
  assert.equal(startDraft('remove', root, null, 's1'), null);
  assert.equal(startDraft('replace', root, null, 's1'), null);
  assert.ok(!allowed('cut', root, null, 's1'));
});
