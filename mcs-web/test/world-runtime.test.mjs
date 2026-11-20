import test from 'node:test';
import assert from 'node:assert/strict';
import { runtimeLabel, statusInterval } from '../src/components/workspace/world/runtime.ts';

test('runtime status distinguishes bridge confirmation from publication, respects shutdown and transitions', () => {
  const status = (s, e, r, app = 'RUNNING') => runtimeLabel({ instance_state: s, runtime_evidence: e, squaremap_running: r }, app);
  assert.equal(status('running','bridge_command',true), '运行中');
  assert.equal(status('running','bridge_command',false), '未运行');
  assert.equal(status('running','recent_publication',null), '本次已发布');
  assert.equal(status('running','stale',null), '待确认');
  assert.equal(status('stopped','recent_publication',true), '未运行');
  assert.equal(status('running','bridge_command',true,'STOPPED'), '未运行');
  assert.equal(status('stopping','bridge_command',true,'STOPPING'), '待确认');
  assert.equal(statusInterval('STOPPED'),0);
  assert.equal(statusInterval('STARTING'),10000);
  assert.equal(statusInterval('RUNNING'),25000);
});
