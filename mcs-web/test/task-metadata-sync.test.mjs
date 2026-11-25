import test from 'node:test';
import assert from 'node:assert/strict';
import { activeTaskCount, kindLabel, normalizePhase } from '../src/components/tasks/taskStatus.ts';

test('server_metadata_sync task kind label and active task count', () => {
  assert.equal(kindLabel('server_metadata_sync'), '元数据同步');
  assert.equal(normalizePhase('running'), 'running');
  assert.equal(normalizePhase('succeeded'), 'succeeded');

  const count = activeTaskCount(
    [
      { id: 'meta-task-1', kind: 'server_metadata_sync', status: 'running', created: 1000 },
      { id: 'meta-task-2', kind: 'server_metadata_sync', status: 'succeeded', created: 900 },
    ],
    null,
  );
  assert.equal(count, 1);
});
