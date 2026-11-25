import test from 'node:test';
import assert from 'node:assert/strict';
import { activeTaskCount } from '../src/components/tasks/taskStatus.ts';

test('a wizard and its backend task count as one while unrelated tasks remain visible', () => {
  const tasks = [{ id:'install', status:'running' }, { id:'other', status:'blocked' }];
  assert.equal(activeTaskCount(tasks, null), 2);
  assert.equal(activeTaskCount(tasks, { active:true }), 3);
  assert.equal(activeTaskCount(tasks, { active:true, taskId:'install' }), 2);
  tasks[0].status = 'succeeded';
  assert.equal(activeTaskCount(tasks, { active:true, taskId:'install' }), 2);
  assert.equal(activeTaskCount(tasks, null), 1);
});
